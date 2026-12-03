//! ConVerb — native Rust builtin hybrid convolution + algorithmic reverb.
//!
//! Combines:
//! - A **zero-latency 3-tier Non-Uniform Partitioned Convolver** supporting full
//!   in-memory stereo / 4-channel true-stereo IRs up to 20 seconds, with live
//!   non-destructive `Attack`, `Decay`, and `Size` shaping and click-free
//!   background re-partitioning + 30 ms equal-power crossfade.
//! - A **4-mode Algorithmic Reverb** (`Hall`, `Plate`, `Galaxy`, `Shimmer`) with
//!   `Freeze` (with optional input pass-through) and independent algo predelay.
//! - **Routing**: `Serial` (Convo → Algo), `Parallel` (with `Blend`), `Algo` only,
//!   or `Convo` only.
//! - **Input**: `Send`, `Predelay` (ms or tempo-synced musical division), `Feedback`.
//! - **Wet 4-band EQ**: Low Shelf/Cut, 2× Bell, High Shelf/Cut.
//! - **Output**: `Stereo` width, `Vintage` word-length/rate character, `Bass Mono`,
//!   `Dry/Wet`, and `tail_sleep`.

pub mod algo;
pub mod convolver;
pub mod eq;
pub mod ir;
pub mod shimmer;
pub mod warp;

use std::collections::{BTreeMap, VecDeque};
use std::os::raw::{c_int, c_void};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::audiograph::NodeVTable;
use algo::{AlgoEngine, AlgoParams, ALGO_HALL, ALGO_SHIMMER};
use convolver::{submit_ir_prep_async, ConVerbIrSlot, DualConvolver};
use eq::{EqBandParam, WetEq4, CONVERB_EQ_BANDS, CONVERB_EQ_DEFAULTS};
use ir::{
    decode_raw_ir, default_ir_path, prepare_ir, synthetic_fallback_ir, IrShape, PreparedIr, RawIr,
    DEFAULT_IR_NAME, DEFAULT_IR_REF, MAX_IR_DECAY_S,
};
use warp::{SpectralWarpConvolver, WarpParams, WARP_LATENCY_SAMPLES};

pub const NAME: &str = "ConVerb";

// ── Routing modes ──

pub const ROUTE_SERIAL: f32 = 0.0;
pub const ROUTE_PARALLEL: f32 = 1.0;
pub const ROUTE_ALGO: f32 = 2.0;
pub const ROUTE_CONVO: f32 = 3.0;

// ── Vintage modes ──

pub const VINTAGE_OFF: f32 = 0.0;
pub const VINTAGE_SUBTLE: f32 = 1.0;
pub const VINTAGE_MEDIUM: f32 = 2.0;
pub const VINTAGE_HEAVY: f32 = 3.0;

// ── Param state slots (append-only; persisted by descriptor index) ──

const ST_ENABLED: usize = 0;
const ST_SEND_DB: usize = 1;
const ST_PREDELAY_MS: usize = 2;
const ST_PREDELAY_SYNC: usize = 3;
const ST_PREDELAY_DIV: usize = 4;
const ST_PREDELAY_FEEDBACK: usize = 5;
const ST_ROUTING: usize = 6;
const ST_BLEND: usize = 7;
const ST_IR_ATTACK_MS: usize = 8;
const ST_IR_DECAY_S: usize = 9;
const ST_IR_SIZE: usize = 10;
const ST_ALGO_MODE: usize = 11;
const ST_FREEZE: usize = 12;
const ST_FREEZE_IN: usize = 13;
const ST_ALGO_DELAY_MS: usize = 14;
const ST_ALGO_MOD: usize = 15;
const ST_ALGO_DIFFUSION: usize = 16;
const ST_ALGO_DECAY_S: usize = 17;
const ST_ALGO_SIZE: usize = 18;
const ST_ALGO_DAMPING: usize = 19;
const ST_SHIMMER_PITCH: usize = 20;
const ST_SHIMMER_AMT: usize = 21;
const ST_EQ_ENABLED: usize = 22;
const ST_EQ_BANDS_BASE: usize = 23; // 4 bands × 5 params (enabled, type, freq, gain, q) = 20 slots -> 23..=42
const EQ_PARAMS_PER_BAND: usize = 5;
const ST_STEREO: usize = ST_EQ_BANDS_BASE + CONVERB_EQ_BANDS * EQ_PARAMS_PER_BAND; // 43
const ST_VINTAGE: usize = 44;
const ST_BASS_MONO: usize = 45;
const ST_MIX: usize = 46;
const ST_BPM: usize = 47;

// Host voice-modulator depths (4 base destinations × 4 modulator slots = 16 slots -> 48..=63)
const ST_MOD_MIX_DEPTH_1: usize = 48;
const ST_MOD_BLEND_DEPTH_1: usize = 52;
const ST_MOD_ALGO_DECAY_DEPTH_1: usize = 56;
const ST_MOD_ALGO_SIZE_DEPTH_1: usize = 60;

// Live Spectral Warp parameters (64..=70)
const ST_WARP_ENABLED: usize = 64;
const ST_WARP_SCAN: usize = 65;
const ST_WARP_RATE: usize = 66;
const ST_WARP_WINDOW: usize = 67;
const ST_WARP_TILT: usize = 68;
const ST_WARP_SHIFT: usize = 69;
const ST_WARP_DISPERSE: usize = 70;

// Host voice-modulator depths for Spectral Warp (6 destinations × 4 slots = 24 slots -> 71..=94)
const ST_MOD_WARP_SCAN_DEPTH_1: usize = 71;
const ST_MOD_WARP_RATE_DEPTH_1: usize = 75;
const ST_MOD_WARP_WINDOW_DEPTH_1: usize = 79;
const ST_MOD_WARP_TILT_DEPTH_1: usize = 83;
const ST_MOD_WARP_SHIFT_DEPTH_1: usize = 87;
const ST_MOD_WARP_DISPERSE_DEPTH_1: usize = 91;

// Internal runtime header (not exposed as user params)
const ST_SAMPLE_RATE: usize = 96;
const ST_QUIET_FRAMES: usize = 97;
/// 64-bit pointer to host-owned `ConVerbRuntime`, split across two u32-bit-cast f32 slots.
const ST_RUNTIME_PTR_LO: usize = 98;
const ST_RUNTIME_PTR_HI: usize = 99;

pub const CONVERB_STATE_SIZE: usize = 104;

// Public parameter indices for EffectDescriptor
pub const CONVERB_PARAM_ENABLED: u64 = ST_ENABLED as u64;
pub const CONVERB_PARAM_SEND_DB: u64 = ST_SEND_DB as u64;
pub const CONVERB_PARAM_PREDELAY_MS: u64 = ST_PREDELAY_MS as u64;
pub const CONVERB_PARAM_PREDELAY_SYNC: u64 = ST_PREDELAY_SYNC as u64;
pub const CONVERB_PARAM_PREDELAY_DIV: u64 = ST_PREDELAY_DIV as u64;
pub const CONVERB_PARAM_PREDELAY_FEEDBACK: u64 = ST_PREDELAY_FEEDBACK as u64;
pub const CONVERB_PARAM_ROUTING: u64 = ST_ROUTING as u64;
pub const CONVERB_PARAM_BLEND: u64 = ST_BLEND as u64;
pub const CONVERB_PARAM_IR_ATTACK_MS: u64 = ST_IR_ATTACK_MS as u64;
pub const CONVERB_PARAM_IR_DECAY_S: u64 = ST_IR_DECAY_S as u64;
pub const CONVERB_PARAM_IR_SIZE: u64 = ST_IR_SIZE as u64;
pub const CONVERB_PARAM_ALGO_MODE: u64 = ST_ALGO_MODE as u64;
pub const CONVERB_PARAM_FREEZE: u64 = ST_FREEZE as u64;
pub const CONVERB_PARAM_FREEZE_IN: u64 = ST_FREEZE_IN as u64;
pub const CONVERB_PARAM_ALGO_DELAY_MS: u64 = ST_ALGO_DELAY_MS as u64;
pub const CONVERB_PARAM_ALGO_MOD: u64 = ST_ALGO_MOD as u64;
pub const CONVERB_PARAM_ALGO_DIFFUSION: u64 = ST_ALGO_DIFFUSION as u64;
pub const CONVERB_PARAM_ALGO_DECAY_S: u64 = ST_ALGO_DECAY_S as u64;
pub const CONVERB_PARAM_ALGO_SIZE: u64 = ST_ALGO_SIZE as u64;
pub const CONVERB_PARAM_ALGO_DAMPING: u64 = ST_ALGO_DAMPING as u64;
pub const CONVERB_PARAM_SHIMMER_PITCH: u64 = ST_SHIMMER_PITCH as u64;
pub const CONVERB_PARAM_SHIMMER_AMT: u64 = ST_SHIMMER_AMT as u64;
pub const CONVERB_PARAM_EQ_ENABLED: u64 = ST_EQ_ENABLED as u64;
pub const CONVERB_PARAM_STEREO: u64 = ST_STEREO as u64;
pub const CONVERB_PARAM_VINTAGE: u64 = ST_VINTAGE as u64;
pub const CONVERB_PARAM_BASS_MONO: u64 = ST_BASS_MONO as u64;
pub const CONVERB_PARAM_MIX: u64 = ST_MIX as u64;
pub const CONVERB_PARAM_BPM: u64 = ST_BPM as u64;

pub const CONVERB_PARAM_MOD_MIX_DEPTH_1: u64 = ST_MOD_MIX_DEPTH_1 as u64;
pub const CONVERB_PARAM_MOD_MIX_DEPTH_2: u64 = ST_MOD_MIX_DEPTH_1 as u64 + 1;
pub const CONVERB_PARAM_MOD_MIX_DEPTH_3: u64 = ST_MOD_MIX_DEPTH_1 as u64 + 2;
pub const CONVERB_PARAM_MOD_MIX_DEPTH_4: u64 = ST_MOD_MIX_DEPTH_1 as u64 + 3;
pub const CONVERB_PARAM_MOD_BLEND_DEPTH_1: u64 = ST_MOD_BLEND_DEPTH_1 as u64;
pub const CONVERB_PARAM_MOD_BLEND_DEPTH_2: u64 = ST_MOD_BLEND_DEPTH_1 as u64 + 1;
pub const CONVERB_PARAM_MOD_BLEND_DEPTH_3: u64 = ST_MOD_BLEND_DEPTH_1 as u64 + 2;
pub const CONVERB_PARAM_MOD_BLEND_DEPTH_4: u64 = ST_MOD_BLEND_DEPTH_1 as u64 + 3;
pub const CONVERB_PARAM_MOD_ALGO_DECAY_DEPTH_1: u64 = ST_MOD_ALGO_DECAY_DEPTH_1 as u64;
pub const CONVERB_PARAM_MOD_ALGO_DECAY_DEPTH_2: u64 = ST_MOD_ALGO_DECAY_DEPTH_1 as u64 + 1;
pub const CONVERB_PARAM_MOD_ALGO_DECAY_DEPTH_3: u64 = ST_MOD_ALGO_DECAY_DEPTH_1 as u64 + 2;
pub const CONVERB_PARAM_MOD_ALGO_DECAY_DEPTH_4: u64 = ST_MOD_ALGO_DECAY_DEPTH_1 as u64 + 3;
pub const CONVERB_PARAM_MOD_ALGO_SIZE_DEPTH_1: u64 = ST_MOD_ALGO_SIZE_DEPTH_1 as u64;
pub const CONVERB_PARAM_MOD_ALGO_SIZE_DEPTH_2: u64 = ST_MOD_ALGO_SIZE_DEPTH_1 as u64 + 1;
pub const CONVERB_PARAM_MOD_ALGO_SIZE_DEPTH_3: u64 = ST_MOD_ALGO_SIZE_DEPTH_1 as u64 + 2;
pub const CONVERB_PARAM_MOD_ALGO_SIZE_DEPTH_4: u64 = ST_MOD_ALGO_SIZE_DEPTH_1 as u64 + 3;

pub const CONVERB_PARAM_WARP_ENABLED: u64 = ST_WARP_ENABLED as u64;
pub const CONVERB_PARAM_WARP_SCAN: u64 = ST_WARP_SCAN as u64;
pub const CONVERB_PARAM_WARP_RATE: u64 = ST_WARP_RATE as u64;
pub const CONVERB_PARAM_WARP_WINDOW: u64 = ST_WARP_WINDOW as u64;
pub const CONVERB_PARAM_WARP_TILT: u64 = ST_WARP_TILT as u64;
pub const CONVERB_PARAM_WARP_SHIFT: u64 = ST_WARP_SHIFT as u64;
pub const CONVERB_PARAM_WARP_DISPERSE: u64 = ST_WARP_DISPERSE as u64;

pub const CONVERB_PARAM_MOD_WARP_SCAN_DEPTH_1: u64 = ST_MOD_WARP_SCAN_DEPTH_1 as u64;
pub const CONVERB_PARAM_MOD_WARP_SCAN_DEPTH_2: u64 = ST_MOD_WARP_SCAN_DEPTH_1 as u64 + 1;
pub const CONVERB_PARAM_MOD_WARP_SCAN_DEPTH_3: u64 = ST_MOD_WARP_SCAN_DEPTH_1 as u64 + 2;
pub const CONVERB_PARAM_MOD_WARP_SCAN_DEPTH_4: u64 = ST_MOD_WARP_SCAN_DEPTH_1 as u64 + 3;
pub const CONVERB_PARAM_MOD_WARP_RATE_DEPTH_1: u64 = ST_MOD_WARP_RATE_DEPTH_1 as u64;
pub const CONVERB_PARAM_MOD_WARP_RATE_DEPTH_2: u64 = ST_MOD_WARP_RATE_DEPTH_1 as u64 + 1;
pub const CONVERB_PARAM_MOD_WARP_RATE_DEPTH_3: u64 = ST_MOD_WARP_RATE_DEPTH_1 as u64 + 2;
pub const CONVERB_PARAM_MOD_WARP_RATE_DEPTH_4: u64 = ST_MOD_WARP_RATE_DEPTH_1 as u64 + 3;
pub const CONVERB_PARAM_MOD_WARP_WINDOW_DEPTH_1: u64 = ST_MOD_WARP_WINDOW_DEPTH_1 as u64;
pub const CONVERB_PARAM_MOD_WARP_WINDOW_DEPTH_2: u64 = ST_MOD_WARP_WINDOW_DEPTH_1 as u64 + 1;
pub const CONVERB_PARAM_MOD_WARP_WINDOW_DEPTH_3: u64 = ST_MOD_WARP_WINDOW_DEPTH_1 as u64 + 2;
pub const CONVERB_PARAM_MOD_WARP_WINDOW_DEPTH_4: u64 = ST_MOD_WARP_WINDOW_DEPTH_1 as u64 + 3;
pub const CONVERB_PARAM_MOD_WARP_TILT_DEPTH_1: u64 = ST_MOD_WARP_TILT_DEPTH_1 as u64;
pub const CONVERB_PARAM_MOD_WARP_TILT_DEPTH_2: u64 = ST_MOD_WARP_TILT_DEPTH_1 as u64 + 1;
pub const CONVERB_PARAM_MOD_WARP_TILT_DEPTH_3: u64 = ST_MOD_WARP_TILT_DEPTH_1 as u64 + 2;
pub const CONVERB_PARAM_MOD_WARP_TILT_DEPTH_4: u64 = ST_MOD_WARP_TILT_DEPTH_1 as u64 + 3;
pub const CONVERB_PARAM_MOD_WARP_SHIFT_DEPTH_1: u64 = ST_MOD_WARP_SHIFT_DEPTH_1 as u64;
pub const CONVERB_PARAM_MOD_WARP_SHIFT_DEPTH_2: u64 = ST_MOD_WARP_SHIFT_DEPTH_1 as u64 + 1;
pub const CONVERB_PARAM_MOD_WARP_SHIFT_DEPTH_3: u64 = ST_MOD_WARP_SHIFT_DEPTH_1 as u64 + 2;
pub const CONVERB_PARAM_MOD_WARP_SHIFT_DEPTH_4: u64 = ST_MOD_WARP_SHIFT_DEPTH_1 as u64 + 3;
pub const CONVERB_PARAM_MOD_WARP_DISPERSE_DEPTH_1: u64 = ST_MOD_WARP_DISPERSE_DEPTH_1 as u64;
pub const CONVERB_PARAM_MOD_WARP_DISPERSE_DEPTH_2: u64 = ST_MOD_WARP_DISPERSE_DEPTH_1 as u64 + 1;
pub const CONVERB_PARAM_MOD_WARP_DISPERSE_DEPTH_3: u64 = ST_MOD_WARP_DISPERSE_DEPTH_1 as u64 + 2;
pub const CONVERB_PARAM_MOD_WARP_DISPERSE_DEPTH_4: u64 = ST_MOD_WARP_DISPERSE_DEPTH_1 as u64 + 3;

#[inline]
pub const fn eq_band_param_idx(band: usize, offset: usize) -> u64 {
    (ST_EQ_BANDS_BASE + band * EQ_PARAMS_PER_BAND + offset) as u64
}

pub const EQ_OFFSET_ENABLED: usize = 0;
pub const EQ_OFFSET_TYPE: usize = 1;
pub const EQ_OFFSET_FREQ: usize = 2;
pub const EQ_OFFSET_GAIN: usize = 3;
pub const EQ_OFFSET_Q: usize = 4;

/// Musical beat fractions for tempo-synced predelay (`0..=11`, matching `str8_delay`).
pub const PREDELAY_SYNC_BEATS: [f32; 12] = [
    1.0 / 16.0, // 1/64
    1.0 / 12.0, // 1/32T
    1.0 / 8.0,  // 1/32
    1.0 / 6.0,  // 1/16T
    0.25,       // 1/16
    1.0 / 3.0,  // 1/8T
    0.375,      // 1/16.
    0.5,        // 1/8
    2.0 / 3.0,  // 1/4T
    0.75,       // 1/8.
    1.0,        // 1/4
    1.5,        // 1/4.
];

// ── Heap-allocated per-instance DSP runtime (created on control thread, zero RT allocs) ──

/// Stereo predelay ring buffer with feedback path (up to 1.0 s @ host SR to cover synced divisions).
struct PredelayLine {
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    wpos: usize,
    sm_samples: f32,
}

impl PredelayLine {
    fn new(sample_rate: u32) -> Self {
        let cap = (sample_rate.max(8_000) as usize) + 128; // 1.0 s + margin
        Self {
            buf_l: vec![0.0; cap],
            buf_r: vec![0.0; cap],
            wpos: 0,
            sm_samples: 0.0,
        }
    }

    fn reset(&mut self) {
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.wpos = 0;
        self.sm_samples = 0.0;
    }

    #[inline(always)]
    fn process(&mut self, xl: f32, xr: f32, target_samples: f32, feedback: f32, smooth_c: f32) -> (f32, f32) {
        let cap = self.buf_l.len();
        let clamped_target = target_samples.clamp(0.0, (cap - 3) as f32);
        self.sm_samples += smooth_c * (clamped_target - self.sm_samples);
        let fb = feedback.clamp(0.0, 0.95);

        if self.sm_samples < 0.5 {
            self.buf_l[self.wpos] = xl;
            self.buf_r[self.wpos] = xr;
            self.wpos = (self.wpos + 1) % cap;
            return (xl, xr);
        }

        let di = self.sm_samples as usize;
        let frac = self.sm_samples - di as f32;
        let i0 = (self.wpos + cap - di) % cap;
        let i1 = if i0 == 0 { cap - 1 } else { i0 - 1 };
        let dl = self.buf_l[i0] + (self.buf_l[i1] - self.buf_l[i0]) * frac;
        let dr = self.buf_r[i0] + (self.buf_r[i1] - self.buf_r[i0]) * frac;

        // Soft-limit feedback sum so high predelay feedback never explodes.
        let wl = (xl + dl * fb).clamp(-4.0, 4.0);
        let wr = (xr + dr * fb).clamp(-4.0, 4.0);
        self.buf_l[self.wpos] = if wl.abs() < 1e-18 { 0.0 } else { wl };
        self.buf_r[self.wpos] = if wr.abs() < 1e-18 { 0.0 } else { wr };
        self.wpos = (self.wpos + 1) % cap;
        (dl, dr)
    }
}

/// Fixed-length stereo delay line used to latency-align ConVerb's dry path and
/// parallel algorithmic branch to `WARP_LATENCY_SAMPLES` when Spectral Warp is active.
struct FixedDelayLine {
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    pos: usize,
}

impl FixedDelayLine {
    fn new(delay_samples: usize) -> Self {
        let len = delay_samples.max(1);
        Self {
            buf_l: vec![0.0; len],
            buf_r: vec![0.0; len],
            pos: 0,
        }
    }

    fn reset(&mut self) {
        self.buf_l.fill(0.0);
        self.buf_r.fill(0.0);
        self.pos = 0;
    }

    #[inline(always)]
    fn process(&mut self, xl: f32, xr: f32) -> (f32, f32) {
        let idx = self.pos;
        let out_l = self.buf_l[idx];
        let out_r = self.buf_r[idx];
        self.buf_l[idx] = xl;
        self.buf_r[idx] = xr;
        let next = idx + 1;
        self.pos = if next < self.buf_l.len() { next } else { 0 };
        (out_l, out_r)
    }
}

/// Complete heap-owned DSP state for one ConVerb node instance.
pub struct ConVerbRuntime {
    sample_rate: u32,
    ir_slot: Arc<ConVerbIrSlot>,
    convolver: DualConvolver,
    warp: SpectralWarpConvolver,
    algo: AlgoEngine,
    predelay: PredelayLine,
    dry_align: FixedDelayLine,
    algo_align: FixedDelayLine,
    eq: WetEq4,
    // Bass-mono 1-pole crossover state on Side channel (120 Hz)
    side_lp: f32,
    // Vintage mode error-feedback quantizer + sample-and-hold states
    qerr_l: f32,
    qerr_r: f32,
    hold_l: f32,
    hold_r: f32,
    hold_phase: f32,
    vintage_lp_l: f32,
    vintage_lp_r: f32,
    // Smoothed wet/send/blend/warp gains
    sm_send: f32,
    sm_mix: f32,
    sm_blend: f32,
    sm_enabled: f32,
    sm_warp: f32,
}

impl ConVerbRuntime {
    pub fn new(sample_rate: u32, ir_slot: Arc<ConVerbIrSlot>) -> Box<Self> {
        let sr = sample_rate.max(8_000);
        Box::new(Self {
            sample_rate: sr,
            ir_slot,
            convolver: DualConvolver::new(sr),
            warp: SpectralWarpConvolver::new(),
            algo: AlgoEngine::new(sr as f32),
            predelay: PredelayLine::new(sr),
            dry_align: FixedDelayLine::new(WARP_LATENCY_SAMPLES as usize),
            algo_align: FixedDelayLine::new(WARP_LATENCY_SAMPLES as usize),
            eq: WetEq4::new(),
            side_lp: 0.0,
            qerr_l: 0.0,
            qerr_r: 0.0,
            hold_l: 0.0,
            hold_r: 0.0,
            hold_phase: 0.0,
            vintage_lp_l: 0.0,
            vintage_lp_r: 0.0,
            sm_send: 1.0,
            sm_mix: 0.40,
            sm_blend: 0.35,
            sm_enabled: 1.0,
            sm_warp: 0.0,
        })
    }

    pub fn reset(&mut self) {
        self.convolver.reset();
        self.warp.reset();
        self.algo.reset();
        self.predelay.reset();
        self.dry_align.reset();
        self.algo_align.reset();
        self.eq.reset();
        self.side_lp = 0.0;
        self.qerr_l = 0.0;
        self.qerr_r = 0.0;
        self.hold_l = 0.0;
        self.hold_r = 0.0;
        self.hold_phase = 0.0;
        self.vintage_lp_l = 0.0;
        self.vintage_lp_r = 0.0;
    }

    #[inline]
    fn min_held_ir_generation(&self) -> u64 {
        [
            self.convolver.min_held_generation(),
            self.warp.min_held_generation(),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(u64::MAX)
    }
}

// ── Host-side per-instance registry (IR metadata, raw IR, waveform preview, safe retirement) ──

/// Snapshot of a ConVerb instance's IR metadata for the UI & project persistence.
#[derive(Clone, Debug)]
pub struct ConVerbUiInfo {
    pub ir_ref: String,
    pub ir_name: String,
    pub ir_category: String,
    pub active_seconds: f32,
    pub ir_size: f32,
    pub ir_decay: f32,
    pub ir_attack_ms: f32,
    pub waveform_key: String,
    pub preview_peaks: Arc<Vec<f32>>,
}

struct ConVerbInstanceEntry {
    /// Raw pointer handed to the audiograph node's state. Owned here and retired
    /// safely off the audio thread when the node is deleted.
    runtime_ptr: *mut ConVerbRuntime,
    ir_slot: Arc<ConVerbIrSlot>,
    sample_rate: u32,
    ir_ref: String,
    ir_name: String,
    ir_category: String,
    raw_ir: Arc<RawIr>,
    shape: IrShape,
    warp_enabled: bool,
    routing: i32,
    waveform_key: String,
    preview_peaks: Arc<Vec<f32>>,
    active_seconds: f32,
}

#[inline]
const fn running_latency_samples(warp_enabled: bool, routing: i32) -> u32 {
    if warp_enabled && routing != ROUTE_ALGO as i32 {
        WARP_LATENCY_SAMPLES
    } else {
        0
    }
}

fn register_waveform_preview(node_id: i32, prepared: &PreparedIr) -> String {
    let key = format!("converb-ir#{node_id}#{}", prepared.generation);
    let sample = eseqlisp::audio::sample::SampleBuffer::from_pcm(
        std::path::PathBuf::from(&key),
        prepared.sample_rate.max(1),
        1,
        prepared.preview_pcm.clone(),
    );
    eseqlisp::audio::sample::register_sample(sample);
    key
}

// Safety: `runtime_ptr` is only dereferenced by the audio thread while live,
// and only reclaimed by `drop` after the retirement grace window.
unsafe impl Send for ConVerbInstanceEntry {}

struct RetiredRuntime {
    ptr: *mut ConVerbRuntime,
    _ir_slot: Arc<ConVerbIrSlot>,
    retired_at: Instant,
}

unsafe impl Send for RetiredRuntime {}

impl Drop for RetiredRuntime {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                drop(Box::from_raw(self.ptr));
            }
            self.ptr = std::ptr::null_mut();
        }
    }
}

struct Registry {
    live: BTreeMap<i32, ConVerbInstanceEntry>,
    retired: VecDeque<RetiredRuntime>,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    live: BTreeMap::new(),
    retired: VecDeque::new(),
});

/// Grace window before freeing a deleted node's heap runtime on the control thread.
/// Well beyond any live audio buffer duration (even 4096 frames @ 44.1 kHz is ~93 ms).
const RETIRE_GRACE: Duration = Duration::from_millis(500);

fn reclaim_retired_locked(reg: &mut Registry) {
    let now = Instant::now();
    while let Some(front) = reg.retired.front() {
        if now.duration_since(front.retired_at) >= RETIRE_GRACE {
            reg.retired.pop_front();
        } else {
            break;
        }
    }
}

/// Allocate a [`ConVerbRuntime`] and initial node state payload (`CONVERB_STATE_SIZE`
/// floats) ready to pass into `audiograph::add_node`.
///
/// The caller MUST call [`register_node`] with the returned handle and `node_id`
/// if `add_node` succeeds, or drop the handle on failure.
pub struct PendingConVerbNode {
    runtime_ptr: *mut ConVerbRuntime,
    ir_slot: Arc<ConVerbIrSlot>,
    sample_rate: u32,
    raw_ir: Arc<RawIr>,
    prepared: Arc<PreparedIr>,
    ir_ref: String,
    ir_name: String,
    ir_category: String,
    shape: IrShape,
    pub initial_state: Vec<f32>,
}

unsafe impl Send for PendingConVerbNode {}

impl Drop for PendingConVerbNode {
    fn drop(&mut self) {
        if !self.runtime_ptr.is_null() {
            unsafe {
                drop(Box::from_raw(self.runtime_ptr));
            }
            self.runtime_ptr = std::ptr::null_mut();
        }
    }
}

/// Prepare a fresh ConVerb instance with the bundled default IR loaded synchronously
/// so the node produces audio on frame 0 without waiting on a background worker.
pub fn create_pending_node(sample_rate: u32) -> PendingConVerbNode {
    let sr = sample_rate.max(8_000);
    let (raw_ir, ir_ref, ir_name, ir_category) = load_default_raw_ir(sr);
    let shape = IrShape::default();
    let ir_slot = ConVerbIrSlot::new();
    let gen = ir_slot.next_generation();
    let prepared = Arc::new(prepare_ir(&raw_ir, shape, gen));
    ir_slot.publish(Arc::clone(&prepared));

    let runtime = ConVerbRuntime::new(sr, Arc::clone(&ir_slot));
    let runtime_ptr = Box::into_raw(runtime);
    let initial_state = build_default_state_floats(sr as f32, runtime_ptr);

    PendingConVerbNode {
        runtime_ptr,
        ir_slot,
        sample_rate: sr,
        raw_ir,
        prepared,
        ir_ref,
        ir_name,
        ir_category,
        shape,
        initial_state,
    }
}

/// Commit a [`PendingConVerbNode`] into the live registry once `add_node` returns `node_id`.
pub fn register_node(node_id: i32, mut pending: PendingConVerbNode) {
    let ptr = pending.runtime_ptr;
    pending.runtime_ptr = std::ptr::null_mut(); // ownership transfers to REGISTRY
    let waveform_key = register_waveform_preview(node_id, &pending.prepared);
    let entry = ConVerbInstanceEntry {
        runtime_ptr: ptr,
        ir_slot: Arc::clone(&pending.ir_slot),
        sample_rate: pending.sample_rate,
        ir_ref: pending.ir_ref.clone(),
        ir_name: pending.ir_name.clone(),
        ir_category: pending.ir_category.clone(),
        raw_ir: Arc::clone(&pending.raw_ir),
        shape: pending.shape,
        warp_enabled: false,
        routing: ROUTE_PARALLEL as i32,
        waveform_key,
        preview_peaks: Arc::new(pending.prepared.preview_peaks.clone()),
        active_seconds: pending.prepared.active_seconds,
    };
    if let Ok(mut reg) = REGISTRY.lock() {
        reclaim_retired_locked(&mut reg);
        if let Some(old) = reg.live.insert(node_id, entry) {
            eseqlisp::audio::sample::unregister_sample(&old.waveform_key);
            reg.retired.push_back(RetiredRuntime {
                ptr: old.runtime_ptr,
                _ir_slot: old.ir_slot,
                retired_at: Instant::now(),
            });
        }
    }
}

/// Retire a ConVerb node on deletion / replacement. Safe to call for any node id
/// (no-op if `node_id` is not a ConVerb).
pub fn clear_instance(node_id: i32) {
    if let Ok(mut reg) = REGISTRY.lock() {
        reclaim_retired_locked(&mut reg);
        if let Some(old) = reg.live.remove(&node_id) {
            eseqlisp::audio::sample::unregister_sample(&old.waveform_key);
            reg.retired.push_back(RetiredRuntime {
                ptr: old.runtime_ptr,
                _ir_slot: old.ir_slot,
                retired_at: Instant::now(),
            });
        }
    }
}

fn load_default_raw_ir(sample_rate: u32) -> (Arc<RawIr>, String, String, String) {
    // Cache the decoded default RawIr per sample rate so spawning multiple ConVerb
    // instances is instantaneous.
    static DEFAULT_CACHE: Mutex<BTreeMap<u32, Arc<RawIr>>> = Mutex::new(BTreeMap::new());
    if let Ok(cache) = DEFAULT_CACHE.lock() {
        if let Some(hit) = cache.get(&sample_rate) {
            return (
                Arc::clone(hit),
                DEFAULT_IR_REF.to_string(),
                DEFAULT_IR_NAME.to_string(),
                "Factory".to_string(),
            );
        }
    }
    let raw = default_ir_path()
        .and_then(|p| decode_raw_ir(&p, sample_rate).ok())
        .unwrap_or_else(|| synthetic_fallback_ir(sample_rate));
    let arc = Arc::new(raw);
    if let Ok(mut cache) = DEFAULT_CACHE.lock() {
        cache.insert(sample_rate, Arc::clone(&arc));
    }
    (
        arc,
        DEFAULT_IR_REF.to_string(),
        DEFAULT_IR_NAME.to_string(),
        "Factory".to_string(),
    )
}

/// Synchronously decode and apply a new IR file to a live ConVerb node (used for
/// drop-load, browser selection, project restore, and offline bounce).
pub fn set_ir_from_path_sync(
    node_id: i32,
    path: &Path,
    reference: &str,
    display_name: &str,
    category: &str,
) -> Result<ConVerbUiInfo, String> {
    let (sample_rate, shape, ir_slot) = {
        let reg = REGISTRY.lock().map_err(|_| "ConVerb registry poisoned".to_string())?;
        let entry = reg
            .live
            .get(&node_id)
            .ok_or_else(|| format!("ConVerb node {node_id} not registered"))?;
        (entry.sample_rate, entry.shape, Arc::clone(&entry.ir_slot))
    };

    let raw = Arc::new(decode_raw_ir(path, sample_rate)?);
    let gen = ir_slot.next_generation();
    let prepared = Arc::new(prepare_ir(&raw, shape, gen));
    ir_slot.publish(Arc::clone(&prepared));

    let peaks = Arc::new(prepared.preview_peaks.clone());
    let active_seconds = prepared.active_seconds;
    let waveform_key = register_waveform_preview(node_id, &prepared);

    if let Ok(mut reg) = REGISTRY.lock() {
        if let Some(entry) = reg.live.get_mut(&node_id) {
            let old_key = std::mem::replace(&mut entry.waveform_key, waveform_key.clone());
            eseqlisp::audio::sample::unregister_sample(&old_key);
            entry.raw_ir = raw;
            entry.ir_ref = reference.to_string();
            entry.ir_name = display_name.to_string();
            entry.ir_category = category.to_string();
            entry.preview_peaks = Arc::clone(&peaks);
            entry.active_seconds = active_seconds;
        }
    }

    Ok(ConVerbUiInfo {
        ir_ref: reference.to_string(),
        ir_name: display_name.to_string(),
        ir_category: category.to_string(),
        active_seconds,
        ir_size: shape.size,
        ir_decay: shape.decay_s,
        ir_attack_ms: shape.attack_ms,
        waveform_key,
        preview_peaks: peaks,
    })
}

/// Apply a raw IR directly (used for in-session undo/redo and rack swaps without re-decoding).
pub fn set_raw_ir_sync(
    node_id: i32,
    raw: Arc<RawIr>,
    reference: &str,
    display_name: &str,
    category: &str,
    shape: Option<IrShape>,
) -> Result<(), String> {
    let (resolved_shape, ir_slot) = {
        let reg = REGISTRY.lock().map_err(|_| "ConVerb registry poisoned".to_string())?;
        let entry = reg
            .live
            .get(&node_id)
            .ok_or_else(|| format!("ConVerb node {node_id} not registered"))?;
        (shape.unwrap_or(entry.shape).sanitized(), Arc::clone(&entry.ir_slot))
    };
    let gen = ir_slot.next_generation();
    let prepared = Arc::new(prepare_ir(&raw, resolved_shape, gen));
    ir_slot.publish(Arc::clone(&prepared));
    let waveform_key = register_waveform_preview(node_id, &prepared);

    if let Ok(mut reg) = REGISTRY.lock() {
        if let Some(entry) = reg.live.get_mut(&node_id) {
            let old_key = std::mem::replace(&mut entry.waveform_key, waveform_key);
            eseqlisp::audio::sample::unregister_sample(&old_key);
            entry.raw_ir = raw;
            entry.ir_ref = reference.to_string();
            entry.ir_name = display_name.to_string();
            entry.ir_category = category.to_string();
            entry.shape = resolved_shape;
            entry.preview_peaks = Arc::new(prepared.preview_peaks.clone());
            entry.active_seconds = prepared.active_seconds;
        }
    }
    Ok(())
}

/// Update `Size` / `Decay` / `Attack` on a live ConVerb node.
/// When `sync` is true (project load, offline bounce), prepares immediately on the
/// caller thread; when false (interactive UI knob drag), dispatches to the coalescing
/// background worker thread.
pub fn update_shape(node_id: i32, new_shape: IrShape, sync: bool) {
    let new_shape = new_shape.sanitized();
    let (raw, ir_slot) = {
        let Ok(mut reg) = REGISTRY.lock() else {
            return;
        };
        let Some(entry) = reg.live.get_mut(&node_id) else {
            return;
        };
        if entry.shape.quantized_key() == new_shape.quantized_key() {
            return;
        }
        entry.shape = new_shape;
        (Arc::clone(&entry.raw_ir), Arc::clone(&entry.ir_slot))
    };

    if sync {
        let gen = ir_slot.next_generation();
        let prepared = Arc::new(prepare_ir(&raw, new_shape, gen));
        ir_slot.publish(Arc::clone(&prepared));
        let waveform_key = register_waveform_preview(node_id, &prepared);
        if let Ok(mut reg) = REGISTRY.lock() {
            if let Some(entry) = reg.live.get_mut(&node_id) {
                let old_key = std::mem::replace(&mut entry.waveform_key, waveform_key);
                eseqlisp::audio::sample::unregister_sample(&old_key);
                entry.preview_peaks = Arc::new(prepared.preview_peaks.clone());
                entry.active_seconds = prepared.active_seconds;
            }
        }
    } else {
        submit_ir_prep_async(
            node_id,
            raw,
            new_shape,
            ir_slot,
            Some(Box::new(move |prepared: Arc<PreparedIr>| {
                let waveform_key = register_waveform_preview(node_id, &prepared);
                if let Ok(mut reg) = REGISTRY.lock() {
                    if let Some(entry) = reg.live.get_mut(&node_id) {
                        if entry.shape.quantized_key() == prepared.shape.quantized_key() {
                            let old_key = std::mem::replace(&mut entry.waveform_key, waveform_key);
                            eseqlisp::audio::sample::unregister_sample(&old_key);
                            entry.preview_peaks = Arc::new(prepared.preview_peaks.clone());
                            entry.active_seconds = prepared.active_seconds;
                        } else {
                            eseqlisp::audio::sample::unregister_sample(&waveform_key);
                        }
                    } else {
                        eseqlisp::audio::sample::unregister_sample(&waveform_key);
                    }
                }
            })),
        );
    }
}

/// Update one IR shape field (`Attack`, `Decay`, or `Size`) from a live param push.
pub fn on_shape_param_written(node_id: i32, node_param_idx: u64, value: f32, sync: bool) {
    let mut shape = {
        let Ok(reg) = REGISTRY.lock() else {
            return;
        };
        let Some(entry) = reg.live.get(&node_id) else {
            return;
        };
        entry.shape
    };
    match node_param_idx {
        CONVERB_PARAM_IR_ATTACK_MS => shape.attack_ms = value,
        CONVERB_PARAM_IR_DECAY_S => shape.decay_s = value,
        CONVERB_PARAM_IR_SIZE => shape.size = value,
        _ => return,
    }
    update_shape(node_id, shape, sync);
}

/// Query current IR info for UI publication / project save.
pub fn ui_info_for(node_id: i32) -> Option<ConVerbUiInfo> {
    let reg = REGISTRY.lock().ok()?;
    let entry = reg.live.get(&node_id)?;
    Some(ConVerbUiInfo {
        ir_ref: entry.ir_ref.clone(),
        ir_name: entry.ir_name.clone(),
        ir_category: entry.ir_category.clone(),
        active_seconds: entry.active_seconds,
        ir_size: entry.shape.size,
        ir_decay: entry.shape.decay_s,
        ir_attack_ms: entry.shape.attack_ms,
        waveform_key: entry.waveform_key.clone(),
        preview_peaks: Arc::clone(&entry.preview_peaks),
    })
}

pub fn waveform_key_for(node_id: i32) -> Option<String> {
    REGISTRY
        .lock()
        .ok()
        .and_then(|reg| reg.live.get(&node_id).map(|e| e.waveform_key.clone()))
}

pub fn ir_duration_label_for(node_id: i32) -> Option<String> {
    let reg = REGISTRY.lock().ok()?;
    let e = reg.live.get(&node_id)?;
    let pct = (e.shape.size * 100.0).round() as i32;
    Some(format!("{pct}% / {:.2} s", e.active_seconds))
}

pub fn ir_ref_for(node_id: i32) -> Option<String> {
    REGISTRY
        .lock()
        .ok()
        .and_then(|reg| reg.live.get(&node_id).map(|e| e.ir_ref.clone()))
}

pub fn ir_name_for(node_id: i32) -> Option<String> {
    REGISTRY
        .lock()
        .ok()
        .and_then(|reg| reg.live.get(&node_id).map(|e| e.ir_name.clone()))
}

pub fn raw_ir_for(node_id: i32) -> Option<(Arc<RawIr>, String, String, String, IrShape)> {
    let reg = REGISTRY.lock().ok()?;
    let e = reg.live.get(&node_id)?;
    Some((
        Arc::clone(&e.raw_ir),
        e.ir_ref.clone(),
        e.ir_name.clone(),
        e.ir_category.clone(),
        e.shape,
    ))
}

/// True if `node_param_idx` is one of the IR shaping parameters (`Attack`, `Decay`, `Size`).
#[inline]
pub fn is_ir_shape_param(node_param_idx: u64) -> bool {
    matches!(
        node_param_idx,
        CONVERB_PARAM_IR_ATTACK_MS | CONVERB_PARAM_IR_DECAY_S | CONVERB_PARAM_IR_SIZE
    )
}

/// True if `node_param_idx` can change ConVerb's running PDC latency (`Warp` or `Routing`).
#[inline]
pub fn is_latency_param(node_param_idx: u64) -> bool {
    matches!(
        node_param_idx,
        CONVERB_PARAM_WARP_ENABLED | CONVERB_PARAM_ROUTING
    )
}

/// Running algorithm latency in samples for a live ConVerb node (`0` in Classic /
/// Algo-only mode, [`WARP_LATENCY_SAMPLES`] when Spectral Warp is engaged).
pub fn latency_samples_for(node_id: i32) -> u32 {
    REGISTRY
        .lock()
        .ok()
        .and_then(|reg| reg.live.get(&node_id).map(|e| e.ir_slot.reported_latency()))
        .unwrap_or(0)
}

/// Update a live ConVerb node's published latency immediately on the control thread
/// when `warp` or `routing` changes (also mirrored on the audio thread for automation).
pub fn on_latency_param_written(node_id: i32, node_param_idx: u64, value: f32) {
    if let Ok(mut reg) = REGISTRY.lock() {
        if let Some(entry) = reg.live.get_mut(&node_id) {
            match node_param_idx {
                CONVERB_PARAM_WARP_ENABLED => entry.warp_enabled = value >= 0.5,
                CONVERB_PARAM_ROUTING => entry.routing = value.round() as i32,
                _ => return,
            }
            let lat = running_latency_samples(entry.warp_enabled, entry.routing);
            entry.ir_slot.set_reported_latency(lat);
        }
    }
}

/// Synchronize a ConVerb node's published latency from saved defaults (project load / restore).
pub fn sync_latency_state(node_id: i32, warp_enabled: bool, routing: i32) {
    if let Ok(mut reg) = REGISTRY.lock() {
        if let Some(entry) = reg.live.get_mut(&node_id) {
            entry.warp_enabled = warp_enabled;
            entry.routing = routing;
            let lat = running_latency_samples(warp_enabled, routing);
            entry.ir_slot.set_reported_latency(lat);
        }
    }
}

// ── State pointer packing helpers ──

#[inline]
fn pack_ptr(ptr: *mut ConVerbRuntime) -> (f32, f32) {
    let addr = ptr as usize as u64;
    let lo = (addr & 0xffff_ffff) as u32;
    let hi = ((addr >> 32) & 0xffff_ffff) as u32;
    (f32::from_bits(lo), f32::from_bits(hi))
}

#[inline]
unsafe fn unpack_ptr(s: *const f32) -> *mut ConVerbRuntime {
    let lo = (*s.add(ST_RUNTIME_PTR_LO)).to_bits() as u64;
    let hi = (*s.add(ST_RUNTIME_PTR_HI)).to_bits() as u64;
    ((hi << 32) | lo) as usize as *mut ConVerbRuntime
}

fn build_default_state_floats(sample_rate: f32, runtime_ptr: *mut ConVerbRuntime) -> Vec<f32> {
    let mut s = vec![0.0f32; CONVERB_STATE_SIZE];
    s[ST_ENABLED] = 1.0;
    s[ST_SEND_DB] = 0.0;
    s[ST_PREDELAY_MS] = 0.0;
    s[ST_PREDELAY_SYNC] = 0.0;
    s[ST_PREDELAY_DIV] = 4.0; // 1/16
    s[ST_PREDELAY_FEEDBACK] = 0.0;
    s[ST_ROUTING] = ROUTE_PARALLEL;
    s[ST_BLEND] = 0.35;
    s[ST_IR_ATTACK_MS] = 0.0;
    s[ST_IR_DECAY_S] = MAX_IR_DECAY_S;
    s[ST_IR_SIZE] = 1.0;
    s[ST_ALGO_MODE] = ALGO_HALL as f32;
    s[ST_FREEZE] = 0.0;
    s[ST_FREEZE_IN] = 0.0;
    s[ST_ALGO_DELAY_MS] = 0.0;
    s[ST_ALGO_MOD] = 0.35;
    s[ST_ALGO_DIFFUSION] = 0.75;
    s[ST_ALGO_DECAY_S] = 2.5;
    s[ST_ALGO_SIZE] = 0.5;
    s[ST_ALGO_DAMPING] = 0.35;
    s[ST_SHIMMER_PITCH] = 12.0;
    s[ST_SHIMMER_AMT] = 0.5;
    s[ST_EQ_ENABLED] = 1.0;
    for (i, d) in CONVERB_EQ_DEFAULTS.iter().enumerate() {
        let base = ST_EQ_BANDS_BASE + i * EQ_PARAMS_PER_BAND;
        s[base + EQ_OFFSET_ENABLED] = if d.enabled { 1.0 } else { 0.0 };
        s[base + EQ_OFFSET_TYPE] = d.filter_type;
        s[base + EQ_OFFSET_FREQ] = d.freq;
        s[base + EQ_OFFSET_GAIN] = d.gain;
        s[base + EQ_OFFSET_Q] = d.q;
    }
    s[ST_STEREO] = 1.0;
    s[ST_VINTAGE] = VINTAGE_OFF;
    s[ST_BASS_MONO] = 0.0;
    s[ST_MIX] = 0.40;
    s[ST_BPM] = 120.0;
    s[ST_WARP_ENABLED] = 0.0;
    s[ST_WARP_SCAN] = 0.0;
    s[ST_WARP_RATE] = 1.0;
    s[ST_WARP_WINDOW] = 1.0;
    s[ST_WARP_TILT] = 0.0;
    s[ST_WARP_SHIFT] = 0.0;
    s[ST_WARP_DISPERSE] = 0.0;
    s[ST_SAMPLE_RATE] = sample_rate;
    s[ST_QUIET_FRAMES] = 0.0;
    let (lo, hi) = pack_ptr(runtime_ptr);
    s[ST_RUNTIME_PTR_LO] = lo;
    s[ST_RUNTIME_PTR_HI] = hi;
    s
}

// ── AudioGraph NodeVTable callbacks ──

#[inline(always)]
fn mod_signal(x: f32) -> f32 {
    if x.is_finite() {
        x.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[inline(always)]
fn mod_depth(x: f32) -> f32 {
    if x.is_finite() {
        x.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[inline(always)]
fn one_pole_coef(cutoff_hz: f32, fs: f32) -> f32 {
    (1.0 - (-std::f32::consts::TAU * cutoff_hz / fs.max(1.0)).exp()).clamp(0.0, 1.0)
}

unsafe extern "C" fn converb_init(
    state: *mut c_void,
    sample_rate: c_int,
    _max_block: c_int,
    initial_state: *const c_void,
) {
    let s = state as *mut f32;
    if !initial_state.is_null() {
        std::ptr::copy_nonoverlapping(initial_state as *const f32, s, CONVERB_STATE_SIZE);
        *s.add(ST_SAMPLE_RATE) = (sample_rate.max(8_000)) as f32;
        return;
    }
    let defaults = build_default_state_floats(sample_rate.max(8_000) as f32, std::ptr::null_mut());
    std::ptr::copy_nonoverlapping(defaults.as_ptr(), s, CONVERB_STATE_SIZE);
}

unsafe extern "C" fn converb_reset(state: *mut c_void) {
    let s = state as *mut f32;
    *s.add(ST_QUIET_FRAMES) = 0.0;
    let ptr = unpack_ptr(s);
    if !ptr.is_null() {
        (*ptr).reset();
    }
}

unsafe extern "C" fn converb_process(
    inp: *const *mut f32,
    out: *const *mut f32,
    nframes: c_int,
    state: *mut c_void,
    _buffers: *mut c_void,
) {
    if nframes <= 0 || state.is_null() {
        return;
    }
    let nf = nframes as usize;
    let s = state as *mut f32;
    let in_l_ptr = *inp.add(0);
    let in_r_ptr = *inp.add(1);
    let out_l_ptr = *out.add(0);
    let out_r_ptr = *out.add(1);

    let rt_ptr = unpack_ptr(s);
    if rt_ptr.is_null() {
        // Fallback passthrough if a test creates the node without a runtime.
        if !in_l_ptr.is_null() && !out_l_ptr.is_null() {
            std::ptr::copy_nonoverlapping(in_l_ptr, out_l_ptr, nf);
        }
        if !in_r_ptr.is_null() && !out_r_ptr.is_null() {
            std::ptr::copy_nonoverlapping(in_r_ptr, out_r_ptr, nf);
        }
        return;
    }
    let rt = &mut *rt_ptr;
    let fs = crate::effects::safe_sample_rate(*s.add(ST_SAMPLE_RATE));

    let ir_slot_ptr: *const ConVerbIrSlot = Arc::as_ptr(&rt.ir_slot);
    let enabled = *s.add(ST_ENABLED) >= 0.5;
    let freeze = *s.add(ST_FREEZE) >= 0.5;
    let warp_enabled = *s.add(ST_WARP_ENABLED) >= 0.5;
    let routing = (*s.add(ST_ROUTING)).round() as i32;
    let uses_convo = routing != ROUTE_ALGO as i32;
    let uses_algo = routing != ROUTE_CONVO as i32;
    let reported_latency = running_latency_samples(warp_enabled, routing);
    (*ir_slot_ptr).set_reported_latency(reported_latency);

    // Tail sleep: hold long enough for predelay + active IR + algo decay tail + dry align.
    // Never sleep while Freeze is active.
    let base_warp_rate = (*s.add(ST_WARP_RATE)).clamp(-2.0, 2.0);
    let warp_hold = if warp_enabled && base_warp_rate.abs() < 0.25 {
        2.5
    } else {
        0.0
    };
    let hold_seconds = (if uses_convo {
        rt.convolver.active_ir_seconds().max(warp_hold)
    } else {
        0.0
    })
    .max(if uses_algo { 1.5 } else { 0.5 })
        + (reported_latency as f32 / fs)
        + 0.6;
    let hold_frames = (hold_seconds * fs).min(super::tail_sleep::QUIET_FRAMES_CAP);

    let count_quiet = match super::tail_sleep::sleep_or_count(
        s.add(ST_QUIET_FRAMES),
        inp,
        2,
        out,
        2,
        nframes,
        hold_frames,
        enabled && !freeze,
    ) {
        Some(c) => c,
        None => {
            // While sleeping, snap both convolvers immediately to the latest IR so
            // no idle crossfade ever pins a retired IR past reclamation.
            rt.convolver.snap_to_latest(&*ir_slot_ptr);
            rt.warp.snap_to_latest(&*ir_slot_ptr);
            let min_gen = rt.min_held_ir_generation();
            (*ir_slot_ptr).mark_audio_block_done(min_gen);
            return;
        }
    };

    // Poll active convolver(s) and snap any completely bypassed convolver so it
    // never holds stale IR pointers across mode switches.
    if !uses_convo {
        rt.convolver.snap_to_latest(&*ir_slot_ptr);
        rt.warp.snap_to_latest(&*ir_slot_ptr);
    } else if rt.sm_warp <= 0.0 && !warp_enabled {
        rt.convolver.poll_slot(&*ir_slot_ptr);
        rt.warp.snap_to_latest(&*ir_slot_ptr);
    } else if rt.sm_warp >= 1.0 && warp_enabled {
        rt.warp.poll_slot(&*ir_slot_ptr);
        rt.convolver.snap_to_latest(&*ir_slot_ptr);
    } else {
        rt.convolver.poll_slot(&*ir_slot_ptr);
        rt.warp.poll_slot(&*ir_slot_ptr);
    }

    // Read block parameters.
    let send_db = (*s.add(ST_SEND_DB)).clamp(-60.0, 0.0);
    let target_send = if send_db <= -59.5 {
        0.0
    } else {
        10.0_f32.powf(send_db / 20.0)
    };

    let predelay_sync = *s.add(ST_PREDELAY_SYNC) >= 0.5;
    let predelay_ms = if predelay_sync {
        let div_idx = ((*s.add(ST_PREDELAY_DIV)).round() as isize)
            .clamp(0, (PREDELAY_SYNC_BEATS.len() - 1) as isize) as usize;
        let bpm = (*s.add(ST_BPM)).clamp(20.0, 300.0);
        let beat_ms = 60_000.0 / bpm;
        (PREDELAY_SYNC_BEATS[div_idx] * beat_ms).min(1_000.0)
    } else {
        (*s.add(ST_PREDELAY_MS)).clamp(0.0, 500.0)
    };
    let predelay_samples = predelay_ms * 0.001 * fs;
    let predelay_fb = (*s.add(ST_PREDELAY_FEEDBACK)).clamp(0.0, 0.95);

    let base_blend = (*s.add(ST_BLEND)).clamp(0.0, 1.0);
    let base_mix = (*s.add(ST_MIX)).clamp(0.0, 1.0);
    let base_algo_decay = (*s.add(ST_ALGO_DECAY_S)).clamp(0.2, 60.0);
    let base_algo_size = (*s.add(ST_ALGO_SIZE)).clamp(0.0, 1.0);
    let base_warp_scan = (*s.add(ST_WARP_SCAN)).clamp(0.0, 1.0);
    let base_warp_window = (*s.add(ST_WARP_WINDOW)).clamp(0.05, 1.0);
    let base_warp_tilt = (*s.add(ST_WARP_TILT)).clamp(-1.0, 1.0);
    let base_warp_shift = (*s.add(ST_WARP_SHIFT)).clamp(-12.0, 12.0);
    let base_warp_disperse = (*s.add(ST_WARP_DISPERSE)).clamp(-1.0, 1.0);

    let algo_mode = ((*s.add(ST_ALGO_MODE)).round() as isize).clamp(0, ALGO_SHIMMER as isize) as usize;
    let freeze_in = *s.add(ST_FREEZE_IN) >= 0.5;
    let algo_delay_ms = (*s.add(ST_ALGO_DELAY_MS)).clamp(0.0, 500.0);
    let algo_mod = (*s.add(ST_ALGO_MOD)).clamp(0.0, 1.0);
    let algo_diffusion = (*s.add(ST_ALGO_DIFFUSION)).clamp(0.0, 1.0);
    let algo_damping = (*s.add(ST_ALGO_DAMPING)).clamp(0.0, 1.0);
    let shimmer_pitch = (*s.add(ST_SHIMMER_PITCH)).clamp(-24.0, 24.0);
    let shimmer_amt = (*s.add(ST_SHIMMER_AMT)).clamp(0.0, 1.0);

    let eq_enabled = *s.add(ST_EQ_ENABLED) >= 0.5;
    let eq_params: [EqBandParam; CONVERB_EQ_BANDS] = std::array::from_fn(|i| {
        let base = ST_EQ_BANDS_BASE + i * EQ_PARAMS_PER_BAND;
        EqBandParam {
            enabled: *s.add(base + EQ_OFFSET_ENABLED) >= 0.5,
            filter_type: *s.add(base + EQ_OFFSET_TYPE),
            freq: *s.add(base + EQ_OFFSET_FREQ),
            gain: *s.add(base + EQ_OFFSET_GAIN),
            q: *s.add(base + EQ_OFFSET_Q),
        }
    });
    rt.eq.update_targets(eq_enabled, &eq_params, fs);

    let stereo_width = (*s.add(ST_STEREO)).clamp(0.0, 2.0);
    let vintage_mode = (*s.add(ST_VINTAGE)).round().clamp(0.0, 3.0) as i32;
    let bass_mono = *s.add(ST_BASS_MONO) >= 0.5;

    // Host voice modulator inputs (ports 2..=5)
    let mod_ptrs: [*const f32; 4] = [
        *inp.add(2) as *const f32,
        *inp.add(3) as *const f32,
        *inp.add(4) as *const f32,
        *inp.add(5) as *const f32,
    ];
    let md_mix: [f32; 4] = std::array::from_fn(|k| mod_depth(*s.add(ST_MOD_MIX_DEPTH_1 + k)));
    let md_blend: [f32; 4] = std::array::from_fn(|k| mod_depth(*s.add(ST_MOD_BLEND_DEPTH_1 + k)));
    let md_decay: [f32; 4] =
        std::array::from_fn(|k| mod_depth(*s.add(ST_MOD_ALGO_DECAY_DEPTH_1 + k)));
    let md_size: [f32; 4] =
        std::array::from_fn(|k| mod_depth(*s.add(ST_MOD_ALGO_SIZE_DEPTH_1 + k)));
    let md_w_scan: [f32; 4] =
        std::array::from_fn(|k| mod_depth(*s.add(ST_MOD_WARP_SCAN_DEPTH_1 + k)));
    let md_w_rate: [f32; 4] =
        std::array::from_fn(|k| mod_depth(*s.add(ST_MOD_WARP_RATE_DEPTH_1 + k)));
    let md_w_window: [f32; 4] =
        std::array::from_fn(|k| mod_depth(*s.add(ST_MOD_WARP_WINDOW_DEPTH_1 + k)));
    let md_w_tilt: [f32; 4] =
        std::array::from_fn(|k| mod_depth(*s.add(ST_MOD_WARP_TILT_DEPTH_1 + k)));
    let md_w_shift: [f32; 4] =
        std::array::from_fn(|k| mod_depth(*s.add(ST_MOD_WARP_SHIFT_DEPTH_1 + k)));
    let md_w_disperse: [f32; 4] =
        std::array::from_fn(|k| mod_depth(*s.add(ST_MOD_WARP_DISPERSE_DEPTH_1 + k)));

    let smooth_fast = one_pole_coef(80.0, fs);
    let smooth_warp = one_pole_coef(18.0, fs);
    let smooth_eq = one_pole_coef(60.0, fs);
    let side_lp_c = one_pole_coef(120.0, fs);
    let target_enabled = if enabled { 1.0 } else { 0.0 };
    let target_warp = if warp_enabled { 1.0 } else { 0.0 };

    // Vintage character parameters (error-feedback quantization + downsampling + warm LPF)
    let (v_quant, v_rate_step, v_lp_c) = match vintage_mode {
        1 => (16_384.0_f32, 28_000.0 / fs, one_pole_coef(12_000.0, fs)), // Subtle ~14-bit / 28 kHz
        2 => (4_096.0_f32, 20_000.0 / fs, one_pole_coef(8_500.0, fs)),   // Medium ~12-bit / 20 kHz
        3 => (1_024.0_f32, 14_000.0 / fs, one_pole_coef(5_500.0, fs)),   // Heavy ~10-bit / 14 kHz
        _ => (0.0, 1.0, 1.0),
    };

    let mut internal_peak = 0.0f32;

    for i in 0..nf {
        let dry_l = if in_l_ptr.is_null() { 0.0 } else { *in_l_ptr.add(i) };
        let dry_r = if in_r_ptr.is_null() { 0.0 } else { *in_r_ptr.add(i) };

        // Per-sample host modulation sums
        let mut m_mix = 0.0f32;
        let mut m_blend = 0.0f32;
        let mut m_decay = 0.0f32;
        let mut m_size = 0.0f32;
        let mut m_w_scan = 0.0f32;
        let mut m_w_rate = 0.0f32;
        let mut m_w_window = 0.0f32;
        let mut m_w_tilt = 0.0f32;
        let mut m_w_shift = 0.0f32;
        let mut m_w_disperse = 0.0f32;
        for k in 0..4 {
            let p = mod_ptrs[k];
            if !p.is_null() {
                let v = mod_signal(*p.add(i));
                m_mix += v * md_mix[k];
                m_blend += v * md_blend[k];
                m_decay += v * md_decay[k];
                m_size += v * md_size[k];
                m_w_scan += v * md_w_scan[k];
                m_w_rate += v * md_w_rate[k];
                m_w_window += v * md_w_window[k];
                m_w_tilt += v * md_w_tilt[k];
                m_w_shift += v * md_w_shift[k];
                m_w_disperse += v * md_w_disperse[k];
            }
        }

        rt.sm_send += smooth_fast * (target_send - rt.sm_send);
        rt.sm_mix += smooth_fast * ((base_mix + m_mix).clamp(0.0, 1.0) - rt.sm_mix);
        rt.sm_blend += smooth_fast * ((base_blend + m_blend).clamp(0.0, 1.0) - rt.sm_blend);
        rt.sm_enabled += smooth_fast * (target_enabled - rt.sm_enabled);
        rt.sm_warp += smooth_warp * (target_warp - rt.sm_warp);
        if (rt.sm_warp - target_warp).abs() < 1e-4 {
            rt.sm_warp = target_warp;
        }

        // Input send + predelay with feedback
        let sent_l = dry_l * rt.sm_send;
        let sent_r = dry_r * rt.sm_send;
        let (pre_l, pre_r) =
            rt.predelay
                .process(sent_l, sent_r, predelay_samples, predelay_fb, smooth_fast);

        let warp_params = WarpParams {
            scan: (base_warp_scan + m_w_scan).clamp(0.0, 1.0),
            rate: (base_warp_rate + m_w_rate * 4.0).clamp(-2.0, 2.0),
            window: (base_warp_window + m_w_window * 0.95).clamp(0.05, 1.0),
            tilt: (base_warp_tilt + m_w_tilt * 2.0).clamp(-1.0, 1.0),
            shift_semitones: (base_warp_shift + m_w_shift * 24.0).clamp(-12.0, 12.0),
            disperse: (base_warp_disperse + m_w_disperse * 2.0).clamp(-1.0, 1.0),
        };

        let algo_params = AlgoParams {
            mode: algo_mode,
            decay_s: (base_algo_decay * 2.0_f32.powf(m_decay * 3.0)).clamp(0.2, 60.0),
            size: (base_algo_size + m_size).clamp(0.0, 1.0),
            damping: algo_damping,
            mod_depth: algo_mod,
            diffusion: algo_diffusion,
            algo_delay_ms,
            freeze,
            freeze_in,
            shimmer_pitch,
            shimmer_amount: shimmer_amt,
        };

        let mut run_convo = |xl: f32, xr: f32| -> (f32, f32) {
            let w = rt.sm_warp;
            if w <= 0.0 {
                rt.convolver.process_sample(xl, xr)
            } else if w >= 1.0 {
                rt.warp.process_sample(xl, xr, warp_params)
            } else {
                let (cl, cr) = rt.convolver.process_sample(xl, xr);
                let (wl, wr) = rt.warp.process_sample(xl, xr, warp_params);
                let angle = w * std::f32::consts::FRAC_PI_2;
                let gc = angle.cos();
                let gw = angle.sin();
                (cl * gc + wl * gw, cr * gc + wr * gw)
            }
        };

        // Keep dry alignment buffer continuously fed so Classic <-> Warp crossfades are click-free.
        let (dry_aligned_l, dry_aligned_r) = rt.dry_align.process(dry_l, dry_r);

        // Route through Convo / Algo engines (skipping unused engine completely)
        let (mut wet_l, mut wet_r) = match routing {
            0 => {
                // Serial: Convo -> Algo
                let (cl, cr) = run_convo(pre_l, pre_r);
                rt.algo.process_sample(cl, cr, &algo_params)
            }
            2 => {
                // Algo only
                rt.algo.process_sample(pre_l, pre_r, &algo_params)
            }
            3 => {
                // Convo only
                run_convo(pre_l, pre_r)
            }
            _ => {
                // Parallel with linear blend (0 = 100% Convo, 1 = 100% Algo).
                // Align Algo to WARP_LATENCY_SAMPLES when Warp is engaged.
                let (cl, cr) = run_convo(pre_l, pre_r);
                let (al_raw, ar_raw) = rt.algo.process_sample(pre_l, pre_r, &algo_params);
                let (al_del, ar_del) = rt.algo_align.process(al_raw, ar_raw);
                let w = rt.sm_warp;
                let al = al_raw * (1.0 - w) + al_del * w;
                let ar = ar_raw * (1.0 - w) + ar_del * w;
                let b = rt.sm_blend;
                (cl * (1.0 - b) + al * b, cr * (1.0 - b) + ar * b)
            }
        };

        // 4-band wet EQ
        (wet_l, wet_r) = rt.eq.process_sample(wet_l, wet_r, smooth_eq);

        // Stereo width (Mid/Side) + Bass Mono (<120 Hz on Side channel)
        let mid = 0.5 * (wet_l + wet_r);
        let mut side = 0.5 * (wet_l - wet_r) * stereo_width;
        if bass_mono {
            rt.side_lp += side_lp_c * (side - rt.side_lp);
            if rt.side_lp.abs() < 1e-18 {
                rt.side_lp = 0.0;
            }
            side -= rt.side_lp;
        }
        wet_l = mid + side;
        wet_r = mid - side;

        // Vintage character (error-feedback word-length quantization + gentle S&H + LPF)
        if vintage_mode > 0 {
            rt.hold_phase += v_rate_step;
            if rt.hold_phase >= 1.0 {
                rt.hold_phase -= 1.0;
                let ql_in = wet_l + rt.qerr_l;
                let ql = (ql_in * v_quant).round() / v_quant;
                rt.qerr_l = (ql_in - ql).clamp(-0.05, 0.05);
                let qr_in = wet_r + rt.qerr_r;
                let qr = (qr_in * v_quant).round() / v_quant;
                rt.qerr_r = (qr_in - qr).clamp(-0.05, 0.05);
                rt.hold_l = ql;
                rt.hold_r = qr;
            }
            rt.vintage_lp_l += v_lp_c * (rt.hold_l - rt.vintage_lp_l);
            rt.vintage_lp_r += v_lp_c * (rt.hold_r - rt.vintage_lp_r);
            wet_l = rt.vintage_lp_l;
            wet_r = rt.vintage_lp_r;
        }

        internal_peak = internal_peak.max(wet_l.abs()).max(wet_r.abs());

        // Dry/Wet mix + smooth bypass crossfade.
        // When Warp is active on a convolution routing, dry is delayed by
        // WARP_LATENCY_SAMPLES so Dry/Wet and PDC stay sample-aligned.
        let dry_warp_blend = if uses_convo { rt.sm_warp } else { 0.0 };
        let dry_eff_l = dry_l * (1.0 - dry_warp_blend) + dry_aligned_l * dry_warp_blend;
        let dry_eff_r = dry_r * (1.0 - dry_warp_blend) + dry_aligned_r * dry_warp_blend;
        let mixed_l = dry_eff_l * (1.0 - rt.sm_mix) + wet_l * rt.sm_mix;
        let mixed_r = dry_eff_r * (1.0 - rt.sm_mix) + wet_r * rt.sm_mix;
        let out_l = dry_l + (mixed_l - dry_l) * rt.sm_enabled;
        let out_r = dry_r + (mixed_r - dry_r) * rt.sm_enabled;

        if !out_l_ptr.is_null() {
            *out_l_ptr.add(i) = if out_l.is_finite() { out_l } else { 0.0 };
        }
        if !out_r_ptr.is_null() {
            *out_r_ptr.add(i) = if out_r.is_finite() { out_r } else { 0.0 };
        }
    }

    super::tail_sleep::note_block(s.add(ST_QUIET_FRAMES), count_quiet, internal_peak, nf);
    let min_gen = rt.min_held_ir_generation();
    (*ir_slot_ptr).mark_audio_block_done(min_gen);
}

pub fn converb_vtable() -> NodeVTable {
    NodeVTable {
        process: Some(converb_process),
        init: Some(converb_init),
        reset: Some(converb_reset),
        ..NodeVTable::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effects::converb::algo::{ALGO_GALAXY, ALGO_HALL, ALGO_PLATE, ALGO_SHIMMER};
    use crate::effects::converb::eq::EQ_TYPE_LOW_CUT;

    struct TestNode {
        state: Vec<f32>,
        node_id: i32,
    }

    impl TestNode {
        fn new(node_id: i32, sr: u32) -> Self {
            let pending = create_pending_node(sr);
            let mut state = vec![0.0f32; CONVERB_STATE_SIZE];
            unsafe {
                converb_init(
                    state.as_mut_ptr() as *mut c_void,
                    sr as c_int,
                    512,
                    pending.initial_state.as_ptr() as *const c_void,
                );
            }
            register_node(node_id, pending);
            Self { state, node_id }
        }

        fn process(&mut self, in_l: &[f32], in_r: &[f32]) -> (Vec<f32>, Vec<f32>) {
            let nf = in_l.len();
            let mut out_l = vec![0.0f32; nf];
            let mut out_r = vec![0.0f32; nf];
            let mut l_in = in_l.to_vec();
            let mut r_in = in_r.to_vec();
            let in_ptrs: [*mut f32; 6] = [
                l_in.as_mut_ptr(),
                r_in.as_mut_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            ];
            let out_ptrs: [*mut f32; 2] = [out_l.as_mut_ptr(), out_r.as_mut_ptr()];
            unsafe {
                converb_process(
                    in_ptrs.as_ptr(),
                    out_ptrs.as_ptr(),
                    nf as c_int,
                    self.state.as_mut_ptr() as *mut c_void,
                    std::ptr::null_mut(),
                );
            }
            (out_l, out_r)
        }
    }

    impl Drop for TestNode {
        fn drop(&mut self) {
            clear_instance(self.node_id);
        }
    }

    #[test]
    fn all_four_routing_modes_and_four_algo_tanks_produce_finite_wet_tails() {
        let sr = 48_000;
        let mut node = TestNode::new(901_001, sr);
        // Set a known delta+tail IR so convolution is deterministic regardless of disk assets.
        let mut h = vec![0.0f32; 2048];
        h[0] = 0.5;
        h[400] = 0.25;
        let raw = Arc::new(RawIr::from_stereo_unnormalized(h.clone(), h, sr));
        set_raw_ir_sync(node.node_id, raw, "test", "Test", "Test", None).unwrap();

        node.state[ST_MIX] = 1.0; // 100% wet

        for routing in [ROUTE_SERIAL, ROUTE_PARALLEL, ROUTE_ALGO, ROUTE_CONVO] {
            node.state[ST_ROUTING] = routing;
            for algo_mode in [ALGO_HALL, ALGO_PLATE, ALGO_GALAXY, ALGO_SHIMMER] {
                node.state[ST_ALGO_MODE] = algo_mode as f32;
                unsafe { converb_reset(node.state.as_mut_ptr() as *mut c_void) };

                let mut in_l = vec![0.0f32; 4096];
                let mut in_r = vec![0.0f32; 4096];
                in_l[0] = 1.0;
                in_r[0] = 1.0;
                let (ol, or) = node.process(&in_l, &in_r);

                let peak = ol
                    .iter()
                    .chain(or.iter())
                    .fold(0.0f32, |m, &s| {
                        assert!(s.is_finite(), "non-finite sample in routing={routing} algo={algo_mode}");
                        m.max(s.abs())
                    });
                assert!(
                    peak > 1e-3,
                    "expected audible wet output for routing={routing} algo={algo_mode}, peak={peak}"
                );
            }
        }
    }

    #[test]
    fn freeze_sustains_algorithmic_tail_indefinitely() {
        let sr = 48_000;
        let mut node = TestNode::new(901_002, sr);
        node.state[ST_ROUTING] = ROUTE_ALGO;
        node.state[ST_MIX] = 1.0;
        node.state[ST_ALGO_MODE] = ALGO_PLATE as f32;
        node.state[ST_ALGO_DECAY_S] = 1.0;

        // Feed a burst to energize the tank.
        let mut burst = vec![0.0f32; 2048];
        for i in 0..512 {
            burst[i] = (i as f32 * 0.13).sin() * 0.5;
        }
        let _ = node.process(&burst, &burst);

        // Engage Freeze and feed 3 seconds of silence.
        node.state[ST_FREEZE] = 1.0;
        node.state[ST_FREEZE_IN] = 0.0;
        let silence = vec![0.0f32; 4096];
        let mut last_rms = 0.0f32;
        for _ in 0..35 {
            let (ol, or) = node.process(&silence, &silence);
            let sum_sq: f32 = ol.iter().chain(or.iter()).map(|&x| x * x).sum();
            last_rms = (sum_sq / (ol.len() * 2) as f32).sqrt();
        }
        assert!(
            last_rms > 1e-3,
            "expected frozen tail to sustain after 3s of silence, got rms={last_rms}"
        );
    }

    #[test]
    fn wet_eq_low_cut_attenuates_sub_bass_and_bass_mono_collapses_low_side() {
        let sr = 48_000;
        let mut node = TestNode::new(901_003, sr);
        let raw = Arc::new(RawIr::from_stereo_unnormalized(vec![1.0], vec![1.0], sr));
        set_raw_ir_sync(node.node_id, raw, "delta", "Delta", "Test", None).unwrap();

        node.state[ST_ROUTING] = ROUTE_CONVO;
        node.state[ST_MIX] = 1.0;
        node.state[ST_EQ_ENABLED] = 1.0;
        node.state[ST_EQ_BANDS_BASE + EQ_OFFSET_ENABLED] = 1.0;
        node.state[ST_EQ_BANDS_BASE + EQ_OFFSET_TYPE] = EQ_TYPE_LOW_CUT;
        node.state[ST_EQ_BANDS_BASE + EQ_OFFSET_FREQ] = 1_000.0;

        // 50 Hz sine should be strongly attenuated by 1 kHz low-cut.
        let n = 4096;
        let sine: Vec<f32> = (0..n)
            .map(|i| (std::f32::consts::TAU * 50.0 * i as f32 / sr as f32).sin())
            .collect();
        let (ol, _) = node.process(&sine, &sine);
        let tail_peak = ol[n / 2..].iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        assert!(
            tail_peak < 0.05,
            "expected 1 kHz low-cut to strongly attenuate 50 Hz, got peak={tail_peak}"
        );

        // Disable EQ, enable Bass Mono, send anti-phase 60 Hz (pure Side).
        node.state[ST_EQ_ENABLED] = 0.0;
        node.state[ST_BASS_MONO] = 1.0;
        let pos: Vec<f32> = (0..n)
            .map(|i| (std::f32::consts::TAU * 60.0 * i as f32 / sr as f32).sin())
            .collect();
        let neg: Vec<f32> = pos.iter().map(|&x| -x).collect();
        let (ol, or) = node.process(&pos, &neg);
        let side_peak = ol[n / 2..]
            .iter()
            .zip(or[n / 2..].iter())
            .fold(0.0f32, |m, (&l, &r)| m.max(0.5 * (l - r).abs()));
        assert!(
            side_peak < 0.55,
            "expected Bass Mono to attenuate 60 Hz side energy, got side_peak={side_peak}"
        );
    }

    #[test]
    fn tempo_synced_predelay_delays_wet_onset_by_exact_musical_division() {
        let sr = 48_000;
        let mut node = TestNode::new(901_004, sr);
        let raw = Arc::new(RawIr::from_stereo_unnormalized(vec![1.0], vec![1.0], sr));
        set_raw_ir_sync(node.node_id, raw, "delta", "Delta", "Test", None).unwrap();

        node.state[ST_ROUTING] = ROUTE_CONVO;
        node.state[ST_MIX] = 1.0;
        node.state[ST_PREDELAY_SYNC] = 1.0;
        node.state[ST_PREDELAY_DIV] = 4.0; // 1/16 = 0.25 beat
        node.state[ST_BPM] = 120.0; // 1 beat = 500 ms -> 1/16 = 125 ms = 6000 samples

        // Settle predelay smoother on silence first.
        let silence = vec![0.0f32; 8192];
        let _ = node.process(&silence, &silence);

        let mut impulse = vec![0.0f32; 8192];
        impulse[0] = 1.0;
        let (ol, _) = node.process(&impulse, &impulse);
        let peak_idx = ol
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .map(|(i, _)| i)
            .unwrap();
        assert!(
            (peak_idx as isize - 6000).abs() <= 4,
            "expected synced 1/16 predelay at ~6000 samples, got {peak_idx}"
        );
    }

    #[test]
    fn ir_swaps_while_sleeping_or_in_warp_never_free_in_use_ir() {
        let sr = 48_000;
        let mut node = TestNode::new(901_005, sr);
        node.state[ST_ROUTING] = ROUTE_CONVO;
        node.state[ST_MIX] = 1.0;

        // 1. Put the node to sleep via tail_sleep (many silent blocks).
        let silence = vec![0.0f32; 256];
        for _ in 0..800 {
            let _ = node.process(&silence, &silence);
        }

        // Drop IR #1 while sleeping, run >200 sleeping blocks, drop IR #2.
        let ir1 = Arc::new(RawIr::from_stereo_unnormalized(vec![0.8, 0.2], vec![0.8, 0.2], sr));
        let ir2 = Arc::new(RawIr::from_stereo_unnormalized(vec![0.5, 0.4], vec![0.5, 0.4], sr));
        set_raw_ir_sync(node.node_id, ir1, "ir1", "IR1", "Test", None).unwrap();
        for _ in 0..200 {
            let _ = node.process(&silence, &silence);
        }
        set_raw_ir_sync(node.node_id, ir2, "ir2", "IR2", "Test", None).unwrap();
        for _ in 0..10 {
            let _ = node.process(&silence, &silence);
        }

        // Wake up with audio: must never dereference a freed IR.
        let mut impulse = vec![0.0f32; 512];
        impulse[0] = 1.0;
        let (ol, or) = node.process(&impulse, &impulse);
        assert!(ol.iter().chain(&or).all(|v| v.is_finite()));
        assert!(ol.iter().any(|v| v.abs() > 0.1), "expected audible output after sleep wake");

        // 2. Enable Warp (bypassing Classic DualConvolver), swap two more IRs,
        //    then toggle Warp OFF to crossfade back into Classic DualConvolver.
        node.state[ST_WARP_ENABLED] = 1.0;
        let tone: Vec<f32> = (0..256)
            .map(|i| (std::f32::consts::TAU * 220.0 * i as f32 / sr as f32).sin() * 0.25)
            .collect();
        for _ in 0..50 {
            let _ = node.process(&tone, &tone);
        }
        let ir3 = Arc::new(RawIr::from_stereo_unnormalized(vec![0.7; 128], vec![0.7; 128], sr));
        let ir4 = Arc::new(RawIr::from_stereo_unnormalized(vec![0.6; 128], vec![0.6; 128], sr));
        set_raw_ir_sync(node.node_id, ir3, "ir3", "IR3", "Test", None).unwrap();
        for _ in 0..200 {
            let _ = node.process(&tone, &tone);
        }
        set_raw_ir_sync(node.node_id, ir4, "ir4", "IR4", "Test", None).unwrap();
        for _ in 0..10 {
            let _ = node.process(&tone, &tone);
        }

        node.state[ST_WARP_ENABLED] = 0.0;
        for _ in 0..50 {
            let (l, r) = node.process(&tone, &tone);
            assert!(l.iter().chain(&r).all(|v| v.is_finite()));
        }
    }

    #[test]
    fn warp_mode_reports_exact_pdc_latency_and_aligns_dry_path() {
        let sr = 48_000;
        let mut node = TestNode::new(901_006, sr);
        let desc = crate::effects::EffectDescriptor::builtin_converb();

        // Classic mode defaults to 0 latency.
        assert_eq!(desc.latency_samples(node.node_id), 0);

        // Enabling Warp reports WARP_LATENCY_SAMPLES immediately via control-thread hook.
        on_latency_param_written(node.node_id, CONVERB_PARAM_WARP_ENABLED, 1.0);
        assert_eq!(desc.latency_samples(node.node_id), WARP_LATENCY_SAMPLES);

        // Switching to Algo-only routing drops reported latency back to 0.
        on_latency_param_written(node.node_id, CONVERB_PARAM_ROUTING, ROUTE_ALGO);
        assert_eq!(desc.latency_samples(node.node_id), 0);

        // Back to Convo routing with Warp ON -> WARP_LATENCY_SAMPLES.
        on_latency_param_written(node.node_id, CONVERB_PARAM_ROUTING, ROUTE_CONVO);
        assert_eq!(desc.latency_samples(node.node_id), WARP_LATENCY_SAMPLES);

        // Verify dry signal at mix = 0.0 lands at EXACTLY WARP_LATENCY_SAMPLES (2560).
        node.state[ST_ROUTING] = ROUTE_CONVO;
        node.state[ST_WARP_ENABLED] = 1.0;
        node.state[ST_MIX] = 0.0;
        let settle = vec![0.0f32; 8192];
        let _ = node.process(&settle, &settle);

        let mut impulse = vec![0.0f32; 4096];
        impulse[0] = 1.0;
        let (ol, _) = node.process(&impulse, &impulse);
        let peak_idx = ol
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .map(|(i, _)| i)
            .unwrap();
        assert_eq!(
            peak_idx, WARP_LATENCY_SAMPLES as usize,
            "dry signal in Warp mode must align to WARP_LATENCY_SAMPLES ({WARP_LATENCY_SAMPLES}), got {peak_idx}"
        );
        assert!(
            (ol[peak_idx] - 1.0).abs() < 1e-4,
            "aligned dry impulse should stay at unity gain, got {}",
            ol[peak_idx]
        );

        // Disabling Warp drops latency back to 0 and aligns dry at sample 0.
        node.state[ST_WARP_ENABLED] = 0.0;
        let _ = node.process(&settle, &settle);
        assert_eq!(desc.latency_samples(node.node_id), 0);
        let (ol_classic, _) = node.process(&impulse, &impulse);
        assert!(
            (ol_classic[0] - 1.0).abs() < 1e-4,
            "dry signal in Classic mode must have 0-sample latency, got {}",
            ol_classic[0]
        );
    }
}
