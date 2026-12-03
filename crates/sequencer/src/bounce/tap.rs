//! Offline stereo capture sink for bouncing a single track or group bus
//! (docs/audio-tracks-daw-parity-spec.md §5).
//!
//! Modeled on [`crate::mix_analysis::tap`]: a watched 2-input, 0-output node
//! whose state points at a caller-owned [`AudioCaptureBuffer`]. Offline
//! workers clear the buffer before each block render and copy its captured
//! interleaved stereo samples into the WAV output instead of the master mix.

use std::os::raw::{c_int, c_void};

use crate::audiograph::{self, LiveGraph, NodeVTable};

/// Interleaved stereo capture buffer owned by [`super::session::PreparedExport`].
/// Declared after `WorkerEngine` so the graph is torn down before this frees.
pub struct AudioCaptureBuffer {
    pub interleaved: Vec<f32>,
}

impl AudioCaptureBuffer {
    pub fn new(block_frames: usize) -> Box<Self> {
        Box::new(Self {
            interleaved: Vec::with_capacity(block_frames * 2),
        })
    }

    pub fn clear(&mut self) {
        self.interleaved.clear();
    }

    fn push_stereo(&mut self, left: &[f32], right: &[f32]) {
        let frames = left.len().min(right.len());
        self.interleaved.reserve(frames * 2);
        for i in 0..frames {
            self.interleaved.push(left[i]);
            self.interleaved.push(right[i]);
        }
    }

    fn push_silence(&mut self, frames: usize) {
        self.interleaved.resize(self.interleaved.len() + frames * 2, 0.0);
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CaptureTapState {
    buffer: *mut AudioCaptureBuffer,
}

unsafe extern "C" fn capture_tap_init(
    state: *mut c_void,
    _sample_rate: c_int,
    _max_block: c_int,
    initial_state: *const c_void,
) {
    let initial = if initial_state.is_null() {
        CaptureTapState { buffer: std::ptr::null_mut() }
    } else {
        std::ptr::read_unaligned(initial_state.cast::<CaptureTapState>())
    };
    std::ptr::write_unaligned(state.cast::<CaptureTapState>(), initial);
}

unsafe extern "C" fn capture_tap_process(
    inp: *const *mut f32,
    _out: *const *mut f32,
    nframes: c_int,
    state: *mut c_void,
    _buffers: *mut c_void,
) {
    let buffer = std::ptr::read_unaligned(state.cast::<CaptureTapState>()).buffer;
    if buffer.is_null() || nframes <= 0 {
        return;
    }
    let buffer = &mut *buffer;
    let frames = nframes as usize;
    if crate::effects::silence::inputs_silent() {
        buffer.push_silence(frames);
        return;
    }
    let left = std::slice::from_raw_parts(*inp.add(0), frames);
    let right = std::slice::from_raw_parts(*inp.add(1), frames);
    buffer.push_stereo(left, right);
}

/// Add a watched stereo capture sink named `name` fed from
/// `(left_node:left_port, right_node:right_port)`.
///
/// # Safety
/// `lg` must be a live graph, and `buffer` must stay at its heap address and
/// outlive every render of `lg`.
pub unsafe fn add_audio_capture_tap(
    lg: *mut LiveGraph,
    name: &str,
    left_node: i32,
    left_port: c_int,
    right_node: i32,
    right_port: c_int,
    buffer: &mut AudioCaptureBuffer,
) -> Result<i32, String> {
    let node_name = std::ffi::CString::new(name).unwrap_or_default();
    let initial = CaptureTapState { buffer: buffer as *mut AudioCaptureBuffer };
    let vtable = NodeVTable {
        process: Some(capture_tap_process),
        init: Some(capture_tap_init),
        ..NodeVTable::default()
    };
    let id = audiograph::add_node(
        lg,
        vtable,
        std::mem::size_of::<CaptureTapState>(),
        node_name.as_ptr(),
        2,
        0,
        (&initial as *const CaptureTapState).cast(),
        std::mem::size_of::<CaptureTapState>(),
    );
    if id < 0 {
        return Err(format!("could not add bounce capture tap {name}"));
    }
    audiograph::add_node_to_watchlist(lg, id);
    if !audiograph::graph_connect(lg, left_node, left_port, id, 0)
        || !audiograph::graph_connect(lg, right_node, right_port, id, 1)
    {
        return Err(format!("could not connect bounce capture tap {name}"));
    }
    Ok(id)
}
