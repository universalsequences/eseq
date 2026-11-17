//! The shared array-state buffer of 2-D shader widgets
//! (widget_render/sdf_arrays.rs) on Metal: one shared-storage buffer bound to
//! fragment index `SDF_ARRAYS_FRAGMENT_BUFFER_INDEX` of every render pass
//! that draws widgets. Shaders without array states do not declare it.
//!
//! Instances pack their arrays while the pass is being encoded (primitives
//! are built then), so the store's changes are copied into the buffer when
//! the pass ends: the GPU reads it only once the command buffer runs. The
//! buffer is as large as the store can get, so a block first allocated
//! during a pass is inside the buffer that pass bound.
//!
//! A frame still on the GPU can see the next frame's data: with one buffer
//! written in place, an instance may draw a frame early.

use super::*;
use crate::lang::sdf_codegen::SDF_ARRAYS_FRAGMENT_BUFFER_INDEX;
use crate::widget_render::sdf_arrays;

#[derive(Default)]
pub(super) struct SdfArraysState {
    buffer: Option<Retained<ProtocolObject<dyn MTLBuffer>>>,
    /// The store generation the buffer holds.
    uploaded: u64,
}

impl MetalBackend {
    /// Bind the array buffer for the widget draws of `enc`'s pass.
    pub(super) fn bind_sdf_arrays(&mut self, enc: &ProtocolObject<dyn MTLRenderCommandEncoder>) {
        if self.sdf_arrays.buffer.is_none() {
            self.sdf_arrays.buffer = self.device.newBufferWithLength_options(
                sdf_arrays::MAX_STORE_FLOATS * std::mem::size_of::<f32>(),
                MTLResourceOptions::StorageModeShared,
            );
            self.sdf_arrays.uploaded = 0;
        }
        self.upload_sdf_arrays();
        if let Some(buffer) = &self.sdf_arrays.buffer {
            unsafe {
                enc.setFragmentBuffer_offset_atIndex(Some(buffer), 0, SDF_ARRAYS_FRAGMENT_BUFFER_INDEX);
            }
        }
    }

    /// Copy the store's changes into the buffer: called when a pass ends,
    /// after every instance of the frame has packed its arrays.
    pub(super) fn upload_sdf_arrays(&mut self) {
        let generation = sdf_arrays::generation();
        let state = &mut self.sdf_arrays;
        let Some(buffer) = &state.buffer else { return };
        if state.uploaded == generation {
            return;
        }
        sdf_arrays::with_changes(state.uploaded, |data, range| {
            let range = range.start..range.end.min(sdf_arrays::MAX_STORE_FLOATS);
            let changed = &data[range.clone()];
            unsafe {
                std::ptr::copy_nonoverlapping(
                    changed.as_ptr(),
                    buffer.contents().as_ptr().cast::<f32>().add(range.start),
                    changed.len(),
                );
            }
        });
        state.uploaded = generation;
    }
}
