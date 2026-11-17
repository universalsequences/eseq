//! Array states of an ordinary (2-D) `defwidget`: `(name :floats n)` entries
//! of `:state`, read in the shader as `(name i)` and `(size name)`
//! (docs/defwidget-array-states-spec.md §3-§4).
//!
//! Every instance of every such widget keeps its arrays in one shared float
//! buffer (`widget_render/sdf_arrays.rs`). An instance's block starts at its
//! *base*: [`SDF_ARRAY_HEADER_FLOATS`] lengths (how many floats the instance
//! gave each array), then the arrays one after another, each padded to its
//! declared length. The base rides in the widget's state uniforms under
//! [`SDF_ARRAY_BASE_UNIFORM`], so the instanced renderer needs nothing new
//! per instance; [`SDF_ARRAY_REV_UNIFORM`] changes with the data, so cached
//! draws of the instance are redone.
//!
//!   Metal  `device const float* sdf_arrays`, fragment buffer
//!          [`SDF_ARRAYS_FRAGMENT_BUFFER_INDEX`]
//!   WGSL   group 0 binding 0, `var<storage, read> sdf_arrays: array<f32>`

use std::collections::HashMap;

use super::mesh::{MAX_MESH_ARRAYS, MeshArrayState, check_arrays, mesh_array_offsets};
use super::{CodegenError, Expression, ShaderEmitter, metal_safe_symbol};

/// The state uniform holding an instance's base in the shared buffer.
pub const SDF_ARRAY_BASE_UNIFORM: &str = "sdf-array-base";
/// The state uniform that changes whenever the instance's arrays do. No
/// shader reads it: it makes the instance's bytes differ.
pub const SDF_ARRAY_REV_UNIFORM: &str = "sdf-array-rev";
/// Floats ahead of an instance's arrays: one given length per array slot.
pub const SDF_ARRAY_HEADER_FLOATS: usize = MAX_MESH_ARRAYS;
/// The fragment buffer index of the shared buffer on Metal: clear of the
/// indices the built-in pipelines bind.
pub const SDF_ARRAYS_FRAGMENT_BUFFER_INDEX: usize = 30;
/// The declaration a WGSL fragment stage with array states starts with.
pub const SDF_ARRAYS_WGSL_BINDING: &str =
    "@group(0) @binding(0) var<storage, read> sdf_arrays: array<f32>;\n";

/// The uniforms a widget with array states takes after its own, in order.
pub fn sdf_array_uniforms() -> [String; 2] {
    [SDF_ARRAY_BASE_UNIFORM.to_string(), SDF_ARRAY_REV_UNIFORM.to_string()]
}

/// name -> (slot, offset past the header, len) for a 2-D shader's arrays.
pub(super) fn array_layout(
    arrays: &[MeshArrayState],
    state_symbols: &[String],
) -> Result<HashMap<String, (usize, usize, usize)>, CodegenError> {
    let error = |message: String| Err(CodegenError::UnsupportedExpression(message));
    if arrays.is_empty() {
        return Ok(HashMap::new());
    }
    check_arrays(arrays, state_symbols)?;
    if !state_symbols.iter().any(|name| name == SDF_ARRAY_BASE_UNIFORM) {
        return error(format!("array states need the {SDF_ARRAY_BASE_UNIFORM} uniform"));
    }
    Ok(arrays
        .iter()
        .zip(mesh_array_offsets(arrays))
        .enumerate()
        .map(|(slot, (array, offset))| (array.name.clone(), (slot, offset, array.len)))
        .collect())
}

impl ShaderEmitter {
    /// `(name i)` or `(size name)` over a 2-D widget's array states, or None
    /// to emit `head` as any shader would.
    pub(super) fn emit_array_form(
        &mut self,
        head: &str,
        args: &[Expression],
    ) -> Option<Result<String, CodegenError>> {
        if self.arrays.is_empty() {
            return None;
        }
        let shadowed = |emitter: &Self, name: &str| emitter.scopes.iter().any(|scope| scope.contains_key(name));
        if let Some(&(_, offset, len)) = self.arrays.get(head)
            && !shadowed(self, head)
        {
            let [index] = args else {
                return Some(Err(CodegenError::UnsupportedExpression(format!(
                    "({head} i): array state {head} takes one index"
                ))));
            };
            let index = match self.emit_expr(index) {
                Ok(index) => index,
                Err(error) => return Some(Err(error)),
            };
            let uint = self.uint_cast();
            return Some(Ok(format!(
                "sdf_arrays[{} + {}u + min({uint}(max({index}, 0.0)), {}u)]",
                self.array_base(),
                SDF_ARRAY_HEADER_FLOATS + offset,
                len - 1
            )));
        }
        if head == "size"
            && let [Expression::Symbol(name)] = args
            && let Some(&(slot, _, _)) = self.arrays.get(name)
            && !shadowed(self, name)
        {
            return Some(Ok(format!("sdf_arrays[{} + {slot}u]", self.array_base())));
        }
        None
    }

    /// The instance's base in the shared buffer, as an unsigned index.
    fn array_base(&self) -> String {
        format!(
            "{}(max(sdf_state_{}, 0.0))",
            self.uint_cast(),
            metal_safe_symbol(SDF_ARRAY_BASE_UNIFORM)
        )
    }
}
