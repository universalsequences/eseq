//! Loudness Meter and Band Analyzer: utility inserts that pass audio through
//! untouched and measure it with the same core the agent's mix tools use
//! ([`crate::mix_analysis`]), so what a meter shows on a channel and what an
//! offline report says about it are the same quantities.
//!
//! Each node's state starts with [`HEAD_FLOATS`] floats: the parameters the
//! host writes, then the readings a `mix-meter` widget draws
//! ([`DISPLAY_START`]). The measuring state follows, opaque to the host.

use std::os::raw::{c_int, c_void};

use crate::audiograph::NodeVTable;
use crate::mix_analysis::filterbank::BandBank;
use crate::mix_analysis::{LoudnessMeter, BAND_COUNT};

pub const LOUDNESS_METER_NAME: &str = "Loudness Meter";
pub const BAND_ANALYZER_NAME: &str = "Band Analyzer";

/// Both effects: 1 measures, 0 passes audio through unmeasured.
pub const PARAM_ENABLED: usize = 0;
/// Loudness Meter: a change of this value restarts the integrated reading.
pub const LOUDNESS_PARAM_RESET: usize = 1;
/// Loudness Meter: the loudness the display marks, in LUFS.
pub const LOUDNESS_PARAM_TARGET: usize = 2;
/// Band Analyzer: seconds a reading takes to settle.
pub const BANDS_PARAM_TIME: usize = 1;

/// Where the readings start in the state head.
pub const DISPLAY_START: usize = 4;
/// Floats at the start of both nodes' state: parameters, then readings.
pub const HEAD_FLOATS: usize = 80;

/// Loudness Meter readings, from [`DISPLAY_START`].
pub const LOUDNESS_MOMENTARY: usize = 0;
pub const LOUDNESS_SHORT_TERM: usize = 1;
pub const LOUDNESS_INTEGRATED: usize = 2;
pub const LOUDNESS_RANGE: usize = 3;
pub const LOUDNESS_TRUE_PEAK: usize = 4;
pub const LOUDNESS_CORRELATION: usize = 5;
pub const LOUDNESS_TARGET: usize = 6;
pub const LOUDNESS_READINGS: usize = 7;

/// Band Analyzer readings, from [`DISPLAY_START`]: one level per band in dB,
/// then the side share (0..100) of each of the six regions.
pub const BANDS_LEVELS: usize = 0;
pub const BANDS_REGION_SIDE: usize = BAND_COUNT;
pub const BANDS_READINGS: usize = BAND_COUNT + REGIONS.len();

/// The six regions the mix reports use, as (first, last) band.
pub const REGIONS: [(usize, usize); 6] = [(0, 4), (5, 7), (8, 11), (12, 20), (21, 25), (26, 30)];

/// What silence reads as.
pub const FLOOR_DB: f32 = -120.0;

#[repr(C)]
struct LoudnessState {
    head: [f32; HEAD_FLOATS],
    sample_rate: u32,
    last_reset: f32,
    meter: LoudnessMeter,
}

#[repr(C)]
struct BandState {
    head: [f32; HEAD_FLOATS],
    time: f32,
    bank: BandBank,
}

/// The nodes' state sizes, in floats as the host counts them.
pub const LOUDNESS_METER_STATE_SIZE: usize = std::mem::size_of::<LoudnessState>().div_ceil(std::mem::size_of::<f32>());
pub const BAND_ANALYZER_STATE_SIZE: usize = std::mem::size_of::<BandState>().div_ceil(std::mem::size_of::<f32>());

const DEFAULT_TARGET_LUFS: f32 = -14.0;
const DEFAULT_TIME_S: f32 = 1.0;

fn finite_db(value: f64) -> f32 {
    if value.is_finite() {
        (value as f32).max(FLOOR_DB)
    } else {
        FLOOR_DB
    }
}

/// The longest block measured in one piece when the inputs are silent.
const SILENCE: [f32; 4096] = [0.0; 4096];

/// The block to measure: the inputs, or silence when the graph says they
/// carry none this block (their buffers then hold nothing meaningful). A
/// meter keeps running through silence so its windows stay in time.
unsafe fn input_block<'a>(inp: *const *mut f32, frames: usize) -> (&'a [f32], &'a [f32]) {
    if crate::effects::silence::inputs_silent() || (*inp.add(0)).is_null() || (*inp.add(1)).is_null() {
        let frames = frames.min(SILENCE.len());
        (&SILENCE[..frames], &SILENCE[..frames])
    } else {
        (std::slice::from_raw_parts(*inp.add(0), frames), std::slice::from_raw_parts(*inp.add(1), frames))
    }
}

unsafe extern "C" fn loudness_init(state: *mut c_void, sample_rate: c_int, _max_block: c_int, _initial: *const c_void) {
    let sample_rate = sample_rate.max(1) as u32;
    let mut head = [0.0f32; HEAD_FLOATS];
    head[PARAM_ENABLED] = 1.0;
    head[LOUDNESS_PARAM_TARGET] = DEFAULT_TARGET_LUFS;
    for reading in [LOUDNESS_MOMENTARY, LOUDNESS_SHORT_TERM, LOUDNESS_INTEGRATED, LOUDNESS_TRUE_PEAK] {
        head[DISPLAY_START + reading] = FLOOR_DB;
    }
    std::ptr::write(
        state.cast::<LoudnessState>(),
        LoudnessState { head, sample_rate, last_reset: 0.0, meter: LoudnessMeter::new(sample_rate) },
    );
}

unsafe extern "C" fn loudness_process(inp: *const *mut f32, out: *const *mut f32, nframes: c_int, state: *mut c_void, _buffers: *mut c_void) {
    crate::effects::silence::passthrough(inp, out, 2, nframes);
    let state = &mut *state.cast::<LoudnessState>();
    if state.head[PARAM_ENABLED] <= 0.5 || nframes <= 0 {
        return;
    }
    let reset = state.head[LOUDNESS_PARAM_RESET];
    if reset != state.last_reset {
        state.last_reset = reset;
        state.meter = LoudnessMeter::new(state.sample_rate);
    }
    let (left, right) = input_block(inp, nframes as usize);
    state.meter.process(left, right);
    let target = state.head[LOUDNESS_PARAM_TARGET];
    let display = &mut state.head[DISPLAY_START..];
    display[LOUDNESS_MOMENTARY] = finite_db(state.meter.momentary());
    display[LOUDNESS_SHORT_TERM] = finite_db(state.meter.short_term());
    display[LOUDNESS_INTEGRATED] = finite_db(state.meter.integrated());
    display[LOUDNESS_RANGE] = state.meter.loudness_range() as f32;
    display[LOUDNESS_TRUE_PEAK] = finite_db(state.meter.true_peak_db());
    display[LOUDNESS_CORRELATION] = state.meter.correlation() as f32;
    display[LOUDNESS_TARGET] = target;
}

unsafe extern "C" fn bands_init(state: *mut c_void, sample_rate: c_int, _max_block: c_int, _initial: *const c_void) {
    let mut head = [0.0f32; HEAD_FLOATS];
    head[PARAM_ENABLED] = 1.0;
    head[BANDS_PARAM_TIME] = DEFAULT_TIME_S;
    for band in 0..BAND_COUNT {
        head[DISPLAY_START + BANDS_LEVELS + band] = FLOOR_DB;
    }
    std::ptr::write(
        state.cast::<BandState>(),
        BandState { head, time: DEFAULT_TIME_S, bank: BandBank::new(sample_rate.max(1) as u32, DEFAULT_TIME_S) },
    );
}

unsafe extern "C" fn bands_process(inp: *const *mut f32, out: *const *mut f32, nframes: c_int, state: *mut c_void, _buffers: *mut c_void) {
    crate::effects::silence::passthrough(inp, out, 2, nframes);
    let state = &mut *state.cast::<BandState>();
    if state.head[PARAM_ENABLED] <= 0.5 || nframes <= 0 {
        return;
    }
    let time = state.head[BANDS_PARAM_TIME];
    if time != state.time {
        state.time = time;
        state.bank.set_time(time);
    }
    let (left, right) = input_block(inp, nframes as usize);
    state.bank.process(left, right);
    let display = &mut state.head[DISPLAY_START..];
    for band in 0..BAND_COUNT {
        display[BANDS_LEVELS + band] = finite_db(state.bank.band_db(band));
    }
    for (region, &(first, last)) in REGIONS.iter().enumerate() {
        display[BANDS_REGION_SIDE + region] = state.bank.region_side_pct(first, last) as f32;
    }
}

pub fn loudness_meter_vtable() -> NodeVTable {
    NodeVTable { process: Some(loudness_process), init: Some(loudness_init), ..NodeVTable::default() }
}

pub fn band_analyzer_vtable() -> NodeVTable {
    NodeVTable { process: Some(bands_process), init: Some(bands_init), ..NodeVTable::default() }
}

const _: () = assert!(DISPLAY_START + BANDS_READINGS <= HEAD_FLOATS);
const _: () = assert!(DISPLAY_START + LOUDNESS_READINGS <= HEAD_FLOATS);

#[cfg(test)]
mod tests {
    use super::*;

    const SR: usize = 48_000;

    /// A node's state, aligned as the measuring structs need.
    fn state(floats: usize) -> Vec<u64> {
        vec![0u64; floats.div_ceil(2) + 1]
    }

    fn head(state: &[u64]) -> &[f32] {
        unsafe { std::slice::from_raw_parts(state.as_ptr().cast::<f32>(), HEAD_FLOATS) }
    }

    fn head_mut(state: &mut [u64]) -> &mut [f32] {
        unsafe { std::slice::from_raw_parts_mut(state.as_mut_ptr().cast::<f32>(), HEAD_FLOATS) }
    }

    /// Run `seconds` of a stereo sine through `process` in blocks; returns
    /// whether every output sample equalled its input.
    fn run(
        process: unsafe extern "C" fn(*const *mut f32, *const *mut f32, c_int, *mut c_void, *mut c_void),
        state: &mut [u64],
        hz: f64,
        amplitude: f64,
        seconds: f64,
    ) -> bool {
        let mut untouched = true;
        let total = (seconds * SR as f64) as usize;
        let mut n = 0usize;
        while n < total {
            let frames = 256.min(total - n);
            let mut input: Vec<f32> = (0..frames)
                .map(|i| (amplitude * (2.0 * std::f64::consts::PI * hz * (n + i) as f64 / SR as f64).sin()) as f32)
                .collect();
            let mut input_r = input.clone();
            let (mut out_l, mut out_r) = (vec![9.0f32; frames], vec![9.0f32; frames]);
            let ins = [input.as_mut_ptr(), input_r.as_mut_ptr()];
            let outs = [out_l.as_mut_ptr(), out_r.as_mut_ptr()];
            unsafe { process(ins.as_ptr(), outs.as_ptr(), frames as c_int, state.as_mut_ptr().cast(), std::ptr::null_mut()) };
            untouched &= out_l == input && out_r == input;
            n += frames;
        }
        untouched
    }

    #[test]
    fn the_loudness_meter_passes_audio_and_reads_lufs() {
        let mut node = state(LOUDNESS_METER_STATE_SIZE);
        unsafe { loudness_init(node.as_mut_ptr().cast(), SR as c_int, 512, std::ptr::null()) };
        assert_eq!(head(&node)[DISPLAY_START + LOUDNESS_INTEGRATED], FLOOR_DB);
        // EBU Tech 3341 case 1: a stereo 1 kHz sine at -23 dBFS is -23 LUFS.
        let amplitude = 10f64.powf(-23.0 / 20.0);
        assert!(run(loudness_process, &mut node, 1000.0, amplitude, 6.0), "audio passes through untouched");
        let display = &head(&node)[DISPLAY_START..];
        for reading in [LOUDNESS_MOMENTARY, LOUDNESS_SHORT_TERM, LOUDNESS_INTEGRATED] {
            assert!((display[reading] + 23.0).abs() < 0.15, "reading {reading}: {}", display[reading]);
        }
        assert!((display[LOUDNESS_TRUE_PEAK] + 23.0).abs() < 0.2);
        assert!((display[LOUDNESS_CORRELATION] - 1.0).abs() < 1e-3);
        assert_eq!(display[LOUDNESS_TARGET], DEFAULT_TARGET_LUFS);

        // Moving `reset` starts the integrated reading again.
        head_mut(&mut node)[LOUDNESS_PARAM_RESET] = 1.0;
        run(loudness_process, &mut node, 1000.0, amplitude * 0.1, 3.0);
        assert!((head(&node)[DISPLAY_START + LOUDNESS_INTEGRATED] + 43.0).abs() < 0.3);

        // Disabled, it still passes audio and the readings hold.
        head_mut(&mut node)[PARAM_ENABLED] = 0.0;
        let held = head(&node)[DISPLAY_START + LOUDNESS_INTEGRATED];
        assert!(run(loudness_process, &mut node, 1000.0, 0.9, 1.0));
        assert_eq!(head(&node)[DISPLAY_START + LOUDNESS_INTEGRATED], held);
    }

    #[test]
    fn the_band_analyzer_passes_audio_and_reads_the_tones_band() {
        let mut node = state(BAND_ANALYZER_STATE_SIZE);
        unsafe { bands_init(node.as_mut_ptr().cast(), SR as c_int, 512, std::ptr::null()) };
        head_mut(&mut node)[BANDS_PARAM_TIME] = 0.2;
        assert!(run(bands_process, &mut node, 50.0, 0.5, 3.0), "audio passes through untouched");
        let display = &head(&node)[DISPLAY_START..];
        // Band 4 is 50 Hz: both channels at amplitude 0.5 sum to -6 dB.
        assert!((display[BANDS_LEVELS + 4] + 6.02).abs() < 0.4, "{}", display[BANDS_LEVELS + 4]);
        assert!(display[BANDS_LEVELS + 17] < -60.0, "1 kHz stays quiet: {}", display[BANDS_LEVELS + 17]);
        assert!(display[BANDS_REGION_SIDE] < 0.1, "a mono sub has no side");
    }

    #[test]
    fn the_state_sizes_cover_the_measuring_state() {
        assert!(LOUDNESS_METER_STATE_SIZE * 4 >= std::mem::size_of::<LoudnessState>());
        assert!(BAND_ANALYZER_STATE_SIZE * 4 >= std::mem::size_of::<BandState>());
        assert_eq!(std::mem::align_of::<LoudnessState>(), 8);
    }
}
