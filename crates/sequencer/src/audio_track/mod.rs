//! Audio-track playback (docs/audio-tracks-spec.md §9.2): the region player
//! graph node and the lock-free seam the control thread publishes regions
//! through.
//!
//! Each audio track owns one region player node feeding its voice sums. The
//! node reads an immutable [`AudioTrackPlayback`] through its
//! [`AudioTrackSlot`]: the control thread builds a new snapshot on every
//! arrangement change and swaps the slot's pointer; the audio thread loads it
//! once per block. Retired snapshots — and the source PCM they hold — are
//! freed on the control thread once the audio thread has finished a block
//! that started after the swap ([`AudioTrackPlayers::reclaim`]), never on the
//! audio thread (eseq-sj01).
//!
//! Playback is arrangement-only: the node maps each rendered sample to a
//! song beat through `SongPositionShared::render_mapping`, so session play
//! and a stopped transport are silence.
//!
//! Region locks (eseq-a921) are applied by the audio CALLBACK, not the node:
//! the param ring has one producer, and nodes run on parallel workers. Once
//! per block [`apply_region_locks`] finds the region each locked track is in
//! and pushes its locked values (the track values when it leaves one).
//!
//! The same node is the track's input monitor (spec §12.5): while the slot
//! names an [`InputRing`], the node follows it a safe margin behind the
//! device and adds the chosen channels to its output, so a monitored input
//! runs through the track's fx chain and mixer like its regions do.
//!
//! And it is the track's session clip player
//! (docs/audio-session-clips-spec.md, [`session`]): a second published
//! pointer carries the track's latest clip launch, which the node arms and
//! fires against the render timeline, ducking the regions while it plays.
//!
//! And its slice player (docs/audio-slice-events-spec.md, [`slices`]): a
//! queue of sequencer-fired slices of the track's clips, each started on
//! its exact frame by a small voice pool that mixes on top of the rest.

use std::cell::UnsafeCell;
use std::ffi::CString;
use std::os::raw::{c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use crate::audio_input::InputRing;
use crate::audiograph::NodeVTable;
use crate::instruments::beats_warp::{
    one_pole_coeff, BeatsBlock, BeatsFrame, BeatsWarp, RATIO_SMOOTH_SECONDS,
};
use crate::instruments::complex_warp::{ComplexBlock, ComplexWarp};
use crate::instruments::warp_map::{fold_past_end, WarpMap, WarpMarker};
use crate::instruments::{sample_core, warp_grid};
use crate::sequencer::{crossfade_gains, fade_shape, ChannelMode, SongPositionShared, SongRenderMapping};

pub mod session;
pub mod combo_lane;
pub mod slices;
pub mod voice_pool;
pub use slices::{
    ActiveSliceHead, SliceHeadsCell, SliceReport, SliceStart, MAX_REPORTED_SLICE_HEADS,
    MAX_SLICE_VOICES,
};
use slices::SliceState;
pub use session::{
    AudioClipBoard, AudioSessionPlayback, BoardStatus, ClipIndexEntry, ClipProgress, ClockReading,
    SessionClock, SessionLaunch, SessionLiveOverlay, SessionSource, SessionStatus, SessionWarp,
};
use session::{SessionComplexEngines, SessionState, SessionStatusCell};

/// Shortest fade at every region edge and on transport start/stop, so no
/// edge ever clicks (about 1.5 ms at 44.1 kHz).
pub const DECLICK_FRAMES: f64 = 64.0;

/// Decoded source audio: interleaved stereo at the file's native rate.
pub struct SourcePcm {
    pub samples: Box<[f32]>,
    pub sample_rate: u32,
}

impl SourcePcm {
    pub fn frames(&self) -> usize {
        self.samples.len() / 2
    }
}

/// Beats-mode warp parameters precomputed on the control thread for one
/// [`PlaybackRegion`]. All positions live in virtual forward coordinates
/// (mirrored when `PlaybackRegion::reversed` is true) so [`BeatsWarp`] runs
/// unmodified for forward, reversed, and looped clips.
#[derive(Clone)]
pub struct BeatsWarpConfig {
    pub sample_bpm: f64,
    pub anchor_frame: f64,
    pub preserve: i32,
    pub fill: i32,
    pub decay: f32,
    /// Voice read speed in source frames per host frame (`playback_ratio * speed`).
    pub voice_step: f32,
    /// Virtual forward position at `start_beat`.
    pub start_pos: f64,
    /// Virtual forward bounds `[start, end)`: loop window when looping, else
    /// `[0, pcm.frames())`.
    pub bounds: (f64, f64),
    /// When `reversed`, real source frame = `mirror_sum - virtual_pos`.
    pub mirror_sum: f64,
    /// Sorted ascending onset frames in virtual forward coordinates.
    pub onsets: Arc<[u32]>,
    /// Structural fingerprint (`source_offset`, `reversed`, `loop_window`,
    /// `pcm` length). Changes here reset the warp voice; live BPM/preserve/fill/
    /// decay edits leave it unchanged so ratio smoothing and `refresh_grid`
    /// transition without clicking.
    pub config_tag: u64,
}

/// Complex-mode warp parameters precomputed on the control thread for one
/// [`PlaybackRegion`]. Coordinates match [`BeatsWarpConfig`] (virtual forward
/// coordinates, mirrored when `PlaybackRegion::reversed` is true).
#[derive(Clone)]
pub struct ComplexWarpConfig {
    pub sample_bpm: f64,
    /// Pitch multiplier (`2^(transpose / 12)`).
    pub pitch_ratio: f32,
    /// Virtual forward position at `start_beat`.
    pub start_pos: f64,
    /// Virtual forward bounds `[start, end)`: loop window when looping, else
    /// `[0, pcm.frames())`.
    pub bounds: (f64, f64),
    /// When `reversed`, real source frame = `mirror_sum - virtual_pos`.
    pub mirror_sum: f64,
    /// Structural fingerprint (`source_offset`, `reversed`, `loop_window`,
    /// `pcm` length, markers). Changes reset the Complex engine.
    pub config_tag: u64,
    /// The Beats bridge's grid while the engine primes (see
    /// [`complex_voice_frame`]): as [`BeatsWarpConfig`]'s, minus onsets.
    pub anchor_frame: f64,
    pub preserve: i32,
    pub fill: i32,
    pub decay: f32,
    pub voice_step: f32,
}

/// Heap-allocated Complex warp engines for one audio track (owned by
/// [`AudioTrackSlot`] on the control thread, touched exclusively by the
/// track's region player audio node with zero RT allocations).
pub(super) struct ComplexTrackEngines {
    pub regions: [ComplexWarp; 2],
    pub session: SessionComplexEngines,
}

impl ComplexTrackEngines {
    pub fn new() -> Self {
        Self {
            regions: [ComplexWarp::new(), ComplexWarp::new()],
            session: SessionComplexEngines::new(),
        }
    }
}

/// A warped region's warp markers as its player maps through them
/// (docs/warp-markers-spec.md §3): beats and frames resolved off the audio
/// thread, so a frame's work is a lookup in [`WarpMap`].
#[derive(Clone)]
pub struct RegionWarpMap {
    /// Two or more, normalized.
    pub markers: Arc<[WarpMarker]>,
    pub source_rate: f64,
    /// The tempo past the end markers (the warp's `sample_bpm`).
    pub sample_bpm: f64,
    /// Map beats per timeline beat: 1 (Beats) or the pitch's speed (Re-Pitch).
    pub rate: f64,
    /// The map beat heard at the region's `start_beat`.
    pub start_beat: f64,
    /// The loop window in map beats.
    pub loop_beats: Option<(f64, f64)>,
}

impl RegionWarpMap {
    pub fn map(&self) -> WarpMap<'_> {
        WarpMap::new(&self.markers, 0.0, self.sample_bpm, self.source_rate)
    }

    /// The map beat `elapsed` timeline beats into the region, folded into
    /// the loop once it reaches the loop's end.
    pub fn beat_after(&self, elapsed: f64) -> f64 {
        fold_past_end(self.start_beat + elapsed * self.rate, self.loop_beats)
    }
}

/// One region as the audio thread plays it, precomputed so the per-frame
/// work is a lookup, two multiplies and an interpolated read.
#[derive(Clone)]
pub struct PlaybackRegion {
    pub id: u64,
    pub start_beat: f64,
    pub end_beat: f64,
    /// Source frame heard at `start_beat`.
    pub source_offset: f64,
    /// Source frames per host frame when unwarped:
    /// `sample_core::playback_ratio` times the region's pitch speed.
    pub step: f64,
    /// When `Some(fpb)` (Warp Re-Pitch mode), source frames traversed per
    /// musical beat (`(60 / sample_bpm) * src_sr * speed`). Tempo-locked
    /// directly to `beat`, even across live BPM changes.
    pub repitch_frames_per_beat: Option<f64>,
    /// When `Some`, plays through [`BeatsWarp`] (pitch-independent beat stretch).
    pub beats_warp: Option<BeatsWarpConfig>,
    /// When `Some`, plays through [`ComplexWarp`] (pitch-independent harmonic phase vocoder).
    pub complex_warp: Option<ComplexWarpConfig>,
    /// Warped (Beats, Complex, or Re-Pitch) with two or more markers, forward: where
    /// it reads comes from the markers instead of `sample_bpm`.
    pub warp_map: Option<RegionWarpMap>,
    /// `[start, end)` source frames the region loops over, if it loops.
    pub loop_window: Option<(f64, f64)>,
    /// True when playback reads backwards from `reverse_anchor`.
    pub reversed: bool,
    /// Source frame heard at `start_beat` when `reversed` is true.
    pub reverse_anchor: f64,
    pub polarity_invert: bool,
    pub channel_mode: ChannelMode,
    pub gain: f32,
    /// Host frames of fade at each edge (0: none); every edge also gets a
    /// [`DECLICK_FRAMES`] ramp.
    pub fade_in: f64,
    pub fade_out: f64,
    /// Fade shapes as ramp exponents (`fade_curve_power`).
    pub fade_in_power: f32,
    pub fade_out_power: f32,
    /// The crossfade with the region before this one (which ends where this
    /// starts): host frames of the window before and after this region's
    /// start, both 0 for none. Over the window the previous region keeps
    /// playing past its end and this one pre-rolls before its start, their
    /// gains following `crossfade_gains`.
    pub xfade_pre: f64,
    pub xfade_post: f64,
    pub pcm: Arc<SourcePcm>,
    /// `(index into AudioTrackPlayback::lock_params, value)` this region
    /// locks.
    pub locks: Vec<(u16, f32)>,
}

/// A parameter some region of the track locks: where it is written and the
/// track's own value it reverts to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LockParam {
    pub logical_id: u64,
    pub idx: u64,
    pub base: f32,
}

/// Everything one region player plays: its track's regions, sorted and
/// non-overlapping (the arrangement's lane invariant).
#[derive(Clone, Default)]
pub struct AudioTrackPlayback {
    pub regions: Vec<PlaybackRegion>,
    /// Every parameter a region locks, plus any a previous snapshot locked
    /// (so a removed lock still reverts).
    pub lock_params: Vec<LockParam>,
    /// Set by [`AudioTrackPlayers::publish`], never reused: how the lock pass
    /// tells snapshots apart (a freed snapshot's address can come back).
    pub generation: u64,
}

impl AudioTrackPlayback {
    /// The region sounding at `beat`, checking `hint` (the last region
    /// played) before searching.
    fn region_at(&self, beat: f64, hint: usize) -> Option<usize> {
        let contains = |index: usize| {
            self.regions
                .get(index)
                .is_some_and(|region| beat >= region.start_beat && beat < region.end_beat)
        };
        if contains(hint) {
            return Some(hint);
        }
        if contains(hint + 1) {
            return Some(hint + 1);
        }
        let index = self.regions.partition_point(|region| region.end_beat <= beat);
        contains(index).then_some(index)
    }

    /// The stereo frame heard at `beat`. `beats_per_sample` converts song
    /// time to host frames.
    #[allow(clippy::too_many_arguments)]
    fn frame_at(
        &self,
        beat: f64,
        beats_per_sample: f64,
        host_rate: f32,
        hint: &mut usize,
        voices: &mut [BeatsVoiceSlot; 2],
        complex_meta: &mut [ComplexVoiceMeta; 2],
        complex_engines: &mut [ComplexWarp; 2],
    ) -> (f32, f32) {
        let Some(index) = self.region_at(beat, *hint) else {
            return (0.0, 0.0);
        };
        *hint = index;
        let region = &self.regions[index];
        let since_start = (beat - region.start_beat) / beats_per_sample;
        let until_end = (region.end_beat - beat) / beats_per_sample;
        let (mut left, mut right) = (0.0, 0.0);
        let mut envelope = 1.0f32;
        let mut partner_id: Option<u64> = None;
        // The head: a crossfade with the region before, else the fade-in.
        let crossfade_in = region.crossfade_frames() > 0.0 && index > 0;
        if crossfade_in && since_start < region.xfade_post {
            let (outgoing, incoming) =
                crossfade_gains((since_start + region.xfade_pre) / region.crossfade_frames());
            envelope *= incoming;
            let prev = &self.regions[index - 1];
            partner_id = Some(prev.id);
            let (l, r) = prev.voice_at(
                beat,
                beats_per_sample,
                host_rate,
                voices,
                complex_meta,
                complex_engines,
                Some(region.id),
            );
            left += l * outgoing;
            right += r * outgoing;
        } else if !crossfade_in {
            envelope *= edge_gain(since_start, region.fade_in, region.fade_in_power);
        }
        // The tail: a crossfade into the region after, else the fade-out.
        match self.regions.get(index + 1).filter(|next| next.crossfade_frames() > 0.0) {
            Some(next) => {
                if until_end < next.xfade_pre {
                    let (outgoing, incoming) =
                        crossfade_gains((next.xfade_pre - until_end) / next.crossfade_frames());
                    envelope *= outgoing;
                    partner_id = Some(next.id);
                    let (l, r) = next.voice_at(
                        beat,
                        beats_per_sample,
                        host_rate,
                        voices,
                        complex_meta,
                        complex_engines,
                        Some(region.id),
                    );
                    left += l * incoming;
                    right += r * incoming;
                }
            }
            None => envelope *= edge_gain(until_end, region.fade_out, region.fade_out_power),
        }
        let (l, r) = region.voice_at(
            beat,
            beats_per_sample,
            host_rate,
            voices,
            complex_meta,
            complex_engines,
            partner_id,
        );
        (left + l * envelope, right + r * envelope)
    }
    /// Render `[start_beat, end_beat)` offline at `bpm` and `host_rate` through
    /// the exact production [`render_block`] path (fades, crossfades, clip gain,
    /// pitch, polarity, channel mode, reverse, warp, and silent gaps).
    /// Returns interleaved stereo f32 PCM at `host_rate`.
    pub fn render_offline(
        &self,
        start_beat: f64,
        end_beat: f64,
        bpm: f64,
        host_rate: u32,
    ) -> Vec<f32> {
        let rate = host_rate.max(1) as f64;
        let bpm = bpm.clamp(1.0, 999.0);
        if !start_beat.is_finite() || !end_beat.is_finite() || !(end_beat > start_beat) {
            return Vec::new();
        }
        let beats_per_sample = bpm / (60.0 * rate);
        let total_frames = ((end_beat - start_beat) / beats_per_sample).round().max(1.0) as usize;
        let block_cap = crate::audio::engine::ENGINE_BLOCK_FRAMES.max(64);
        let mut left = vec![0.0_f32; block_cap];
        let mut right = vec![0.0_f32; block_cap];
        let mut out = Vec::with_capacity(total_frames * 2);
        let mut complex_engines = ComplexTrackEngines::new();
        let mut player = RegionPlayerState {
            slot: std::ptr::null(),
            host_rate: rate as f32,
            ramp: 1.0,
            last_beat: start_beat - beats_per_sample,
            last_beats_per_sample: beats_per_sample,
            region_hint: 0,
            monitor_seen: std::ptr::null(),
            monitor_cursor: 0,
            monitor_ramp: 0.0,
            beats_voices: [BeatsVoiceSlot::default(); 2],
            complex_voices: [ComplexVoiceMeta::default(); 2],
            session: SessionState::new(),
            slices: SliceState::new(),
        };
        let mut rendered = 0usize;
        while rendered < total_frames {
            let chunk = (total_frames - rendered).min(block_cap);
            let block_beat = start_beat + rendered as f64 * beats_per_sample;
            let mapping = SongRenderMapping {
                beat: block_beat,
                beats_per_sample,
                pass_start_sample: 0,
                end_beat,
                anchor_beat: start_beat,
                anchor_wrapped: false,
                loop_window: None,
                open_ended: true,
            };
            render_block(
                &mut player,
                &mut complex_engines.regions,
                Some(self),
                Some(mapping),
                rendered as u64,
                &mut left[..chunk],
                &mut right[..chunk],
            );
            for i in 0..chunk {
                out.push(left[i]);
                out.push(right[i]);
            }
            rendered += chunk;
        }
        out
    }
}

/// One inline stateful [`BeatsWarp`] slot in [`RegionPlayerState`]. Two slots
/// cover the active region and its crossfade partner with zero RT allocations.
#[repr(C)]
#[derive(Clone, Copy)]
struct BeatsVoiceSlot {
    active: bool,
    region_id: u64,
    config_tag: u64,
    last_beat: f64,
    warp: BeatsWarp,
}

impl Default for BeatsVoiceSlot {
    fn default() -> Self {
        Self {
            active: false,
            region_id: 0,
            config_tag: 0,
            last_beat: 0.0,
            warp: BeatsWarp::default(),
        }
    }
}

fn acquire_beats_voice<'a>(
    voices: &'a mut [BeatsVoiceSlot; 2],
    region_id: u64,
    avoid_id: Option<u64>,
) -> &'a mut BeatsVoiceSlot {
    if voices[0].active && voices[0].region_id == region_id {
        return &mut voices[0];
    }
    if voices[1].active && voices[1].region_id == region_id {
        return &mut voices[1];
    }
    if !voices[0].active || (avoid_id.is_some_and(|id| voices[1].active && voices[1].region_id == id)) {
        return &mut voices[0];
    }
    if !voices[1].active || (avoid_id.is_some_and(|id| voices[0].active && voices[0].region_id == id)) {
        return &mut voices[1];
    }
    &mut voices[0]
}

/// Copy-able metadata for one [`ComplexWarp`] engine slot (whose heavy FFT
/// buffers live on [`ComplexTrackEngines`]).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct ComplexVoiceMeta {
    pub active: bool,
    pub region_id: u64,
    pub config_tag: u64,
    pub last_beat: f64,
    pub start: ComplexStart,
    /// Frames until the next prime slice.
    pub prime_countdown: u32,
    /// What sounds while the engine primes.
    pub bridge: BeatsWarp,
}

/// Host frames a Complex voice that starts cold plays through a Beats
/// bridge while its engine primes in slices (~85 ms at 48 kHz). A
/// synchronous prime is ~15 blocks of FFT work; every Complex track starting
/// on the same Play paid it in one callback and dropped out (eseq-my0n0).
const COMPLEX_BRIDGE_FRAMES: f64 = 4096.0;
/// Host frames between two prime slices of one analysis frame each: 64
/// slices across the bridge, more than the deepest prime needs (~36).
pub(super) const COMPLEX_PRIME_STRIDE: u32 = 64;
/// Host frames of the equal-power handoff from the bridge to the engine.
const COMPLEX_HANDOFF_FRAMES: f32 = 512.0;

/// How a Complex voice is starting.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum ComplexStart {
    /// The engine plays (once primed).
    #[default]
    Engine,
    /// The bridge plays while the engine primes for its sample 0 to land on
    /// `target_beat`.
    Priming { target_beat: f64 },
    /// Equal-power handoff from the bridge into the engine, `t` 0..1.
    Handoff { t: f32 },
}

/// One frame of a Complex voice at `beat`, where the source reads
/// `position`. `restart` (a new voice, a jump, a config change) or an
/// unprimed engine starts it again: the bridge sounds (`bridge(warp, reset)`
/// renders one Beats frame, reset first when asked) while the engine primes a
/// slice every [`COMPLEX_PRIME_STRIDE`] frames for sample 0 at a beat
/// [`COMPLEX_BRIDGE_FRAMES`] ahead, then hands over. `source_at(b, d)` is the
/// source frame `d` host frames from beat `b`. A voice whose engine was
/// primed ahead (`ComplexStart::Engine`, primed, no restart) plays at once.
#[allow(clippy::too_many_arguments)]
pub(super) fn complex_voice_frame(
    meta: &mut ComplexVoiceMeta,
    engine: &mut ComplexWarp,
    restart: bool,
    beat: f64,
    beats_per_frame: f64,
    position: f64,
    block: &ComplexBlock,
    source_at: &impl Fn(f64, f64) -> f64,
    read: &impl Fn(f64) -> (f32, f32),
    mut bridge: impl FnMut(&mut BeatsWarp, bool) -> (f32, f32),
) -> (f32, f32) {
    let unprimed = !matches!(meta.start, ComplexStart::Priming { .. }) && !engine.is_primed();
    let mut bridge_reset = false;
    if restart || unprimed {
        let target_beat = beat + COMPLEX_BRIDGE_FRAMES * beats_per_frame;
        engine.begin_prime(source_at(target_beat, 0.0), block);
        meta.start = ComplexStart::Priming { target_beat };
        meta.prime_countdown = 0;
        bridge_reset = true;
    }
    if let ComplexStart::Priming { target_beat } = meta.start {
        let from_target = |delta_host: f64| source_at(target_beat, delta_host);
        if beat + 0.5 * beats_per_frame < target_beat {
            if meta.prime_countdown == 0 {
                engine.prime_step(1, block, &from_target, read);
                meta.prime_countdown = COMPLEX_PRIME_STRIDE;
            }
            meta.prime_countdown -= 1;
            return bridge(&mut meta.bridge, bridge_reset);
        }
        // Any slices still owed (a tempo change mid-bridge) finish now.
        engine.prime_step(usize::MAX, block, &from_target, read);
        meta.start = ComplexStart::Handoff { t: 0.0 };
    }
    let out = engine.tick_mapped(block, position, &|delta_host| source_at(beat, delta_host), read);
    if let ComplexStart::Handoff { t } = meta.start {
        let (bridge_l, bridge_r) = bridge(&mut meta.bridge, false);
        let angle = t * std::f32::consts::FRAC_PI_2;
        let (gain_in, gain_out) = (angle.sin(), angle.cos());
        let next = t + 1.0 / COMPLEX_HANDOFF_FRAMES;
        meta.start = if next >= 1.0 { ComplexStart::Engine } else { ComplexStart::Handoff { t: next } };
        return (out.left * gain_in + bridge_l * gain_out, out.right * gain_in + bridge_r * gain_out);
    }
    (out.left, out.right)
}

fn acquire_complex_voice(
    voices: &[ComplexVoiceMeta; 2],
    region_id: u64,
    avoid_id: Option<u64>,
) -> usize {
    if voices[0].active && voices[0].region_id == region_id {
        return 0;
    }
    if voices[1].active && voices[1].region_id == region_id {
        return 1;
    }
    if !voices[0].active || (avoid_id.is_some_and(|id| voices[1].active && voices[1].region_id == id)) {
        return 0;
    }
    if !voices[1].active || (avoid_id.is_some_and(|id| voices[0].active && voices[0].region_id == id)) {
        return 1;
    }
    0
}

/// The level `distance` host frames into an edge fade of `length` frames
/// shaped by `power`, always under a [`DECLICK_FRAMES`] ramp.
fn edge_gain(distance: f64, length: f64, power: f32) -> f32 {
    let declick = (distance / DECLICK_FRAMES).clamp(0.0, 1.0) as f32;
    // Past the fade (most frames) the shape is 1: no `powf` per sample.
    if length > distance {
        declick * fade_shape(distance / length, power)
    } else {
        declick
    }
}

impl PlaybackRegion {
    /// Host frames of its crossfade with the region before (0: none).
    fn crossfade_frames(&self) -> f64 {
        self.xfade_pre + self.xfade_post
    }

    /// What the region's source plays at `beat` at its clip gain, before
    /// any envelope. A crossfade reads it past either edge; there is
    /// silence where the source has no audio.
    #[allow(clippy::too_many_arguments)]
    fn voice_at(
        &self,
        beat: f64,
        beats_per_sample: f64,
        host_rate: f32,
        voices: &mut [BeatsVoiceSlot; 2],
        complex_meta: &mut [ComplexVoiceMeta; 2],
        complex_engines: &mut [ComplexWarp; 2],
        avoid_partner: Option<u64>,
    ) -> (f32, f32) {
        if let Some(cfg) = self.beats_warp.as_ref() {
            let slot = acquire_beats_voice(voices, self.id, avoid_partner);
            return self.voice_at_beats(cfg, beat, beats_per_sample, host_rate, slot);
        }
        if let Some(cfg) = self.complex_warp.as_ref() {
            let idx = acquire_complex_voice(complex_meta, self.id, avoid_partner);
            return self.voice_at_complex(
                cfg,
                beat,
                beats_per_sample,
                host_rate,
                &mut complex_meta[idx],
                &mut complex_engines[idx],
            );
        }
        let elapsed = || match self.repitch_frames_per_beat {
            Some(fpb) => (beat - self.start_beat) * fpb,
            None => ((beat - self.start_beat) / beats_per_sample) * self.step,
        };
        let position = if let Some(warp) = self.warp_map.as_ref() {
            warp.map().frame_at(warp.beat_after(beat - self.start_beat))
        } else if self.reversed {
            self.reverse_anchor - elapsed()
        } else {
            self.source_offset + elapsed()
        };
        let (left, right) = match self.loop_window {
            Some((start, end)) => read_looped_stereo_at(&self.pcm.samples, position, start, end, self.reversed),
            None => sample_core::read_stereo_at(&self.pcm.samples, position),
        };
        let (left, right) = self.channel_mode.apply(left, right);
        let gain = if self.polarity_invert { -self.gain } else { self.gain };
        (left * gain, right * gain)
    }

    fn voice_at_beats(
        &self,
        cfg: &BeatsWarpConfig,
        beat: f64,
        beats_per_sample: f64,
        host_rate: f32,
        slot: &mut BeatsVoiceSlot,
    ) -> (f32, f32) {
        let total_frames = self.pcm.frames();
        if total_frames == 0 {
            return (0.0, 0.0);
        }
        let (b_start, b_end) = cfg.bounds;
        let b_len = b_end - b_start;
        if !(b_len > 0.0) {
            return (0.0, 0.0);
        }
        let src_rate = self.pcm.sample_rate.max(1) as f64;
        let map = self.warp_map.as_ref().map(|warp| (warp.map(), warp.beat_after(beat - self.start_beat)));
        // With markers the tempo is the segment's the voice is in.
        let sample_bpm = match &map {
            Some((map, map_beat)) => map.bpm_at(*map_beat, src_rate),
            None => cfg.sample_bpm.clamp(20.0, 400.0),
        };
        let raw_tl = match &map {
            Some((map, map_beat)) => map.frame_at(*map_beat),
            None => cfg.start_pos + (beat - self.start_beat) * (60.0 / sample_bpm) * src_rate,
        };
        let expected_tl = if self.loop_window.is_some() {
            b_start + (raw_tl - b_start).rem_euclid(b_len)
        } else {
            if raw_tl < b_start || raw_tl >= b_end {
                return (0.0, 0.0);
            }
            raw_tl
        };

        let safe_host_rate = host_rate.max(1.0);
        let live_project_bpm = (beats_per_sample * safe_host_rate as f64 * 60.0).clamp(1.0, 999.0);
        let target_ratio = (live_project_bpm / sample_bpm).clamp(0.05, 16.0) as f32;
        let src_per_host = (src_rate / safe_host_rate as f64) as f32;
        let block = BeatsBlock {
            start: b_start,
            end: b_end,
            host_sample_rate: safe_host_rate,
            src_per_host,
            target_ratio,
            ratio_coeff: one_pole_coeff(safe_host_rate, RATIO_SMOOTH_SECONDS),
            fill: cfg.fill,
            decay: cfg.decay,
            region_loop: self.loop_window.is_some(),
        };
        let next_boundary = |after: f64| match &map {
            Some((map, _)) => map.next_segment_boundary(after, src_rate, cfg.preserve, &cfg.onsets),
            None => warp_grid::next_segment_boundary(
                after,
                cfg.anchor_frame,
                sample_bpm,
                src_rate,
                cfg.preserve,
                &cfg.onsets,
            ),
        };
        let jumped = (beat - slot.last_beat).abs() > 2.5 * beats_per_sample.max(1e-9);
        let needs_reset = !slot.active
            || slot.region_id != self.id
            || slot.config_tag != cfg.config_tag
            || jumped
            || slot.warp.is_stale(&block);
        if needs_reset {
            slot.warp.reset(expected_tl, target_ratio, &next_boundary);
            slot.active = true;
            slot.region_id = self.id;
            slot.config_tag = cfg.config_tag;
        } else {
            slot.warp.refresh_grid(&next_boundary);
            // Markers change the ratio at every segment, and its smoothing
            // would drift the timeline off them: lock it to the beat (as the
            // session player does); near a loop wrap the warp wraps itself.
            if map.is_some() && (expected_tl - slot.warp.timeline).abs() < 0.25 * b_len {
                slot.warp.timeline = expected_tl;
            }
        }
        slot.last_beat = beat;

        let frame = BeatsFrame {
            read_step: cfg.voice_step,
            timeline_mul: 1.0,
            scrub_frames: 0.0,
        };
        let read = |pos: f64| -> (f32, f32) {
            let src_pos = if self.reversed {
                cfg.mirror_sum - pos
            } else {
                pos
            };
            match self.loop_window {
                Some((ls, le)) => read_looped_stereo_at(&self.pcm.samples, src_pos, ls, le, self.reversed),
                None => sample_core::read_stereo_at(&self.pcm.samples, src_pos),
            }
        };
        let out = slot.warp.tick(&block, &frame, &next_boundary, &read);
        let (left, right) = self.channel_mode.apply(out.left, out.right);
        let gain = if self.polarity_invert { -self.gain } else { self.gain };
        (left * gain, right * gain)
    }

    fn voice_at_complex(
        &self,
        cfg: &ComplexWarpConfig,
        beat: f64,
        beats_per_sample: f64,
        host_rate: f32,
        meta: &mut ComplexVoiceMeta,
        engine: &mut ComplexWarp,
    ) -> (f32, f32) {
        let total_frames = self.pcm.frames();
        if total_frames == 0 {
            return (0.0, 0.0);
        }
        let (b_start, b_end) = cfg.bounds;
        let b_len = b_end - b_start;
        if !(b_len > 0.0) {
            return (0.0, 0.0);
        }
        let src_rate = self.pcm.sample_rate.max(1) as f64;
        let map = self.warp_map.as_ref().map(|warp| (warp.map(), warp.beat_after(beat - self.start_beat)));
        let sample_bpm = match &map {
            Some((map, map_beat)) => map.bpm_at(*map_beat, src_rate),
            None => cfg.sample_bpm.clamp(20.0, 400.0),
        };
        let raw_tl = match &map {
            Some((map, map_beat)) => map.frame_at(*map_beat),
            None => cfg.start_pos + (beat - self.start_beat) * (60.0 / sample_bpm) * src_rate,
        };
        let expected_tl = if self.loop_window.is_some() {
            b_start + (raw_tl - b_start).rem_euclid(b_len)
        } else {
            if raw_tl < b_start || raw_tl >= b_end {
                return (0.0, 0.0);
            }
            raw_tl
        };

        let safe_host_rate = host_rate.max(1.0);
        let live_project_bpm = (beats_per_sample * safe_host_rate as f64 * 60.0).clamp(1.0, 999.0);
        let target_ratio = (live_project_bpm / sample_bpm).clamp(0.05, 16.0) as f32;
        let src_per_host = (src_rate / safe_host_rate as f64) as f32;
        let block = ComplexBlock {
            start: b_start,
            end: b_end,
            src_sample_rate: src_rate as f32,
            host_sample_rate: safe_host_rate,
            src_per_host,
            target_ratio,
            ratio_coeff: one_pole_coeff(safe_host_rate, RATIO_SMOOTH_SECONDS),
            pitch_ratio: cfg.pitch_ratio,
            region_loop: self.loop_window.is_some(),
        };

        let source_at = |from_beat: f64, delta_host: f64| -> f64 {
            let b = from_beat + delta_host * beats_per_sample;
            let raw = match self.warp_map.as_ref() {
                Some(warp) => warp.map().frame_at(warp.beat_after(b - self.start_beat)),
                None => cfg.start_pos + (b - self.start_beat) * (60.0 / cfg.sample_bpm.clamp(20.0, 400.0)) * src_rate,
            };
            if self.loop_window.is_some() {
                b_start + (raw - b_start).rem_euclid(b_len)
            } else {
                raw
            }
        };
        let read = |pos: f64| -> (f32, f32) {
            if self.loop_window.is_none() && (pos < b_start || pos >= b_end) {
                return (0.0, 0.0);
            }
            let src_pos = if self.reversed {
                cfg.mirror_sum - pos
            } else {
                pos
            };
            match self.loop_window {
                Some((ls, le)) => read_looped_stereo_at(&self.pcm.samples, src_pos, ls, le, self.reversed),
                None => sample_core::read_stereo_at(&self.pcm.samples, src_pos),
            }
        };

        let jumped = (beat - meta.last_beat).abs() > 2.5 * beats_per_sample.max(1e-9);
        let restart = !meta.active || meta.region_id != self.id || meta.config_tag != cfg.config_tag || jumped;
        meta.active = true;
        meta.region_id = self.id;
        meta.config_tag = cfg.config_tag;
        meta.last_beat = beat;

        let beats_block = BeatsBlock {
            start: b_start,
            end: b_end,
            host_sample_rate: safe_host_rate,
            src_per_host,
            target_ratio,
            ratio_coeff: block.ratio_coeff,
            fill: cfg.fill,
            decay: cfg.decay,
            region_loop: self.loop_window.is_some(),
        };
        let next_boundary = |after: f64| match &map {
            Some((map, _)) => map.next_segment_boundary(after, src_rate, cfg.preserve, &[]),
            None => warp_grid::next_segment_boundary(after, cfg.anchor_frame, sample_bpm, src_rate, cfg.preserve, &[]),
        };
        let bridge = |warp: &mut BeatsWarp, reset: bool| {
            if reset {
                warp.reset(expected_tl, target_ratio, next_boundary);
            } else {
                warp.refresh_grid(next_boundary);
            }
            let frame = BeatsFrame { read_step: cfg.voice_step, timeline_mul: 1.0, scrub_frames: 0.0 };
            let out = warp.tick(&beats_block, &frame, &next_boundary, &read);
            (out.left, out.right)
        };
        let (left, right) = complex_voice_frame(
            meta,
            engine,
            restart,
            beat,
            beats_per_sample,
            expected_tl,
            &block,
            &source_at,
            &read,
            bridge,
        );
        let (left, right) = self.channel_mode.apply(left, right);
        let gain = if self.polarity_invert { -self.gain } else { self.gain };
        (left * gain, right * gain)
    }
}

/// Linear-interpolated stereo read inside a loop window `[start, end)`.
/// Folding both the position and the upper interpolation neighbor inside
/// `[start, end)` prevents out-of-loop sample leakage and floating-point
/// boundary glitches at the wrap seam in both forward and reversed playback.
fn read_looped_stereo_at(
    samples: &[f32],
    position: f64,
    start: f64,
    end: f64,
    reversed: bool,
) -> (f32, f32) {
    let total_frames = samples.len() / 2;
    let len = end - start;
    if total_frames == 0 || !(len > 0.0) {
        return (0.0, 0.0);
    }
    let pos = if reversed {
        if position < start || position >= end {
            start + (position - start).rem_euclid(len)
        } else {
            position
        }
    } else if position >= end {
        start + (position - end).rem_euclid(len)
    } else {
        position
    };
    if pos < 0.0 {
        return (0.0, 0.0);
    }
    let start_idx = (start.max(0.0) as usize).min(total_frames - 1);
    let end_idx = (end.max(0.0) as usize).min(total_frames);
    if end_idx <= start_idx {
        return (0.0, 0.0);
    }
    let idx0 = pos.floor() as usize;
    if idx0 >= total_frames {
        return (0.0, 0.0);
    }
    let frac = (pos - idx0 as f64) as f32;
    let idx1 = if idx0 + 1 >= end_idx {
        start_idx
    } else {
        idx0 + 1
    };
    let l0 = samples[idx0 * 2];
    let r0 = samples[idx0 * 2 + 1];
    let l1 = samples[idx1 * 2];
    let r1 = samples[idx1 * 2 + 1];
    (l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac)
}

/// The per-track seam between the control thread and a region player node.
/// Slots are owned by [`AudioTrackPlayers`] and outlive every node that
/// points at them.
pub struct AudioTrackSlot {
    playback: AtomicPtr<AudioTrackPlayback>,
    /// What [`apply_region_locks`] last applied (callback thread only): the
    /// snapshot's generation and the region index in it, `-1` for none.
    applied_playback: AtomicU64,
    applied_region: AtomicI64,
    /// The input the track monitors, null for none. Rings are kept alive by
    /// [`AudioTrackPlayers`] for as long as the graph can run.
    monitor_ring: AtomicPtr<InputRing>,
    /// The monitored channels: left in the low 16 bits, right above.
    monitor_channels: AtomicU32,
    /// The track's session clips: its latest launch and their sources.
    session: AtomicPtr<AudioSessionPlayback>,
    /// The track's live pitch offset in semitones (f32 bits), added to a
    /// clip's transpose.
    session_pitch: AtomicU32,
    /// What the session voice reports.
    session_status: SessionStatusCell,
    /// Slices the audio callback hands over for the block it is about to
    /// render (callback pushes, the node pops).
    slices: crossbeam_queue::ArrayQueue<SliceStart>,
    /// What the slice voices report.
    slice_report: SliceReport,
    /// `AudioSlotRegistry::slices_playing`.
    slices_playing: *const AtomicBool,
    /// The registry itself: a pool voice reads the session clips of the
    /// slot that owns the clip it plays (`SliceStart::source_slot`).
    registry: *const AudioSlotRegistry,
    /// The render timeline (`AudioSlotRegistry::clock`).
    clock: *const SessionClock,
    song: *const SongPositionShared,
    /// `SequencerState::audio_rendered_sample`: while the graph renders a
    /// block it still holds that block's first sample.
    rendered: *const AtomicU64,
    /// Pre-allocated Complex warp engines for this track's region player node
    /// (audio-thread exclusive during `region_player_process`; owned & dropped
    /// on the control thread with `AudioTrackSlot`).
    complex_engines: UnsafeCell<Box<ComplexTrackEngines>>,
}

// SAFETY: the raw pointers address `SequencerState` fields behind the App's
// `Arc`, which outlives the graph; the playback pointer is atomic.
unsafe impl Send for AudioTrackSlot {}
unsafe impl Sync for AudioTrackSlot {}

/// Node state: the slot plus the transport ramp that keeps start, stop and
/// seeks click-free.
#[repr(C)]
#[derive(Clone, Copy)]
struct RegionPlayerState {
    slot: *const AudioTrackSlot,
    host_rate: f32,
    /// 0..1 output ramp; rises while the song plays, falls after it stops.
    ramp: f32,
    /// The last song beat played, extrapolated while ramping out.
    last_beat: f64,
    last_beats_per_sample: f64,
    region_hint: u64,
    /// The ring the monitor cursor belongs to (a change resyncs it).
    monitor_seen: *const InputRing,
    /// The next ring frame the monitor plays.
    monitor_cursor: u64,
    /// 0..1 ramp in after a resync, so joining the input never clicks;
    /// negative after a block the ring could not cover.
    monitor_ramp: f32,
    /// Two inline Beats-mode warp voices (active region + crossfade partner).
    beats_voices: [BeatsVoiceSlot; 2],
    /// Metadata for two Complex-mode warp voices (engines live on `AudioTrackSlot`).
    complex_voices: [ComplexVoiceMeta; 2],
    /// The session clip voice.
    session: SessionState,
    /// The slice voices.
    slices: SliceState,
}

const STATE_SIZE: usize = std::mem::size_of::<RegionPlayerState>();

unsafe extern "C" fn region_player_init(
    state: *mut c_void,
    sample_rate: c_int,
    _max_block: c_int,
    initial: *const c_void,
) {
    if state.is_null() || initial.is_null() {
        return;
    }
    let slot = std::ptr::read_unaligned(initial as *const *const AudioTrackSlot);
    std::ptr::write_unaligned(
        state as *mut RegionPlayerState,
        RegionPlayerState {
            slot,
            host_rate: sample_rate.max(1) as f32,
            ramp: 0.0,
            last_beat: 0.0,
            last_beats_per_sample: 0.0,
            region_hint: 0,
            monitor_seen: std::ptr::null(),
            monitor_cursor: 0,
            monitor_ramp: 0.0,
            beats_voices: [BeatsVoiceSlot::default(); 2],
            complex_voices: [ComplexVoiceMeta::default(); 2],
            session: SessionState::new(),
            slices: SliceState::new(),
        },
    );
}

unsafe extern "C" fn region_player_process(
    _inp: *const *mut f32,
    out: *const *mut f32,
    nframes: c_int,
    state: *mut c_void,
    _buffers: *mut c_void,
) {
    if nframes <= 0 || state.is_null() {
        return;
    }
    let frames = nframes as usize;
    let left = std::slice::from_raw_parts_mut(*out.add(0), frames);
    let right = std::slice::from_raw_parts_mut(*out.add(1), frames);
    let mut player = std::ptr::read_unaligned(state as *const RegionPlayerState);
    let Some(slot) = player.slot.as_ref() else {
        left.fill(0.0);
        right.fill(0.0);
        return;
    };
    let playback = slot.playback.load(Ordering::Acquire).as_ref();
    let block_start = (*slot.rendered).load(Ordering::Acquire);
    let mapping = (*slot.song).render_mapping(block_start);
    // SAFETY: Each AudioTrackSlot belongs to exactly one region player node,
    // and audiograph executes a node on at most one worker thread per block.
    let engines = &mut **slot.complex_engines.get();
    render_block(&mut player, &mut engines.regions, playback, mapping, block_start, left, right);
    let session = slot.session.load(Ordering::Acquire).as_ref();
    let clock = slot.clock.as_ref().map(SessionClock::read).unwrap_or_default();
    let pitch = f32::from_bits(slot.session_pitch.load(Ordering::Relaxed));
    let host_rate = player.host_rate;
    session::render_session(
        &mut player.session,
        &mut engines.session,
        session,
        clock,
        mapping,
        block_start,
        host_rate,
        pitch,
        Some(&slot.session_status),
        left,
        right,
    );
    slices::render_slices(
        &mut player.slices,
        &slot.slices,
        &slot.slice_report,
        // SAFETY: sessions are retired on one list and freed only once the
        // rendered counter passes the swap, so another slot's snapshot
        // lives through this block exactly as this slot's does.
        |source_slot| match source_slot {
            0 => session,
            other => slot.registry.as_ref().and_then(|registry| registry.session_of_slot(other as usize - 1)),
        },
        slot.slices_playing.as_ref().is_some_and(|playing| playing.load(Ordering::Relaxed)),
        block_start,
        host_rate,
        left,
        right,
    );
    let ring = slot.monitor_ring.load(Ordering::Acquire) as *const InputRing;
    let channels = slot.monitor_channels.load(Ordering::Relaxed);
    mix_monitor(&mut player, ring, channels, left, right);
    std::ptr::write_unaligned(state as *mut RegionPlayerState, player);
}

/// Add the monitored input to the block. The cursor trails the device by
/// the ring's margin. When the ring cannot cover the block (the input
/// stalled) the block is left as it is and the next one rejoins the device,
/// ramping in; a cursor that has fallen far behind (the two callbacks
/// drifted apart) rejoins at once.
fn mix_monitor(
    player: &mut RegionPlayerState,
    ring: *const InputRing,
    channels: u32,
    left: &mut [f32],
    right: &mut [f32],
) {
    let Some(input) = (unsafe { ring.as_ref() }) else {
        player.monitor_seen = std::ptr::null();
        return;
    };
    let frames = left.len() as u64;
    let written = input.written();
    let margin = input.monitor_margin();
    let rejoin = written.saturating_sub(margin + frames);
    if player.monitor_seen != ring {
        player.monitor_seen = ring;
        player.monitor_cursor = rejoin;
        player.monitor_ramp = 0.0;
    } else if player.monitor_ramp < 0.0 {
        // After a short block: rejoin the device, never replaying audio
        // the cursor already passed.
        player.monitor_cursor = player.monitor_cursor.max(rejoin);
        player.monitor_ramp = 0.0;
    }
    if player.monitor_cursor + frames > written {
        // Nothing has arrived yet on a ring that only just opened.
        if written >= margin + frames {
            input.count_underrun();
        }
        player.monitor_ramp = -1.0;
        return;
    }
    if written - player.monitor_cursor > 4 * (margin + frames) {
        // The callbacks drifted apart: the monitor is late, not short.
        input.count_underrun();
        player.monitor_cursor = rejoin;
        player.monitor_ramp = 0.0;
    }
    let (left_channel, right_channel) = ((channels & 0xffff) as usize, (channels >> 16) as usize);
    let ramp_step = (1.0 / DECLICK_FRAMES) as f32;
    for (offset, (left, right)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
        let frame = player.monitor_cursor + offset as u64;
        player.monitor_ramp = (player.monitor_ramp + ramp_step).min(1.0);
        *left += input.sample(frame, left_channel) * player.monitor_ramp;
        *right += input.sample(frame, right_channel) * player.monitor_ramp;
    }
    player.monitor_cursor += frames;
}

/// The node's block body, separate from the FFI shell so tests drive it.
fn render_block(
    player: &mut RegionPlayerState,
    complex_engines: &mut [ComplexWarp; 2],
    playback: Option<&AudioTrackPlayback>,
    mapping: Option<SongRenderMapping>,
    block_start: u64,
    left: &mut [f32],
    right: &mut [f32],
) {
    let ramp_step = (1.0 / DECLICK_FRAMES) as f32;
    let Some(playback) = playback.filter(|playback| !playback.regions.is_empty()) else {
        player.ramp = 0.0;
        left.fill(0.0);
        right.fill(0.0);
        return;
    };
    let mut hint = player.region_hint as usize;
    for (offset, (left, right)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
        let beat = mapping.and_then(|mapping| {
            let beat = mapping.song_beat(block_start + offset as u64, offset)?;
            Some((beat, mapping.beats_per_sample))
        });
        let (beat, beats_per_sample) = match beat {
            Some((beat, beats_per_sample)) => {
                // A seek or loop wrap jumps the song position: ramp from
                // silence instead of splicing two unrelated waveforms.
                let expected = player.last_beat + player.last_beats_per_sample;
                if player.ramp > 0.0
                    && player.last_beats_per_sample > 0.0
                    && (beat - expected).abs() > 2.0 * beats_per_sample
                {
                    player.ramp = 0.0;
                    player.beats_voices = [BeatsVoiceSlot::default(); 2];
                    player.complex_voices = [ComplexVoiceMeta::default(); 2];
                }
                player.ramp = (player.ramp + ramp_step).min(1.0);
                (beat, beats_per_sample)
            }
            None if player.ramp > 0.0 && player.last_beats_per_sample > 0.0 => {
                // Stopped: keep reading forward while the ramp falls.
                player.ramp = (player.ramp - ramp_step).max(0.0);
                (player.last_beat + player.last_beats_per_sample, player.last_beats_per_sample)
            }
            None => {
                player.ramp = 0.0;
                player.beats_voices = [BeatsVoiceSlot::default(); 2];
                player.complex_voices = [ComplexVoiceMeta::default(); 2];
                *left = 0.0;
                *right = 0.0;
                continue;
            }
        };
        player.last_beat = beat;
        player.last_beats_per_sample = beats_per_sample;
        let (l, r) = playback.frame_at(
            beat,
            beats_per_sample,
            player.host_rate,
            &mut hint,
            &mut player.beats_voices,
            &mut player.complex_voices,
            complex_engines,
        );
        *left = l * player.ramp;
        *right = r * player.ramp;
    }
    player.region_hint = hint as u64;
}

pub fn region_player_vtable() -> NodeVTable {
    NodeVTable {
        process: Some(region_player_process),
        init: Some(region_player_init),
        ..NodeVTable::default()
    }
}

/// Graph identity of one track's region player.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioPlayerNode {
    pub node_id: i32,
    /// Index into [`AudioTrackPlayers`]' slots.
    pub slot: usize,
}

/// Control-thread owner of every slot and of retired snapshots.
#[derive(Default)]
pub struct AudioTrackPlayers {
    slots: Vec<Box<AudioTrackSlot>>,
    /// Swapped-out snapshots with the rendered sample seen at the swap.
    retired: Vec<(*mut AudioTrackPlayback, u64)>,
    /// Swapped-out session snapshots, likewise.
    retired_sessions: Vec<(*mut AudioSessionPlayback, u64)>,
    rendered: Option<*const AtomicU64>,
    /// The last [`AudioTrackPlayback::generation`] handed out.
    generation: u64,
    /// Every ring a slot has monitored, kept for good: a node may still be
    /// reading one in the block after its slot lets go.
    monitor_rings: Vec<Arc<InputRing>>,
}

// SAFETY: see `AudioTrackSlot`; retired pointers are owned boxes.
unsafe impl Send for AudioTrackPlayers {}

impl AudioTrackPlayers {
    /// Create a slot and its region player node, wired into the track's
    /// voice sums.
    ///
    /// # Safety
    /// `lg` must be the live graph whose state `song` and `rendered` belong
    /// to, and both must outlive the graph.
    pub unsafe fn create_player(
        &mut self,
        lg: *mut crate::audiograph::LiveGraph,
        name: &str,
        song: &SongPositionShared,
        rendered: &AtomicU64,
        registry: &AudioSlotRegistry,
        voice_sum_l: i32,
        voice_sum_r: i32,
    ) -> Result<AudioPlayerNode, String> {
        let slot = Box::new(AudioTrackSlot {
            playback: AtomicPtr::new(std::ptr::null_mut()),
            applied_playback: AtomicU64::new(0),
            applied_region: AtomicI64::new(-1),
            monitor_ring: AtomicPtr::new(std::ptr::null_mut()),
            monitor_channels: AtomicU32::new(0),
            session: AtomicPtr::new(std::ptr::null_mut()),
            session_pitch: AtomicU32::new(0),
            session_status: SessionStatusCell::default(),
            slices: crossbeam_queue::ArrayQueue::new(slices::SLICE_QUEUE_CAPACITY),
            slice_report: SliceReport::default(),
            slices_playing: &registry.slices_playing as *const AtomicBool,
            registry: registry as *const AudioSlotRegistry,
            clock: &registry.clock as *const SessionClock,
            song: song as *const SongPositionShared,
            rendered: rendered as *const AtomicU64,
            complex_engines: UnsafeCell::new(Box::new(ComplexTrackEngines::new())),
        });
        self.rendered = Some(rendered as *const AtomicU64);
        let slot_ptr: *const AudioTrackSlot = &*slot;
        let node_name = CString::new(format!("{name}_regions"))
            .map_err(|_| "audio track name contains NUL".to_string())?;
        let node_id = crate::audiograph::add_node(
            lg,
            region_player_vtable(),
            STATE_SIZE,
            node_name.as_ptr(),
            0,
            2,
            (&slot_ptr as *const *const AudioTrackSlot).cast(),
            std::mem::size_of::<*const AudioTrackSlot>(),
        );
        if node_id < 0 {
            return Err(format!("failed to add region player for '{name}'"));
        }
        crate::audiograph::graph_connect(lg, node_id, 0, voice_sum_l, 0);
        crate::audiograph::graph_connect(lg, node_id, 1, voice_sum_r, 0);
        registry.register(slot_ptr);
        self.slots.push(slot);
        Ok(AudioPlayerNode { node_id, slot: self.slots.len() - 1 })
    }

    /// Publish `playback` to `slot`, retiring what it replaces.
    pub fn publish(&mut self, slot: usize, mut playback: AudioTrackPlayback) {
        let Some(slot) = self.slots.get(slot) else {
            return;
        };
        self.generation += 1;
        playback.generation = self.generation;
        let fresh = Box::into_raw(Box::new(playback));
        let old = slot.playback.swap(fresh, Ordering::AcqRel);
        if !old.is_null() {
            let stamp = self.rendered_now();
            self.retired.push((old, stamp));
        }
        self.reclaim();
    }

    /// Publish `slot`'s session clips, retiring what they replace.
    pub fn publish_session(&mut self, slot: usize, session: AudioSessionPlayback) {
        let Some(slot) = self.slots.get(slot) else {
            return;
        };
        let fresh = Box::into_raw(Box::new(session));
        let old = slot.session.swap(fresh, Ordering::AcqRel);
        if !old.is_null() {
            let stamp = self.rendered_now();
            self.retired_sessions.push((old, stamp));
        }
        self.reclaim();
    }

    /// What `slot`'s slice voices report.
    pub fn slice_report(&self, slot: usize) -> Option<&SliceReport> {
        self.slots.get(slot).map(|slot| &slot.slice_report)
    }

    /// `slot`'s live pitch offset in semitones.
    pub fn set_session_pitch(&self, slot: usize, semitones: f32) {
        if let Some(slot) = self.slots.get(slot) {
            slot.session_pitch.store(semitones.to_bits(), Ordering::Relaxed);
        }
    }

    /// What `slot`'s session voice last reported.
    pub fn session_status(&self, slot: usize) -> SessionStatus {
        self.slots.get(slot).map(|slot| slot.session_status.read()).unwrap_or_default()
    }

    /// What `slot`'s track monitors: `ring`'s channels `left` and `right`
    /// (the same channel twice for a mono input), or nothing.
    pub fn set_monitor(&mut self, slot: usize, monitor: Option<(&Arc<InputRing>, u16, u16)>) {
        let Some(slot) = self.slots.get(slot) else {
            return;
        };
        let Some((ring, left, right)) = monitor else {
            slot.monitor_ring.store(std::ptr::null_mut(), Ordering::Release);
            return;
        };
        if !self.monitor_rings.iter().any(|kept| Arc::ptr_eq(kept, ring)) {
            self.monitor_rings.push(Arc::clone(ring));
        }
        slot.monitor_channels.store(u32::from(left) | u32::from(right) << 16, Ordering::Relaxed);
        slot.monitor_ring.store(Arc::as_ptr(ring) as *mut InputRing, Ordering::Release);
    }

    /// Detach a deleted track's slot. The node may still run until its
    /// deletion applies, so the snapshot is retired, not freed.
    pub fn clear(&mut self, slot: usize) {
        let Some(slot) = self.slots.get(slot) else {
            return;
        };
        slot.monitor_ring.store(std::ptr::null_mut(), Ordering::Release);
        let old = slot.playback.swap(std::ptr::null_mut(), Ordering::AcqRel);
        let stamp = self.rendered_now();
        if !old.is_null() {
            self.retired.push((old, stamp));
        }
        let old = slot.session.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !old.is_null() {
            self.retired_sessions.push((old, stamp));
        }
    }

    fn rendered_now(&self) -> u64 {
        self.rendered
            .map(|rendered| unsafe { (*rendered).load(Ordering::SeqCst) })
            .unwrap_or(0)
    }

    /// Free retired snapshots the audio thread can no longer be reading:
    /// any block in flight at the swap started at or before the stamp, and
    /// the rendered counter only passes the stamp once that block is done.
    pub fn reclaim(&mut self) {
        let now = self.rendered_now();
        self.retired.retain(|&(snapshot, stamp)| {
            if now > stamp {
                drop(unsafe { Box::from_raw(snapshot) });
                false
            } else {
                true
            }
        });
        self.retired_sessions.retain(|&(snapshot, stamp)| {
            if now > stamp {
                drop(unsafe { Box::from_raw(snapshot) });
                false
            } else {
                true
            }
        });
    }

    #[cfg(test)]
    pub fn retired_len(&self) -> usize {
        self.retired.len()
    }

    /// The session snapshot `slot` currently plays (tests).
    #[cfg(test)]
    pub fn published_session(&self, slot: usize) -> Option<&AudioSessionPlayback> {
        unsafe { self.slots.get(slot)?.session.load(Ordering::Acquire).as_ref() }
    }

    /// The snapshot `slot` currently plays (tests).
    #[cfg(test)]
    pub fn published(&self, slot: usize) -> Option<&AudioTrackPlayback> {
        unsafe { self.slots.get(slot)?.playback.load(Ordering::Acquire).as_ref() }
    }
}

/// Every slot, for the audio callback's lock pass. Slots are never freed
/// (see `Drop for AudioTrackPlayers`), so a registered pointer stays valid.
pub struct AudioSlotRegistry {
    slots: [AtomicPtr<AudioTrackSlot>; MAX_AUDIO_SLOTS],
    len: AtomicUsize,
    /// The render timeline every slot's session voice reads.
    pub clock: SessionClock,
    /// Session clip tokens, statuses and index for the Lisp natives.
    pub board: AudioClipBoard,
    /// Each track's slot plus one (0: not an audio track), so the audio
    /// callback can hand a slice to the track it names. The App keeps it
    /// current ([`AudioSlotRegistry::set_track_slots`]).
    track_slots: Box<[AtomicU32]>,
    /// The transport as the slice voices see it: the callback publishes it
    /// every block, whatever the render is for.
    slices_playing: AtomicBool,
    /// The slice voice pool and its combos (docs/voice-pool-spec.md).
    pub pool: voice_pool::VoicePool,
    /// The arrangement's combo lane and its recording
    /// (docs/combo-recording-spec.md).
    pub lane: combo_lane::ComboLaneRuntime,
}

/// More than `MAX_TRACKS`: a deleted track's slot is not reused.
const MAX_AUDIO_SLOTS: usize = 256;

impl Default for AudioSlotRegistry {
    fn default() -> Self {
        Self {
            slots: std::array::from_fn(|_| AtomicPtr::new(std::ptr::null_mut())),
            len: AtomicUsize::new(0),
            clock: SessionClock::default(),
            board: AudioClipBoard::default(),
            track_slots: (0..crate::sequencer::MAX_TRACKS).map(|_| AtomicU32::new(0)).collect(),
            slices_playing: AtomicBool::new(false),
            pool: voice_pool::VoicePool::default(),
            lane: combo_lane::ComboLaneRuntime::default(),
        }
    }
}

impl AudioSlotRegistry {
    fn register(&self, slot: *const AudioTrackSlot) {
        let index = self.len.load(Ordering::Acquire);
        if index < MAX_AUDIO_SLOTS {
            self.slots[index].store(slot as *mut AudioTrackSlot, Ordering::Release);
            self.len.store(index + 1, Ordering::Release);
        }
    }

    /// Which slot each audio track plays through: `(track, slot)` pairs;
    /// every other track has none.
    pub fn set_track_slots(&self, players: impl IntoIterator<Item = (usize, usize)>) {
        // Called every UI frame: no allocation.
        let mut next = [0u32; crate::sequencer::MAX_TRACKS];
        for (track, slot) in players {
            if let Some(entry) = next.get_mut(track) {
                *entry = slot as u32 + 1;
            }
        }
        for (cell, value) in self.track_slots.iter().zip(next) {
            cell.store(value, Ordering::Release);
        }
    }

    /// Whether `track` is an audio track with a player.
    pub fn track_has_slot(&self, track: usize) -> bool {
        self.track_slots.get(track).is_some_and(|slot| slot.load(Ordering::Acquire) != 0)
    }

    /// `track`'s slot plus one, 0 for a track that is not an audio track:
    /// what a slice played elsewhere names its clip's owner by
    /// (`SliceStart::source_slot`).
    pub fn track_source_slot(&self, track: usize) -> u32 {
        self.track_slots.get(track).map_or(0, |slot| slot.load(Ordering::Acquire))
    }

    fn slot_ref(&self, slot: usize) -> Option<&AudioTrackSlot> {
        if slot >= self.len.load(Ordering::Acquire).min(MAX_AUDIO_SLOTS) {
            return None;
        }
        // SAFETY: slots are never freed (`Drop for AudioTrackPlayers`).
        unsafe { self.slots[slot].load(Ordering::Acquire).as_ref() }
    }

    /// The session clips slot `slot` plays now (audio thread: see the
    /// lifetime note in `region_player_process`).
    unsafe fn session_of_slot<'a>(&self, slot: usize) -> Option<&'a AudioSessionPlayback> {
        self.slot_ref(slot)?.session.load(Ordering::Acquire).as_ref()
    }

    /// What `track`'s slice voices last reported, for the voice pool.
    pub fn slice_activity(&self, track: usize) -> voice_pool::VoiceActivity {
        let slot = self.track_source_slot(track);
        let report = (slot != 0).then(|| self.slot_ref(slot as usize - 1)).flatten().map(|slot| &slot.slice_report);
        report.map_or_else(Default::default, |report| {
            let (sounding, level) = report.activity();
            voice_pool::VoiceActivity { sounding, level }
        })
    }

    /// The callback's per-block transport report to the slice voices.
    pub fn publish_slice_transport(&self, playing: bool) {
        self.slices_playing.store(playing, Ordering::Relaxed);
    }

    /// Hand `slice` to `track`'s player for the block about to render
    /// (audio callback). False when the track has no player or its queue
    /// is full: the slice is lost.
    pub fn push_slice(&self, track: usize, slice: SliceStart) -> bool {
        let Some(slot) = self.track_slots.get(track).map(|slot| slot.load(Ordering::Acquire)) else {
            return false;
        };
        if slot == 0 || slot as usize > self.len.load(Ordering::Acquire).min(MAX_AUDIO_SLOTS) {
            return false;
        }
        let Some(slot) = (unsafe { self.slots[slot as usize - 1].load(Ordering::Acquire).as_ref() }) else {
            return false;
        };
        slot.slices.push(slice).is_ok()
    }
}

/// Apply region locks for the block starting at `block_start`: for each
/// track whose snapshot locks anything, push every lock parameter's value
/// (the region's lock, else the track value) when the region it is in or
/// its snapshot changed, and re-assert the region's locks every block
/// otherwise, so a track-value write (a knob, a Play/Stop resync) cannot
/// undo a lock while its region plays.
///
/// # Safety
/// Audio callback thread only (the param ring's producer); `lg` is the live
/// graph the slots' nodes belong to.
pub unsafe fn apply_region_locks(
    lg: *mut crate::audiograph::LiveGraph,
    registry: &AudioSlotRegistry,
    block_start: u64,
) {
    region_lock_pass(registry, block_start, |param, value| unsafe {
        crate::audiograph::params_push_wrapper(
            lg,
            crate::audiograph::ParamMsg { idx: param.idx, logical_id: param.logical_id, fvalue: value },
        );
    });
}

/// [`apply_region_locks`]' body, with the param write abstracted (tests).
fn region_lock_pass(registry: &AudioSlotRegistry, block_start: u64, mut push: impl FnMut(&LockParam, f32)) {
    for slot in &registry.slots[..registry.len.load(Ordering::Acquire).min(MAX_AUDIO_SLOTS)] {
        let Some(slot) = (unsafe { slot.load(Ordering::Acquire).as_ref() }) else {
            continue;
        };
        let pointer = slot.playback.load(Ordering::Acquire);
        let Some(playback) = (unsafe { pointer.as_ref() }) else {
            continue;
        };
        if playback.lock_params.is_empty() {
            continue;
        }
        let beat = unsafe { (*slot.song).render_mapping(block_start) }
            .and_then(|mapping| mapping.song_beat(block_start, 0));
        apply_slot_locks(slot, playback, beat, &mut push);
    }
}

/// One slot's step of [`region_lock_pass`] at song `beat` (`None`: the
/// transport is stopped or outside the song).
fn apply_slot_locks(
    slot: &AudioTrackSlot,
    playback: &AudioTrackPlayback,
    beat: Option<f64>,
    push: &mut impl FnMut(&LockParam, f32),
) {
    let generation = playback.generation;
    let previous = slot.applied_region.load(Ordering::Relaxed);
    let region = beat
        .and_then(|beat| playback.region_at(beat, previous.max(0) as usize))
        .map_or(-1, |index| index as i64);
    let locks = usize::try_from(region).ok().map(|index| playback.regions[index].locks.as_slice());
    if slot.applied_playback.load(Ordering::Relaxed) != generation || previous != region {
        for (index, param) in playback.lock_params.iter().enumerate() {
            let locked = locks.and_then(|locks| locks.iter().find(|(i, _)| *i as usize == index));
            push(param, locked.map_or(param.base, |&(_, value)| value));
        }
        slot.applied_playback.store(generation, Ordering::Relaxed);
        slot.applied_region.store(region, Ordering::Relaxed);
    } else if let Some(locks) = locks {
        for &(index, value) in locks {
            if let Some(param) = playback.lock_params.get(index as usize) {
                push(param, value);
            }
        }
    }
}

impl Drop for AudioTrackPlayers {
    fn drop(&mut self) {
        // The graph is torn down after the App and may still be rendering:
        // nodes hold slot pointers, and a retired snapshot may still be read
        // by a block that started before its swap. Release them with the
        // process rather than racing the audio thread here.
        self.retired.clear();
        self.retired_sessions.clear();
        for slot in self.slots.drain(..) {
            std::mem::forget(slot);
        }
        for ring in self.monitor_rings.drain(..) {
            std::mem::forget(ring);
        }
    }
}

#[cfg(test)]
mod tests;
