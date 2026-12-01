//! Audio callback → audio graph mailbox for sequencer device continuous
//! modulation outputs (`docs/sequencer-devices-spec.md` §4.3).
//!
//! Before `render_chunk`, the pre-dispatch sequencer stage publishes block `N`'s
//! continuous `@role mod` buffers here. During `render_chunk`, each track's
//! `mod_in_clip` node reads the active lane directly and sums it with any
//! external mixer cables — zero extra graph nodes, zero-block latency, and zero
//! self-feedback into `mod_trigger_lanes`.
//!
//! The callback finishes publishing before `process_next_block` starts, and
//! `process_next_block` joins all worker threads before returning, so relaxed
//! atomics suffice (matching `instruments::mod_trigger_lanes`).

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::sequencer::{EXT_MOD_INPUT_COUNT, MAX_TRACKS};

/// Longest block a lane holds (matches `mod_trigger_lanes::LANE_FRAMES`).
pub const LANE_FRAMES: usize = 1024;
const LANE_COUNT: usize = MAX_TRACKS * EXT_MOD_INPUT_COUNT;

const ZERO: AtomicU32 = AtomicU32::new(0);
const EMPTY_LANE: [AtomicU32; LANE_FRAMES] = [ZERO; LANE_FRAMES];
const INACTIVE: AtomicBool = AtomicBool::new(false);

static ACTIVE: [AtomicBool; LANE_COUNT] = [INACTIVE; LANE_COUNT];
static FRAMES: [AtomicU32; LANE_COUNT] = [ZERO; LANE_COUNT];
static SAMPLES: [[AtomicU32; LANE_FRAMES]; LANE_COUNT] = [EMPTY_LANE; LANE_COUNT];

pub fn lane_index(track: usize, input: usize) -> Option<usize> {
    (track < MAX_TRACKS && input < EXT_MOD_INPUT_COUNT)
        .then_some(track * EXT_MOD_INPUT_COUNT + input)
}

/// Clear all 4 continuous mod lanes for `track` at the start of a block.
pub fn clear_track(track: usize) {
    if track >= MAX_TRACKS {
        return;
    }
    let base = track * EXT_MOD_INPUT_COUNT;
    for offset in 0..EXT_MOD_INPUT_COUNT {
        ACTIVE[base + offset].store(false, Ordering::Relaxed);
        FRAMES[base + offset].store(0, Ordering::Relaxed);
    }
}

/// Clear all lanes across all tracks (e.g. topology reset / test isolation).
pub fn clear_all() {
    for lane in 0..LANE_COUNT {
        ACTIVE[lane].store(false, Ordering::Relaxed);
        FRAMES[lane].store(0, Ordering::Relaxed);
    }
}

/// Publish one block of continuous sequencer modulation for `(track, input)`.
pub fn publish(track: usize, input: usize, samples: &[f32]) {
    let Some(lane) = lane_index(track, input) else {
        return;
    };
    let frames = samples.len().min(LANE_FRAMES);
    for (cell, &value) in SAMPLES[lane].iter().zip(&samples[..frames]) {
        let finite = if value.is_finite() { value } else { 0.0 };
        cell.store(finite.to_bits(), Ordering::Relaxed);
    }
    FRAMES[lane].store(frames as u32, Ordering::Relaxed);
    ACTIVE[lane].store(frames > 0, Ordering::Relaxed);
}

/// Fast-path check for `mod_in_clip_process`: whether a sequencer device is
/// actively feeding `lane` this block.
#[inline]
pub fn lane_active(lane: usize) -> bool {
    lane < LANE_COUNT && ACTIVE[lane].load(Ordering::Relaxed)
}

/// Read sample `frame` of `lane` during `render_chunk`.
#[inline]
pub fn read_sample(lane: usize, frame: usize) -> f32 {
    if lane >= LANE_COUNT {
        return 0.0;
    }
    let frames = FRAMES[lane].load(Ordering::Relaxed) as usize;
    if frame >= frames {
        return 0.0;
    }
    f32::from_bits(SAMPLES[lane][frame].load(Ordering::Relaxed))
}
