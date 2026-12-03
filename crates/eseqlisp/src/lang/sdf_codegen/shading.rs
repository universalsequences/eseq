//! Procedural-shading forms for both shader backends: component swizzles,
//! extra math intrinsics, 3-D gradient noise and HSL colour shifts.
//!
//! Helper functions (`eseq_perlin3`, `eseq_hue_shift`, ...) are emitted into
//! a widget's fragment source only when its shader uses them, so the shared
//! widget preamble — and every other widget's compile — is unchanged.

use super::{CodegenError, Expression, ShaderEmitter, ShaderLanguage};

/// A shader helper function, emitted once per shader before `widget_frag`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Helper {
    FloorMod,
    Perlin,
    Hsl,
}

impl Helper {
    /// Helpers this one calls, which must be emitted before it.
    fn deps(self) -> &'static [Helper] {
        match self {
            Helper::FloorMod => &[],
            Helper::Perlin => &[],
            Helper::Hsl => &[Helper::FloorMod],
        }
    }

    fn source(self, language: ShaderLanguage) -> &'static str {
        match (self, language) {
            (Helper::FloorMod, ShaderLanguage::Metal) => FLOOR_MOD_MSL,
            (Helper::FloorMod, ShaderLanguage::Wgsl) => FLOOR_MOD_WGSL,
            (Helper::Perlin, ShaderLanguage::Metal) => PERLIN_MSL,
            (Helper::Perlin, ShaderLanguage::Wgsl) => PERLIN_WGSL,
            (Helper::Hsl, ShaderLanguage::Metal) => HSL_MSL,
            (Helper::Hsl, ShaderLanguage::Wgsl) => HSL_WGSL,
        }
    }
}

/// The source of `helpers` and their dependencies, dependencies first,
/// each once.
pub(super) fn helper_sources(helpers: &[Helper], language: ShaderLanguage) -> String {
    fn visit(helper: Helper, out: &mut Vec<Helper>) {
        if out.contains(&helper) {
            return;
        }
        for dep in helper.deps() {
            visit(*dep, out);
        }
        out.push(helper);
    }
    let mut ordered = Vec::new();
    for helper in helpers {
        visit(*helper, &mut ordered);
    }
    ordered.iter().map(|helper| helper.source(language)).collect()
}

/// Component names a swizzle may use: `xyzw` or `rgba`, one to four.
fn is_swizzle(suffix: &str) -> bool {
    (1..=4).contains(&suffix.len())
        && (suffix.chars().all(|c| "xyzw".contains(c)) || suffix.chars().all(|c| "rgba".contains(c)))
}

/// The shader type of a swizzle of `len` components.
pub(super) fn swizzle_type(len: usize) -> &'static str {
    match len {
        1 => "float",
        2 => "float2",
        3 => "float3",
        _ => "float4",
    }
}

impl ShaderEmitter {
    pub(super) fn require_helper(&mut self, helper: Helper) {
        if !self.helpers.contains(&helper) {
            self.helpers.push(helper);
        }
    }

    /// `v.xy` where `v` is a `let`-bound or uniform vector: its base split
    /// from the swizzle, or `None` when `name` is not such a swizzle (a
    /// dotted uniform like `track.color` resolves as itself first).
    pub(super) fn split_swizzle<'a>(&self, name: &'a str) -> Option<(&'a str, &'a str)> {
        let (base, suffix) = name.rsplit_once('.')?;
        if base.is_empty() || !is_swizzle(suffix) {
            return None;
        }
        let bound = self.scopes.iter().any(|scope| scope.contains_key(base))
            || self.uniform_symbols.contains_key(base)
            || self.uniform_types.contains_key(base)
            || self.split_swizzle(base).is_some();
        bound.then_some((base, suffix))
    }

    /// Emit the procedural-shading form `head`, or `None` when `head` is
    /// not one of them.
    pub(super) fn emit_shading_form(
        &mut self,
        head: &str,
        args: &[Expression],
    ) -> Option<Result<String, CodegenError>> {
        let arity = |n: usize| -> Result<(), CodegenError> {
            if args.len() == n {
                Ok(())
            } else {
                Err(CodegenError::UnsupportedExpression(format!("{head} takes {n} args")))
            }
        };
        Some(match head {
            // Componentwise 1-arg intrinsics, same name in MSL and WGSL.
            "acos" | "asin" | "tan" | "sign" | "log" | "atan" => {
                arity(1).and_then(|()| self.emit_func_call(head, args))
            }
            // GLSL `step(edge, x)` and `distance(a, b)`.
            "step" | "distance" => arity(2).and_then(|()| self.emit_func_call(head, args)),
            // GLSL `mod`: x - y * floor(x / y), negative-safe (unlike `mod`,
            // which is MSL `fmod` / WGSL `%` and truncates toward zero).
            "floor-mod" => arity(2).and_then(|()| {
                self.require_helper(Helper::FloorMod);
                let x = self.emit_expr(&args[0])?;
                let y = self.emit_expr(&args[1])?;
                Ok(format!("(({x}) - ({y}) * floor(({x}) / ({y})))"))
            }),
            // Classic 3-D gradient noise, roughly in -1..1.
            "perlin" => arity(1).and_then(|()| {
                self.require_helper(Helper::Perlin);
                self.emit_func_call("eseq_perlin3", args)
            }),
            // Rotate a colour's hue by a fraction of the circle.
            "hue-shift" => arity(2).and_then(|()| {
                self.require_helper(Helper::Hsl);
                let color = self.emit_color_expr(&args[0])?;
                let shift = self.emit_expr(&args[1])?;
                Ok(format!("eseq_hue_shift({color}, {shift})"))
            }),
            // Add to a colour's HSL lightness (clamped to 0..1).
            "light-shift" => arity(2).and_then(|()| {
                self.require_helper(Helper::Hsl);
                let color = self.emit_color_expr(&args[0])?;
                let shift = self.emit_expr(&args[1])?;
                Ok(format!("eseq_light_shift({color}, {shift})"))
            }),
            // Scale a colour's HSL saturation.
            "saturate-by" => arity(2).and_then(|()| {
                self.require_helper(Helper::Hsl);
                let color = self.emit_color_expr(&args[0])?;
                let factor = self.emit_expr(&args[1])?;
                Ok(format!("eseq_saturate_by({color}, {factor})"))
            }),
            _ => return None,
        })
    }

    /// The result type of a procedural-shading form, for `expr_type`.
    pub(super) fn shading_form_type(&self, head: &str, args: &[Expression]) -> Option<&'static str> {
        match head {
            "acos" | "asin" | "tan" | "sign" | "log" | "atan" | "floor-mod" => {
                args.first().and_then(|arg| self.expr_type(arg))
            }
            "step" => args.get(1).and_then(|arg| self.expr_type(arg)),
            "distance" | "perlin" => Some("float"),
            "hue-shift" | "light-shift" | "saturate-by" => Some("float4"),
            _ => None,
        }
    }
}

/// Forms whose value is a colour, for `returns_float4_with`.
pub(super) fn is_color_form(head: &str) -> bool {
    matches!(head, "hue-shift" | "light-shift" | "saturate-by")
}

const FLOOR_MOD_MSL: &str = r#"
float3 eseq_floor_mod3(float3 x, float y) { return x - y * floor(x / y); }
"#;

const FLOOR_MOD_WGSL: &str = r#"
fn eseq_floor_mod3(x: vec3<f32>, y: f32) -> vec3<f32> { return x - y * floor(x / y); }
"#;

// Stefan Gustavson's classic Perlin noise (public domain), as in the
// webgl-noise `cnoise(vec3)`, scaled by 2.2 into roughly -1..1.
const PERLIN_MSL: &str = r#"
float4 eseq_mod289_4(float4 x) { return x - floor(x * (1.0 / 289.0)) * 289.0; }
float3 eseq_mod289_3(float3 x) { return x - floor(x * (1.0 / 289.0)) * 289.0; }
float4 eseq_permute4(float4 x) { return eseq_mod289_4(((x * 34.0) + 1.0) * x); }
float4 eseq_taylor_inv_sqrt4(float4 r) { return 1.79284291400159 - 0.85373472095314 * r; }
float eseq_perlin3(float3 P) {
    float3 i0 = eseq_mod289_3(floor(P));
    float3 i1 = eseq_mod289_3(i0 + float3(1.0));
    float3 f0 = fract(P);
    float3 f1 = f0 - float3(1.0);
    float3 f = f0 * f0 * f0 * (f0 * (f0 * 6.0 - 15.0) + 10.0);
    float4 ix = float4(i0.x, i1.x, i0.x, i1.x);
    float4 iy = float4(i0.y, i0.y, i1.y, i1.y);
    float4 ixy = eseq_permute4(eseq_permute4(ix) + iy);
    float4 ixy0 = eseq_permute4(ixy + float4(i0.z));
    float4 ixy1 = eseq_permute4(ixy + float4(i1.z));
    float4 gx0 = ixy0 * (1.0 / 7.0);
    float4 gy0 = fract(floor(gx0) * (1.0 / 7.0)) - 0.5;
    float4 gx1 = ixy1 * (1.0 / 7.0);
    float4 gy1 = fract(floor(gx1) * (1.0 / 7.0)) - 0.5;
    gx0 = fract(gx0);
    gx1 = fract(gx1);
    float4 gz0 = float4(0.5) - abs(gx0) - abs(gy0);
    float4 sz0 = step(gz0, float4(0.0));
    float4 gz1 = float4(0.5) - abs(gx1) - abs(gy1);
    float4 sz1 = step(gz1, float4(0.0));
    gx0 -= sz0 * (step(float4(0.0), gx0) - 0.5);
    gy0 -= sz0 * (step(float4(0.0), gy0) - 0.5);
    gx1 -= sz1 * (step(float4(0.0), gx1) - 0.5);
    gy1 -= sz1 * (step(float4(0.0), gy1) - 0.5);
    float3 g0 = float3(gx0.x, gy0.x, gz0.x);
    float3 g1 = float3(gx0.y, gy0.y, gz0.y);
    float3 g2 = float3(gx0.z, gy0.z, gz0.z);
    float3 g3 = float3(gx0.w, gy0.w, gz0.w);
    float3 g4 = float3(gx1.x, gy1.x, gz1.x);
    float3 g5 = float3(gx1.y, gy1.y, gz1.y);
    float3 g6 = float3(gx1.z, gy1.z, gz1.z);
    float3 g7 = float3(gx1.w, gy1.w, gz1.w);
    float4 norm0 = eseq_taylor_inv_sqrt4(float4(dot(g0, g0), dot(g2, g2), dot(g1, g1), dot(g3, g3)));
    float4 norm1 = eseq_taylor_inv_sqrt4(float4(dot(g4, g4), dot(g6, g6), dot(g5, g5), dot(g7, g7)));
    g0 *= norm0.x; g2 *= norm0.y; g1 *= norm0.z; g3 *= norm0.w;
    g4 *= norm1.x; g6 *= norm1.y; g5 *= norm1.z; g7 *= norm1.w;
    float4 nz = mix(
        float4(dot(g0, float3(f0.x, f0.y, f0.z)), dot(g1, float3(f1.x, f0.y, f0.z)),
               dot(g2, float3(f0.x, f1.y, f0.z)), dot(g3, float3(f1.x, f1.y, f0.z))),
        float4(dot(g4, float3(f0.x, f0.y, f1.z)), dot(g5, float3(f1.x, f0.y, f1.z)),
               dot(g6, float3(f0.x, f1.y, f1.z)), dot(g7, float3(f1.x, f1.y, f1.z))),
        f.z);
    return 2.2 * mix(mix(nz.x, nz.z, f.y), mix(nz.y, nz.w, f.y), f.x);
}
"#;

const PERLIN_WGSL: &str = r#"
fn eseq_mod289_4(x: vec4<f32>) -> vec4<f32> { return x - floor(x * (1.0 / 289.0)) * 289.0; }
fn eseq_mod289_3(x: vec3<f32>) -> vec3<f32> { return x - floor(x * (1.0 / 289.0)) * 289.0; }
fn eseq_permute4(x: vec4<f32>) -> vec4<f32> { return eseq_mod289_4(((x * 34.0) + 1.0) * x); }
fn eseq_taylor_inv_sqrt4(r: vec4<f32>) -> vec4<f32> { return 1.79284291400159 - 0.85373472095314 * r; }
fn eseq_perlin3(P: vec3<f32>) -> f32 {
    let i0 = eseq_mod289_3(floor(P));
    let i1 = eseq_mod289_3(i0 + vec3<f32>(1.0));
    let f0 = fract(P);
    let f1 = f0 - vec3<f32>(1.0);
    let f = f0 * f0 * f0 * (f0 * (f0 * 6.0 - 15.0) + 10.0);
    let ix = vec4<f32>(i0.x, i1.x, i0.x, i1.x);
    let iy = vec4<f32>(i0.y, i0.y, i1.y, i1.y);
    let ixy = eseq_permute4(eseq_permute4(ix) + iy);
    let ixy0 = eseq_permute4(ixy + vec4<f32>(i0.z));
    let ixy1 = eseq_permute4(ixy + vec4<f32>(i1.z));
    var gx0 = ixy0 * (1.0 / 7.0);
    var gy0 = fract(floor(gx0) * (1.0 / 7.0)) - 0.5;
    var gx1 = ixy1 * (1.0 / 7.0);
    var gy1 = fract(floor(gx1) * (1.0 / 7.0)) - 0.5;
    gx0 = fract(gx0);
    gx1 = fract(gx1);
    let gz0 = vec4<f32>(0.5) - abs(gx0) - abs(gy0);
    let sz0 = step(gz0, vec4<f32>(0.0));
    let gz1 = vec4<f32>(0.5) - abs(gx1) - abs(gy1);
    let sz1 = step(gz1, vec4<f32>(0.0));
    gx0 -= sz0 * (step(vec4<f32>(0.0), gx0) - 0.5);
    gy0 -= sz0 * (step(vec4<f32>(0.0), gy0) - 0.5);
    gx1 -= sz1 * (step(vec4<f32>(0.0), gx1) - 0.5);
    gy1 -= sz1 * (step(vec4<f32>(0.0), gy1) - 0.5);
    var g0 = vec3<f32>(gx0.x, gy0.x, gz0.x);
    var g1 = vec3<f32>(gx0.y, gy0.y, gz0.y);
    var g2 = vec3<f32>(gx0.z, gy0.z, gz0.z);
    var g3 = vec3<f32>(gx0.w, gy0.w, gz0.w);
    var g4 = vec3<f32>(gx1.x, gy1.x, gz1.x);
    var g5 = vec3<f32>(gx1.y, gy1.y, gz1.y);
    var g6 = vec3<f32>(gx1.z, gy1.z, gz1.z);
    var g7 = vec3<f32>(gx1.w, gy1.w, gz1.w);
    let norm0 = eseq_taylor_inv_sqrt4(vec4<f32>(dot(g0, g0), dot(g2, g2), dot(g1, g1), dot(g3, g3)));
    let norm1 = eseq_taylor_inv_sqrt4(vec4<f32>(dot(g4, g4), dot(g6, g6), dot(g5, g5), dot(g7, g7)));
    g0 *= norm0.x; g2 *= norm0.y; g1 *= norm0.z; g3 *= norm0.w;
    g4 *= norm1.x; g6 *= norm1.y; g5 *= norm1.z; g7 *= norm1.w;
    let nz = mix(
        vec4<f32>(dot(g0, vec3<f32>(f0.x, f0.y, f0.z)), dot(g1, vec3<f32>(f1.x, f0.y, f0.z)),
                  dot(g2, vec3<f32>(f0.x, f1.y, f0.z)), dot(g3, vec3<f32>(f1.x, f1.y, f0.z))),
        vec4<f32>(dot(g4, vec3<f32>(f0.x, f0.y, f1.z)), dot(g5, vec3<f32>(f1.x, f0.y, f1.z)),
                  dot(g6, vec3<f32>(f0.x, f1.y, f1.z)), dot(g7, vec3<f32>(f1.x, f1.y, f1.z))),
        vec4<f32>(f.z));
    return 2.2 * mix(mix(nz.x, nz.z, f.y), mix(nz.y, nz.w, f.y), f.x);
}
"#;

const HSL_MSL: &str = r#"
float3 eseq_hsl_to_rgb(float3 c) {
    float3 rgb = clamp(abs(eseq_floor_mod3(c.x * 6.0 + float3(0.0, 4.0, 2.0), 6.0) - 3.0) - 1.0, 0.0, 1.0);
    return c.z + c.y * (rgb - 0.5) * (1.0 - abs(2.0 * c.z - 1.0));
}
float3 eseq_rgb_to_hsl(float3 c) {
    float lo = min(c.r, min(c.g, c.b));
    float hi = max(c.r, max(c.g, c.b));
    float l = (hi + lo) * 0.5;
    float h = 0.0;
    float s = 0.0;
    if (hi > lo) {
        float delta = hi - lo;
        s = l < 0.5 ? delta / (hi + lo) : delta / (2.0 - hi - lo);
        if (c.r == hi) { h = (c.g - c.b) / delta; }
        else if (c.g == hi) { h = 2.0 + (c.b - c.r) / delta; }
        else { h = 4.0 + (c.r - c.g) / delta; }
        h = fract(h / 6.0 + 1.0);
    }
    return float3(h, s, l);
}
float4 eseq_hue_shift(float4 color, float shift) {
    float3 hsl = eseq_rgb_to_hsl(color.rgb);
    return float4(eseq_hsl_to_rgb(float3(fract(hsl.x + shift + 1.0), hsl.y, hsl.z)), color.a);
}
float4 eseq_light_shift(float4 color, float shift) {
    float3 hsl = eseq_rgb_to_hsl(color.rgb);
    return float4(eseq_hsl_to_rgb(float3(hsl.x, hsl.y, clamp(hsl.z + shift, 0.0, 1.0))), color.a);
}
float4 eseq_saturate_by(float4 color, float factor) {
    float3 hsl = eseq_rgb_to_hsl(color.rgb);
    return float4(eseq_hsl_to_rgb(float3(hsl.x, clamp(hsl.y * factor, 0.0, 1.0), hsl.z)), color.a);
}
"#;

const HSL_WGSL: &str = r#"
fn eseq_hsl_to_rgb(c: vec3<f32>) -> vec3<f32> {
    let rgb = clamp(abs(eseq_floor_mod3(c.x * 6.0 + vec3<f32>(0.0, 4.0, 2.0), 6.0) - 3.0) - 1.0, vec3<f32>(0.0), vec3<f32>(1.0));
    return c.z + c.y * (rgb - 0.5) * (1.0 - abs(2.0 * c.z - 1.0));
}
fn eseq_rgb_to_hsl(c: vec3<f32>) -> vec3<f32> {
    let lo = min(c.r, min(c.g, c.b));
    let hi = max(c.r, max(c.g, c.b));
    let l = (hi + lo) * 0.5;
    var h = 0.0;
    var s = 0.0;
    if (hi > lo) {
        let delta = hi - lo;
        s = select(delta / (2.0 - hi - lo), delta / (hi + lo), l < 0.5);
        if (c.r == hi) { h = (c.g - c.b) / delta; }
        else if (c.g == hi) { h = 2.0 + (c.b - c.r) / delta; }
        else { h = 4.0 + (c.r - c.g) / delta; }
        h = fract(h / 6.0 + 1.0);
    }
    return vec3<f32>(h, s, l);
}
fn eseq_hue_shift(color: vec4<f32>, shift: f32) -> vec4<f32> {
    let hsl = eseq_rgb_to_hsl(color.rgb);
    return vec4<f32>(eseq_hsl_to_rgb(vec3<f32>(fract(hsl.x + shift + 1.0), hsl.y, hsl.z)), color.a);
}
fn eseq_light_shift(color: vec4<f32>, shift: f32) -> vec4<f32> {
    let hsl = eseq_rgb_to_hsl(color.rgb);
    return vec4<f32>(eseq_hsl_to_rgb(vec3<f32>(hsl.x, hsl.y, clamp(hsl.z + shift, 0.0, 1.0))), color.a);
}
fn eseq_saturate_by(color: vec4<f32>, factor: f32) -> vec4<f32> {
    let hsl = eseq_rgb_to_hsl(color.rgb);
    return vec4<f32>(eseq_hsl_to_rgb(vec3<f32>(hsl.x, clamp(hsl.y * factor, 0.0, 1.0), hsl.z)), color.a);
}
"#;
