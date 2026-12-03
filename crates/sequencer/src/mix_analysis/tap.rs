//! A graph sink that measures what flows into it instead of recording it:
//! an offline render taps every track and bus with one and reads each
//! stem's loudness and spectrum afterwards, in the one pass that renders the
//! master, with no stem files written.
//!
//! The node's state is a pointer to a [`StemMeter`] its owner keeps alive for
//! as long as the graph can run. Offline renders only: the meter's FFT frames
//! and the owner's later read are not budgeted or synchronised for a live
//! audio thread.

use std::os::raw::{c_int, c_void};

use super::bands::BandAnalyzer;
use super::loudness::LoudnessMeter;
use super::low_end::LowEndAnalyzer;
use super::report::{build_report, MixReport};
use crate::audiograph::{self, LiveGraph, NodeVTable};

/// What one tap has heard.
pub struct StemMeter {
    loudness: LoudnessMeter,
    bands: BandAnalyzer,
    low_end: LowEndAnalyzer,
    sample_rate: u32,
    frames: u64,
}

impl StemMeter {
    /// Boxed: the graph node holds its address.
    pub fn new(sample_rate: u32) -> Box<Self> {
        Box::new(Self {
            loudness: LoudnessMeter::new(sample_rate),
            bands: BandAnalyzer::new(sample_rate),
            low_end: LowEndAnalyzer::new(sample_rate),
            sample_rate,
            frames: 0,
        })
    }

    pub fn process(&mut self, left: &[f32], right: &[f32]) {
        self.loudness.process(left, right);
        self.bands.process(left, right);
        self.low_end.process(left, right);
        self.frames += left.len().min(right.len()) as u64;
    }

    /// The stem measured so far, over everything the tap was fed.
    pub fn report(&mut self) -> MixReport {
        let seconds = self.frames as f64 / self.sample_rate.max(1) as f64;
        build_report(&self.loudness, &mut self.bands, self.sample_rate, (0.0, seconds), seconds, Vec::new(), self.low_end.finish())
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TapState {
    meter: *mut StemMeter,
}

const SILENCE: [f32; 1024] = [0.0; 1024];

unsafe extern "C" fn tap_init(state: *mut c_void, _sample_rate: c_int, _max_block: c_int, initial_state: *const c_void) {
    let initial = if initial_state.is_null() {
        TapState { meter: std::ptr::null_mut() }
    } else {
        std::ptr::read_unaligned(initial_state.cast::<TapState>())
    };
    std::ptr::write_unaligned(state.cast::<TapState>(), initial);
}

unsafe extern "C" fn tap_process(
    inp: *const *mut f32,
    _out: *const *mut f32,
    nframes: c_int,
    state: *mut c_void,
    _buffers: *mut c_void,
) {
    let meter = std::ptr::read_unaligned(state.cast::<TapState>()).meter;
    if meter.is_null() || nframes <= 0 {
        return;
    }
    let meter = &mut *meter;
    let frames = nframes as usize;
    // A silent block still passes time: stems must share one clock for their
    // band energies to compare.
    if crate::effects::silence::inputs_silent() {
        let mut left = frames;
        while left > 0 {
            let run = left.min(SILENCE.len());
            meter.process(&SILENCE[..run], &SILENCE[..run]);
            left -= run;
        }
        return;
    }
    let left = std::slice::from_raw_parts(*inp.add(0), frames);
    let right = std::slice::from_raw_parts(*inp.add(1), frames);
    meter.process(left, right);
}

/// Add a measuring sink named `name` fed from the stereo outputs of
/// `source_node`. `meter` must outlive every render of `lg`.
///
/// # Safety
/// `lg` must be a live graph, and `meter` must stay where it is and unread
/// while the graph can process.
pub unsafe fn add_stem_tap(lg: *mut LiveGraph, name: &str, source_node: i32, meter: &mut StemMeter) -> Result<i32, String> {
    let node_name = std::ffi::CString::new(name).unwrap_or_default();
    let initial = TapState { meter: meter as *mut StemMeter };
    let vtable = NodeVTable { process: Some(tap_process), init: Some(tap_init), ..NodeVTable::default() };
    let id = audiograph::add_node(
        lg,
        vtable,
        std::mem::size_of::<TapState>(),
        node_name.as_ptr(),
        2,
        0,
        (&initial as *const TapState).cast(),
        std::mem::size_of::<TapState>(),
    );
    if id < 0 {
        return Err(format!("could not add the measuring tap {name}"));
    }
    // Watched, as the peak meters are: a sink nothing reads is still run.
    audiograph::add_node_to_watchlist(lg, id);
    if !audiograph::graph_connect(lg, source_node, 0, id, 0) || !audiograph::graph_connect(lg, source_node, 1, id, 1) {
        return Err(format!("could not connect the measuring tap {name}"));
    }
    Ok(id)
}
