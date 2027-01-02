//! Session clips in the region player (docs/audio-session-clips-spec.md
//! §5-§6).
//!
//! The control thread publishes an [`AudioSessionPlayback`] per track: the
//! track's latest launch and the decoded sources of its clips. The node arms
//! a new launch against the render timeline the callback publishes per block
//! ([`SessionClock`]: beats since Play, the metronome's clock) and fires it
//! on the frame its boundary falls on, once its source is resident.
//!
//! A playing voice is a launch plus an anchor beat: the source position at
//! beat `b` is `start + (b - anchor) · frames_per_beat`, wrapped into the
//! loop. A launch whose source decoded after its boundary therefore fires
//! with its anchor still on the boundary and plays where it would have been
//! (catch-up); a legato launch takes the outgoing voice's anchor; a Play
//! edge arms the current launch at beat 0, so every track starts on Play's
//! first frame. Swaps crossfade; starts and stops ramp; while a session
//! voice sounds the track's arrangement regions are ducked out.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use super::{
    complex_voice_frame, read_looped_stereo_at, BeatsVoiceSlot, ComplexStart, ComplexVoiceMeta, SourcePcm,
    COMPLEX_PRIME_STRIDE, DECLICK_FRAMES,
};
use crate::instruments::beats_warp::{one_pole_coeff, BeatsBlock, BeatsFrame, BeatsWarp, RATIO_SMOOTH_SECONDS};
use crate::instruments::complex_warp::{ComplexBlock, ComplexWarp};
use crate::instruments::warp_map::{WarpMap, WarpMarker};
use crate::instruments::{sample_core, warp_grid};
use crate::quantized_launch::{launch_deadline, LaunchQuantize};
use crate::sequencer::SongRenderMapping;

/// Host frames of the equal-power crossfade between an outgoing and an
/// incoming clip (about 5.8 ms at 44.1 kHz).
pub const SWAP_XFADE_FRAMES: f32 = 256.0;

mod board;
pub use board::{AudioClipBoard, BoardStatus, ClipIndexEntry};

/// The render timeline, published by the audio callback before the graph
/// renders each block. Shared by every slot (in the `AudioSlotRegistry`).
#[derive(Default)]
pub struct SessionClock {
    block_sample: AtomicU64,
    block_beat_bits: AtomicU64,
    beats_per_frame_bits: AtomicU64,
    playing: AtomicBool,
    play_serial: AtomicU64,
}

impl SessionClock {
    /// The block starting at rendered sample `block_sample` begins at
    /// render-timeline beat `block_beat` (0 on Play's first frame). Callback
    /// thread only.
    pub fn publish(&self, block_sample: u64, block_beat: f64, beats_per_frame: f64, playing: bool) {
        if playing && !self.playing.load(Ordering::Relaxed) {
            self.play_serial.fetch_add(1, Ordering::Relaxed);
        }
        self.block_sample.store(block_sample, Ordering::Relaxed);
        self.block_beat_bits.store(block_beat.to_bits(), Ordering::Relaxed);
        self.beats_per_frame_bits.store(beats_per_frame.to_bits(), Ordering::Relaxed);
        self.playing.store(playing, Ordering::Release);
    }

    pub fn read(&self) -> ClockReading {
        let playing = self.playing.load(Ordering::Acquire);
        ClockReading {
            block_sample: self.block_sample.load(Ordering::Relaxed),
            block_beat: f64::from_bits(self.block_beat_bits.load(Ordering::Relaxed)),
            beats_per_frame: f64::from_bits(self.beats_per_frame_bits.load(Ordering::Relaxed)),
            playing,
            play_serial: self.play_serial.load(Ordering::Relaxed),
        }
    }
}

/// One read of the [`SessionClock`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClockReading {
    pub block_sample: u64,
    pub block_beat: f64,
    pub beats_per_frame: f64,
    pub playing: bool,
    /// Counts Play edges: a change is a fresh Play.
    pub play_serial: u64,
}

impl ClockReading {
    /// The render-timeline beat of rendered sample `sample`.
    pub fn beat_at(&self, sample: u64) -> f64 {
        self.block_beat + (sample as i64 - self.block_sample as i64) as f64 * self.beats_per_frame
    }
}

/// How a launch maps beats to source frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionWarp {
    /// The source's own rate (times pitch), whatever the tempo.
    Off,
    /// Pitch-independent transient/beat time stretch ([`crate::instruments::beats_warp`]).
    #[default]
    Beats,
    /// Pitch-independent harmonic/polyphonic phase-vocoder stretch ([`crate::instruments::complex_warp`]).
    Complex,
    /// Tempo-locked varispeed: pitch follows tempo.
    Repitch,
}

/// A launch as the audio thread plays it: everything resolved to numbers,
/// so clip edits made after it never change a voice already playing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SessionLaunch {
    /// A new token is a new launch.
    pub token: u64,
    /// The clip to play; 0 stops the track.
    pub clip: u64,
    pub quantize: LaunchQuantize,
    /// Keep the outgoing clip's position (its anchor) instead of starting.
    pub legato: bool,
    /// Render-timeline beat the boundary counts from (clamped to the beat
    /// the node sees the launch at); `None` counts from then.
    pub issued_beat: Option<f64>,
    /// Optional `(play_serial, anchor_beat)` to join an already-playing
    /// transport pass in exact phase lock (e.g. splitting a live Wet-Stamp
    /// onto a newly spawned audio track mid-playback). Ignored on any
    /// subsequent Play pass so Stop + Play starts cleanly from beat 0.
    pub sync_anchor: Option<(u64, f64)>,
    /// Source frame the launch plays from.
    pub start_frame: f64,
    /// Loop region `[start, end)` in source frames (end 0 or past the
    /// source: its end). Not looping, its end ends the clip.
    pub loop_window: (f64, f64),
    pub looping: bool,
    /// Clip id on the same track to transition to automatically when this
    /// non-looping clip reaches its end (`0`: none). Ignored while `looping`
    /// is true.
    pub follow_clip: u64,
    /// Tempo the source was played at (Beats / Re-Pitch).
    pub sample_bpm: f64,
    /// The beat grid's anchor (a downbeat) in source frames.
    pub anchor_frame: f64,
    pub warp: SessionWarp,
    pub preserve: i32,
    pub fill: i32,
    pub decay: f32,
    pub transpose: f32,
    /// Linear clip gain.
    pub gain: f32,
}

impl Default for SessionLaunch {
    fn default() -> Self {
        Self {
            token: 0,
            clip: 0,
            quantize: LaunchQuantize::Off,
            legato: false,
            issued_beat: None,
            sync_anchor: None,
            start_frame: 0.0,
            loop_window: (0.0, 0.0),
            looping: true,
            follow_clip: 0,
            sample_bpm: 120.0,
            anchor_frame: 0.0,
            warp: SessionWarp::Beats,
            preserve: warp_grid::PRESERVE_TRANSIENTS,
            fill: crate::instruments::beats_warp::FILL_LOOP,
            decay: 0.0,
            transpose: 0.0,
            gain: 1.0,
        }
    }
}

/// Non-destructive live overlay evaluated inline on the audio thread while an
/// Edit Selection / Paste-Mix stamp is staged on a clip. Keeps playback
/// sample-accurate across Off, Repitch, Beats, and Complex warp modes without
/// cloning or rewriting the underlying clip PCM on every interactive tweak.
#[derive(Clone)]
pub struct SessionLiveOverlay {
    /// Prepared interleaved stereo slice PCM (already resampled/warped/trimmed/
    /// reversed into the canvas sample rate).
    pub samples: Arc<[f32]>,
    /// Start frame on the canvas where `samples` lands.
    pub at_frame: usize,
    /// Nominal trimmed slice length in canvas frames (for fade-out alignment
    /// even when truncated by canvas end).
    pub nominal_frames: usize,
    /// Optional silenced cut hole `(start_frame, end_frame, xfade_frames)` for
    /// Lift / Edit Selection.
    pub cut_range: Option<(usize, usize, usize)>,
    /// True for `PasteOverwrite` (equal-power crossfade replacing canvas audio),
    /// false for `PasteMix` (additive mix with linear fade-in / fade-out).
    pub overwrite: bool,
    /// Pre-multiplied linear channel gains (`linear_gain * pan_l`, `linear_gain * pan_r`).
    pub gain_l: f32,
    pub gain_r: f32,
    /// Fade-in and fade-out (or overwrite edge crossfade) lengths in canvas frames.
    pub fade_in_frames: usize,
    pub fade_out_frames: usize,
}

impl SessionLiveOverlay {
    /// Evaluate one integer canvas `frame` of `base_samples` with this live
    /// overlay applied. Zero allocations; O(1).
    #[inline]
    pub fn sample_at(&self, base_samples: &[f32], frame: usize) -> (f32, f32) {
        let mut l = base_samples[frame * 2];
        let mut r = base_samples[frame * 2 + 1];

        if let Some((cut_s, cut_e, cut_xfade)) = self.cut_range {
            if frame >= cut_s && frame < cut_e {
                let i = frame - cut_s;
                let len = cut_e - cut_s;
                let env = if cut_xfade > 0 && i < cut_xfade {
                    1.0 - (i as f32 / cut_xfade as f32)
                } else if cut_xfade > 0 && i >= len - cut_xfade {
                    1.0 - ((len - 1 - i) as f32 / cut_xfade as f32)
                } else {
                    0.0
                };
                l *= env;
                r *= env;
            }
        }

        if frame >= self.at_frame {
            let i = frame - self.at_frame;
            let slice_frames = self.samples.len() / 2;
            if i < slice_frames {
                let sl = self.samples[i * 2] * self.gain_l;
                let sr = self.samples[i * 2 + 1] * self.gain_r;
                if self.overwrite {
                    let xfade = self.fade_in_frames.min(slice_frames / 2);
                    if xfade > 0 && i < xfade {
                        let (out_g, in_g) = crate::sequencer::crossfade_gains(i as f64 / xfade as f64);
                        l = l * out_g + sl * in_g;
                        r = r * out_g + sr * in_g;
                    } else if xfade > 0 && i >= slice_frames - xfade {
                        let (out_g, in_g) =
                            crate::sequencer::crossfade_gains((slice_frames - 1 - i) as f64 / xfade as f64);
                        l = l * out_g + sl * in_g;
                        r = r * out_g + sr * in_g;
                    } else {
                        l = sl;
                        r = sr;
                    }
                } else {
                    let mut env = 1.0f32;
                    if self.fade_in_frames > 0 && i < self.fade_in_frames {
                        env *= i as f32 / self.fade_in_frames as f32;
                    }
                    if self.fade_out_frames > 0
                        && i >= self.nominal_frames.saturating_sub(self.fade_out_frames)
                    {
                        let rem = self.nominal_frames.saturating_sub(1).saturating_sub(i);
                        env *= rem as f32 / self.fade_out_frames as f32;
                    }
                    l += sl * env;
                    r += sr * env;
                }
            }
        }

        (l, r)
    }

    /// Flatten this overlay onto `base` into a standalone [`SourcePcm`]. Only
    /// called on demand (e.g. Bake / Capture / tests), never during interactive
    /// dragging.
    pub fn apply_to_pcm(&self, base: &SourcePcm) -> SourcePcm {
        let total = base.frames();
        let mut out = base.samples.to_vec();
        if let Some((cut_s, cut_e, _)) = self.cut_range {
            let lo = cut_s.min(total);
            let hi = cut_e.min(total);
            for f in lo..hi {
                let (l, r) = self.sample_at(&base.samples, f);
                out[f * 2] = l;
                out[f * 2 + 1] = r;
            }
        }
        let slice_frames = self.samples.len() / 2;
        if slice_frames > 0 && self.at_frame < total {
            let lo = self.at_frame;
            let hi = (self.at_frame + slice_frames).min(total);
            for f in lo..hi {
                let (l, r) = self.sample_at(&base.samples, f);
                out[f * 2] = l;
                out[f * 2 + 1] = r;
            }
        }
        SourcePcm {
            samples: out.into_boxed_slice(),
            sample_rate: base.sample_rate,
        }
    }
}

/// Linear-interpolated unlooped stereo read matching [`sample_core::read_stereo_at`]
/// with an inline [`SessionLiveOverlay`].
#[inline]
fn read_stereo_with_overlay(samples: &[f32], overlay: &SessionLiveOverlay, position: f64) -> (f32, f32) {
    if !(position >= 0.0) {
        return (0.0, 0.0);
    }
    let frames = samples.len() / 2;
    let idx = position as usize;
    if idx >= frames {
        return (0.0, 0.0);
    }
    let frac = (position - idx as f64) as f32;
    let (s0_l, s0_r) = overlay.sample_at(samples, idx);
    let (s1_l, s1_r) = if idx + 1 < frames {
        overlay.sample_at(samples, idx + 1)
    } else {
        (0.0, 0.0)
    };
    (s0_l + frac * (s1_l - s0_l), s0_r + frac * (s1_r - s0_r))
}

/// Linear-interpolated looped stereo read matching [`read_looped_stereo_at`]
/// with an inline [`SessionLiveOverlay`].
#[inline]
fn read_looped_stereo_with_overlay(
    samples: &[f32],
    overlay: &SessionLiveOverlay,
    position: f64,
    start: f64,
    end: f64,
) -> (f32, f32) {
    let total_frames = samples.len() / 2;
    let len = end - start;
    if total_frames == 0 || !(len > 0.0) {
        return (0.0, 0.0);
    }
    let pos = if position >= end {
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
    let idx1 = if idx0 + 1 >= end_idx { start_idx } else { idx0 + 1 };
    let (l0, r0) = overlay.sample_at(samples, idx0);
    let (l1, r1) = overlay.sample_at(samples, idx1);
    (l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac)
}

/// A clip's decoded source.
#[derive(Clone)]
pub struct SessionSource {
    pub clip: u64,
    pub pcm: Arc<SourcePcm>,
    /// The source's onsets (sorted source frames; empty until analysed):
    /// Beats warp's Transients mode cuts its segments at them.
    pub onsets: Arc<[u32]>,
    /// The clip's warp markers (normalized; fewer than two: the launch's
    /// `sample_bpm` and `anchor_frame` line). Live: a marker edit reaches
    /// the playing voice without a relaunch.
    pub markers: Arc<[WarpMarker]>,
    /// [`crate::instruments::warp_map::markers_key`] of `markers`: a change resets the Beats voice onto them.
    pub markers_key: u64,
    /// Monotonic revision of the clip's evaluated waveform sculpting stack
    /// (`0` for unedited clips); forces republish when `pcm` changes in place.
    pub edit_rev: u64,
    /// Optional live Edit Selection / Paste-Mix overlay evaluated inline on the
    /// audio thread without cloning `pcm`.
    pub live_overlay: Option<Arc<SessionLiveOverlay>>,
}

impl SessionSource {
    /// The beat↔frame map of `launch` playing this source.
    fn map(&self, launch: &SessionLaunch) -> WarpMap<'_> {
        WarpMap::new(&self.markers, launch.anchor_frame, launch.sample_bpm, self.pcm.sample_rate.max(1) as f64)
    }
}

/// What one track's session voice plays: the latest launch (kept across
/// transport stops: the next Play starts it), the resident sources, and the
/// pre-resolved launch templates for clips reachable via follow actions.
#[derive(Clone, Default)]
pub struct AudioSessionPlayback {
    pub launch: Option<SessionLaunch>,
    pub sources: Vec<SessionSource>,
    pub follow_clips: Vec<SessionLaunch>,
}

impl AudioSessionPlayback {
    pub(super) fn source(&self, clip: u64) -> Option<&SessionSource> {
        self.sources.iter().find(|source| source.clip == clip)
    }

    pub(super) fn follow_launch(&self, clip: u64) -> Option<SessionLaunch> {
        self.follow_clips.iter().find(|launch| launch.clip == clip).copied()
    }
}

/// The node's report to the control thread (node writes, any thread reads).
#[derive(Default)]
pub struct SessionStatusCell {
    applied: AtomicU64,
    armed: AtomicU64,
    playing_clip: AtomicU64,
    boundary_bits: AtomicU64,
    anchor_bits: AtomicU64,
    position_bits: AtomicU64,
    source_rate: AtomicU32,
    cycles_bits: AtomicU64,
    cycle_beats_bits: AtomicU64,
    looping: AtomicBool,
    fires: AtomicU64,
}

/// What a track's session voice is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SessionStatus {
    /// The newest launch token that has fired (a stop included).
    pub applied: u64,
    /// The launch token waiting for its boundary (0: none).
    pub armed: u64,
    /// The clip sounding (0: none).
    pub playing_clip: u64,
    /// How many launches have fired on this voice. Play fires the current
    /// launch again under its old token, and from beat 0 its boundary is
    /// the same too: only this tells that fire from the one before.
    pub fires: u64,
    /// Render-timeline beat the applied launch fired on.
    pub boundary_beat: f64,
    /// Beat its source position counts from (the boundary, or the outgoing
    /// clip's anchor for a legato launch).
    pub anchor_beat: f64,
    /// Source frame the playing clip had reached at the end of the last block.
    pub position_frame: f64,
    pub source_rate: u32,
    /// How far the playing clip has got (default: none plays).
    pub progress: ClipProgress,
}

impl SessionStatusCell {
    pub fn read(&self) -> SessionStatus {
        SessionStatus {
            applied: self.applied.load(Ordering::Acquire),
            armed: self.armed.load(Ordering::Relaxed),
            playing_clip: self.playing_clip.load(Ordering::Relaxed),
            fires: self.fires.load(Ordering::Relaxed),
            boundary_beat: f64::from_bits(self.boundary_bits.load(Ordering::Relaxed)),
            anchor_beat: f64::from_bits(self.anchor_bits.load(Ordering::Relaxed)),
            position_frame: f64::from_bits(self.position_bits.load(Ordering::Relaxed)),
            source_rate: self.source_rate.load(Ordering::Relaxed),
            progress: ClipProgress {
                cycles: f64::from_bits(self.cycles_bits.load(Ordering::Relaxed)),
                cycle_beats: f64::from_bits(self.cycle_beats_bits.load(Ordering::Relaxed)),
                looping: self.looping.load(Ordering::Relaxed),
            },
        }
    }

    fn write(&self, status: &SessionStatus) {
        self.armed.store(status.armed, Ordering::Relaxed);
        self.playing_clip.store(status.playing_clip, Ordering::Relaxed);
        self.boundary_bits.store(status.boundary_beat.to_bits(), Ordering::Relaxed);
        self.anchor_bits.store(status.anchor_beat.to_bits(), Ordering::Relaxed);
        self.position_bits.store(status.position_frame.to_bits(), Ordering::Relaxed);
        self.source_rate.store(status.source_rate, Ordering::Relaxed);
        self.cycles_bits.store(status.progress.cycles.to_bits(), Ordering::Relaxed);
        self.cycle_beats_bits.store(status.progress.cycle_beats.to_bits(), Ordering::Relaxed);
        self.looping.store(status.progress.looping, Ordering::Relaxed);
        self.fires.store(status.fires, Ordering::Relaxed);
        self.applied.store(status.applied, Ordering::Release);
    }
}

/// Pre-allocated Complex warp engines for the session clip player's active and
/// outgoing crossfade voices, and the armed launch's engine priming ahead of
/// its boundary (owned by `ComplexTrackEngines` on `AudioTrackSlot`).
pub(super) struct SessionComplexEngines {
    pub voice: ComplexWarp,
    pub fading: ComplexWarp,
    pub next: ComplexWarp,
}

impl SessionComplexEngines {
    pub fn new() -> Self {
        Self {
            voice: ComplexWarp::new(),
            fading: ComplexWarp::new(),
            next: ComplexWarp::new(),
        }
    }
}

/// The armed Complex launch `engines.next` is priming for, sliced across
/// the wait for its boundary so it starts primed (no bridge).
#[derive(Clone, Copy, Default, PartialEq)]
struct AheadPrime {
    /// `(token, clip, boundary beat bits, markers_key)`; `None`: nothing primes.
    key: Option<(u64, u64, u64, u64)>,
    /// Too little lead to finish: the voice bridges instead.
    skipped: bool,
    countdown: u32,
}

#[derive(Clone, Copy)]
struct SessionVoice {
    active: bool,
    launch: SessionLaunch,
    anchor_beat: f64,
    beats: BeatsVoiceSlot,
    complex: ComplexVoiceMeta,
}

impl Default for SessionVoice {
    fn default() -> Self {
        Self {
            active: false,
            launch: SessionLaunch::default(),
            anchor_beat: 0.0,
            beats: BeatsVoiceSlot::default(),
            complex: ComplexVoiceMeta::default(),
        }
    }
}

/// The session half of the region player's node state (inline, `Copy`).
#[derive(Clone, Copy, Default)]
pub(super) struct SessionState {
    seen_token: u64,
    seen_serial: u64,
    armed: Option<(SessionLaunch, f64)>,
    voice: SessionVoice,
    /// The outgoing voice under the crossfade.
    fading: SessionVoice,
    /// Crossfade progress 0..1 (1: none running) and its step per frame.
    xfade: f32,
    xfade_step: f32,
    /// The arrangement's level under the session (1: no session voice).
    duck: f32,
    applied: u64,
    /// Launches fired, a Play's re-fire of the current one included.
    fires: u64,
    boundary_beat: f64,
    last_beat: f64,
    last_beats_per_frame: f64,
    ahead: AheadPrime,
    /// Beats the song transport has jumped back (net) this pass: a loop
    /// wrap or a seek. Voices read at `render beat - song_shift`, so a
    /// session clip follows the song's loop brace the way latched MIDI
    /// lanes (anchored to song beat 0) do, while launch deadlines and
    /// reported beats stay on the render timeline.
    song_shift: f64,
    /// The song beat heard on the previous frame (`None`: no song pass).
    last_song_beat: Option<f64>,
}

impl SessionState {
    pub(super) fn new() -> Self {
        Self { xfade: 1.0, duck: 1.0, ..Self::default() }
    }

    fn sounding(&self) -> bool {
        self.voice.active || self.fading.active
    }

    /// Start a crossfade of `frames` from the fading voice to the voice.
    fn start_xfade(&mut self, frames: f32) {
        self.xfade = 0.0;
        self.xfade_step = 1.0 / frames.max(1.0);
    }

    /// The voice moves out under a crossfade of `frames`.
    fn fade_out_voice(&mut self, frames: f32, engines: &mut SessionComplexEngines) {
        if self.voice.active {
            self.fading = self.voice;
            std::mem::swap(&mut engines.voice, &mut engines.fading);
            self.voice.active = false;
            self.start_xfade(frames);
        }
    }

    /// Follow the song transport at one frame: a discontinuity in the song
    /// beat (a loop wrap, a seek) shifts every voice's phase by the jump.
    /// `render_beat` is this frame's render-timeline beat.
    fn follow_song(&mut self, song_beat: Option<f64>, beats_per_frame: f64, render_beat: f64) {
        if let (Some(previous), Some(beat)) = (self.last_song_beat, song_beat) {
            let expected = previous + beats_per_frame;
            let tolerance = 4.0 * beats_per_frame.max(1e-12);
            if (beat - expected).abs() > tolerance {
                let jump = expected - beat;
                // A launch quantized onto the loop end can fire a rounding
                // frame before the wrap shows: it belongs after the wrap.
                for voice in [&mut self.voice, &mut self.fading] {
                    if voice.active && voice.anchor_beat + self.song_shift > render_beat - tolerance {
                        voice.anchor_beat -= jump;
                    }
                }
                self.song_shift += jump;
            }
        }
        if song_beat.is_some() {
            self.last_song_beat = song_beat;
        }
    }

    fn fire(
        &mut self,
        launch: SessionLaunch,
        deadline: f64,
        anchor_override: Option<f64>,
        engines: &mut SessionComplexEngines,
    ) {
        self.applied = launch.token;
        self.fires = self.fires.wrapping_add(1);
        self.boundary_beat = deadline;
        let outgoing = self.voice.active;
        // Voice anchors live on the shifted (song-following) timeline.
        let anchor = if let Some(anchor) = anchor_override {
            anchor
        } else if launch.legato && outgoing {
            self.voice.anchor_beat
        } else {
            deadline - self.song_shift
        };
        self.fade_out_voice(SWAP_XFADE_FRAMES, engines);
        if launch.clip != 0 {
            self.voice = SessionVoice {
                active: true,
                launch,
                anchor_beat: anchor,
                beats: BeatsVoiceSlot::default(),
                complex: ComplexVoiceMeta::default(),
            };
            if !outgoing {
                // From silence: the declick ramp every edge gets.
                self.fading.active = false;
                self.start_xfade(DECLICK_FRAMES as f32);
            }
        }
    }
}

/// The loop window clamped to a source of `total` frames.
fn window(launch: &SessionLaunch, total: f64) -> (f64, f64) {
    let (start, end) = launch.loop_window;
    let end = if end <= 0.0 || end > total { total } else { end };
    let start = start.clamp(0.0, (end - 1.0).max(0.0));
    (start, end)
}

/// How far a playing clip has got, for the mixer's clip progress (Ableton's
/// track status): a looping clip in loop passes, one that does not loop as
/// the part of its start-to-end run behind it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClipProgress {
    /// Looping: passes through the loop since the loop's start, fractional
    /// (a start inside the loop counts from the loop's start, as the voice
    /// plays it); not looping: 0..1 from start to end.
    pub cycles: f64,
    /// Timeline beats in one pass (the loop, or the start-to-end run).
    pub cycle_beats: f64,
    /// It loops (a window of at least a frame, with looping on).
    pub looping: bool,
}

/// [`ClipProgress`] of `voice` at `beat`, on the same clock as
/// [`expected_position`].
#[allow(clippy::too_many_arguments)]
fn clip_progress(
    voice: &SessionVoice,
    map: &WarpMap,
    beat: f64,
    beats_per_frame: f64,
    src_rate: f64,
    host_rate: f64,
    speed: f64,
    total: f64,
) -> ClipProgress {
    let launch = &voice.launch;
    let (ls, le) = window(launch, total);
    let looped = launch.looping && le - ls >= 1.0;
    let elapsed = if looped { beat - voice.anchor_beat } else { (beat - voice.anchor_beat).max(0.0) };
    // From where the pass is counted to where it ends, in timeline beats.
    let (from, to, start) = if looped {
        (ls, le, launch.start_frame.clamp(ls, le - 1.0))
    } else {
        let start = launch.start_frame.clamp(0.0, total);
        (start, le, start)
    };
    // Timeline beats from `from` to a later frame.
    let from_beat = (launch.warp != SessionWarp::Off).then(|| map.beat_at(from));
    let beats_to = |frame: f64| match from_beat {
        _ if frame == from => 0.0,
        Some(from_beat) => map.beat_at(frame) - from_beat,
        None => {
            // Source frames per timeline beat.
            let per_beat = (src_rate / host_rate) * speed / beats_per_frame.max(1e-12);
            (frame - from) / per_beat.max(1e-12)
        }
    };
    let cycle_beats = beats_to(to);
    if !(cycle_beats > 1e-9) {
        return ClipProgress::default();
    }
    let cycles = (beats_to(start) + elapsed) / cycle_beats;
    let cycles = if looped { if cycles < 0.0 { cycles.rem_euclid(1.0) } else { cycles } } else { cycles.min(1.0) };
    ClipProgress { cycles, cycle_beats, looping: looped }
}

/// Voice-timeline beat when a non-looping voice reaches its end (`le`).
/// Returns `None` while `looping` is enabled on a valid loop window.
#[allow(clippy::too_many_arguments)]
fn voice_end_beat(
    voice: &SessionVoice,
    map: &WarpMap,
    beats_per_frame: f64,
    src_rate: f64,
    host_rate: f64,
    speed: f64,
    total: f64,
) -> Option<f64> {
    let launch = &voice.launch;
    let (ls, le) = window(launch, total);
    if launch.looping && le - ls >= 1.0 {
        return None;
    }
    let start = launch.start_frame.clamp(0.0, total);
    let dur_beats = if launch.warp != SessionWarp::Off {
        (map.beat_at(le) - map.beat_at(start)).max(0.0)
    } else {
        let frames_per_beat = (src_rate / host_rate) * speed / beats_per_frame.max(1e-12);
        ((le - start).max(0.0)) / frames_per_beat.max(1e-12)
    };
    Some(voice.anchor_beat + dur_beats)
}

/// For an in-place legato refresh of the *same* playing clip whose `looping`,
/// `start_frame`, or `loop_window` changed (e.g. toggling Loop off mid-loop or
/// engaging/clearing a playhead loop), compute the new voice-timeline anchor
/// so playback continues seamlessly from the outgoing voice's exact source
/// frame instead of jumping or immediately expiring past `loop_end`.
#[allow(clippy::too_many_arguments)]
fn same_clip_legato_anchor(
    outgoing: &SessionVoice,
    incoming: &SessionLaunch,
    source: &SessionSource,
    shifted_beat: f64,
    beats_per_frame: f64,
    host_rate: f32,
    pitch: f32,
) -> Option<f64> {
    if !incoming.legato || !outgoing.active || incoming.clip != outgoing.launch.clip {
        return None;
    }
    let window_changed = incoming.looping != outgoing.launch.looping
        || incoming.start_frame != outgoing.launch.start_frame
        || incoming.loop_window != outgoing.launch.loop_window;
    if !window_changed {
        return None;
    }
    let pcm = &*source.pcm;
    let total = pcm.frames() as f64;
    if total < 2.0 {
        return None;
    }
    let src_rate = pcm.sample_rate.max(1) as f64;
    let host = host_rate.max(1.0) as f64;
    let old_speed = 2f64.powf(f64::from(outgoing.launch.transpose + pitch) / 12.0);
    let old_map = source.map(&outgoing.launch);
    let (pos_frame, _) = expected_position(
        outgoing,
        &old_map,
        shifted_beat,
        beats_per_frame,
        src_rate,
        host,
        old_speed,
        total,
        false,
    )?;
    let (new_ls, new_le) = window(incoming, total);
    let new_looped = incoming.looping && new_le - new_ls >= 1.0;
    let new_start = if new_looped {
        incoming.start_frame.clamp(new_ls, (new_le - 1.0).max(new_ls))
    } else {
        incoming.start_frame.clamp(0.0, total)
    };
    let target_pos = if new_looped {
        if pos_frame >= new_ls && pos_frame < new_le {
            pos_frame
        } else {
            new_start
        }
    } else {
        pos_frame.clamp(new_start, new_le)
    };
    let new_speed = 2f64.powf(f64::from(incoming.transpose + pitch) / 12.0);
    let new_map = source.map(incoming);
    let elapsed_beats = if incoming.warp != SessionWarp::Off {
        new_map.beat_at(target_pos) - new_map.beat_at(new_start)
    } else {
        let frames_per_beat = (src_rate / host) * new_speed / beats_per_frame.max(1e-12);
        (target_pos - new_start) / frames_per_beat.max(1e-12)
    };
    let elapsed_beats = if new_looped { elapsed_beats } else { elapsed_beats.max(0.0) };
    Some(shifted_beat - elapsed_beats)
}

/// Where the voice reads at `beat`, before any warp engine, and (warped)
/// the beat of `map` it is at: `None` once a clip that does not loop has
/// run past its end (or `total` while fading out across a follow/swap crossfade).
#[allow(clippy::too_many_arguments)]
fn expected_position(
    voice: &SessionVoice,
    map: &WarpMap,
    beat: f64,
    beats_per_frame: f64,
    src_rate: f64,
    host_rate: f64,
    speed: f64,
    total: f64,
    allow_tail: bool,
) -> Option<(f64, f64)> {
    let launch = &voice.launch;
    let (ls, le) = window(launch, total);
    let looped = launch.looping && le - ls >= 1.0;
    let end_limit = if allow_tail { total } else { le };
    // Looped, a song wrap back past the anchor keeps the clip's phase.
    let elapsed_beats = if looped { beat - voice.anchor_beat } else { (beat - voice.anchor_beat).max(0.0) };
    if launch.warp != SessionWarp::Off {
        // Warped, the clip's beats advance with the transport's and the map
        // turns them into frames; a loop wraps in beats.
        let map_beat = if looped {
            let (begin, end) = (map.beat_at(ls), map.beat_at(le));
            let start = map.beat_at(launch.start_frame.clamp(ls, le - 1.0));
            begin + (start - begin + elapsed_beats).rem_euclid(end - begin)
        } else {
            map.beat_at(launch.start_frame.clamp(0.0, total)) + elapsed_beats
        };
        let position = map.frame_at(map_beat);
        return (looped || position < end_limit).then_some((position, map_beat));
    }
    let elapsed = elapsed_beats / beats_per_frame.max(1e-12) * (src_rate / host_rate) * speed;
    let position = if looped {
        let start = launch.start_frame.clamp(ls, le - 1.0);
        ls + (start - ls + elapsed).rem_euclid(le - ls)
    } else {
        launch.start_frame.clamp(0.0, total) + elapsed
    };
    (looped || position < end_limit).then_some((position, 0.0))
}

/// One frame of `voice` at `beat`: `None` when it has ended.
#[allow(clippy::too_many_arguments)]
fn voice_frame(
    voice: &mut SessionVoice,
    complex_engine: &mut ComplexWarp,
    source: &SessionSource,
    beat: f64,
    beats_per_frame: f64,
    host_rate: f32,
    pitch: f32,
    allow_tail: bool,
) -> Option<(f32, f32)> {
    let (pcm, onsets) = (&*source.pcm, &*source.onsets);
    let total = pcm.frames() as f64;
    if total < 2.0 {
        return None;
    }
    let launch = voice.launch;
    let src_rate = pcm.sample_rate.max(1) as f64;
    let host = host_rate.max(1.0) as f64;
    let speed = 2f64.powf(f64::from(launch.transpose + pitch) / 12.0);
    let map = source.map(&launch);
    let (position, map_beat) =
        expected_position(voice, &map, beat, beats_per_frame, src_rate, host, speed, total, allow_tail)?;
    let (ls, le) = window(&launch, total);
    let looping = launch.looping && le - ls >= 1.0;
    let read_end = if allow_tail { total } else { le };
    let live_overlay = source.live_overlay.as_deref();
    let read = |pos: f64| match (live_overlay, looping) {
        (Some(ov), true) => read_looped_stereo_with_overlay(&pcm.samples, ov, pos, ls, le),
        (Some(ov), false) => read_stereo_with_overlay(&pcm.samples, ov, pos),
        (None, true) => read_looped_stereo_at(&pcm.samples, pos, ls, le, false),
        (None, false) => sample_core::read_stereo_at(&pcm.samples, pos),
    };
    let (left, right) = match launch.warp {
        SessionWarp::Off | SessionWarp::Repitch => read(position),
        SessionWarp::Beats => {
            // The tempo of the audio where the voice is (a marker segment's).
            let sample_bpm = map.bpm_at(map_beat, src_rate);
            let live_bpm = (beats_per_frame * host * 60.0).clamp(1.0, 999.0);
            let target_ratio = (live_bpm / sample_bpm).clamp(0.05, 16.0) as f32;
            let src_per_host = src_rate / host;
            let block = BeatsBlock {
                start: if looping { ls } else { 0.0 },
                end: read_end,
                host_sample_rate: host_rate.max(1.0),
                src_per_host: src_per_host as f32,
                target_ratio,
                ratio_coeff: one_pole_coeff(host_rate.max(1.0), RATIO_SMOOTH_SECONDS),
                fill: launch.fill,
                decay: launch.decay,
                region_loop: looping,
            };
            let next_boundary = |after: f64| map.next_segment_boundary(after, src_rate, launch.preserve, onsets);
            let slot = &mut voice.beats;
            let jumped = (beat - slot.last_beat).abs() > 2.5 * beats_per_frame.max(1e-12);
            if !slot.active || jumped || slot.warp.is_stale(&block) || slot.config_tag != source.markers_key {
                slot.warp.reset(position, target_ratio, next_boundary);
                slot.active = true;
                slot.config_tag = source.markers_key;
            } else {
                slot.warp.refresh_grid(next_boundary);
                // Lock the warp's timeline to the beat (no drift); near a
                // loop wrap the warp wraps itself a frame later.
                if (position - slot.warp.timeline).abs() < 0.25 * (le - ls) {
                    slot.warp.timeline = position;
                }
            }
            slot.last_beat = beat;
            let frame = BeatsFrame { read_step: (src_per_host * speed) as f32, timeline_mul: 1.0, scrub_frames: 0.0 };
            let out = slot.warp.tick(&block, &frame, &next_boundary, &read);
            (out.left, out.right)
        }
        SessionWarp::Complex => {
            let ctx = ComplexContext::new(voice, source, &map, map_beat, beats_per_frame, host_rate, speed, allow_tail);
            let src_per_host = src_rate / host;
            let beats_block = BeatsBlock {
                start: ctx.block.start,
                end: read_end,
                host_sample_rate: host_rate.max(1.0),
                src_per_host: src_per_host as f32,
                target_ratio: ctx.block.target_ratio,
                ratio_coeff: ctx.block.ratio_coeff,
                fill: launch.fill,
                decay: launch.decay,
                region_loop: looping,
            };
            let next_boundary = |after: f64| map.next_segment_boundary(after, src_rate, launch.preserve, onsets);
            let bridge = |warp: &mut BeatsWarp, reset: bool| {
                if reset {
                    warp.reset(position, ctx.block.target_ratio, next_boundary);
                } else {
                    warp.refresh_grid(next_boundary);
                    if (position - warp.timeline).abs() < 0.25 * (le - ls) {
                        warp.timeline = position;
                    }
                }
                let frame = BeatsFrame { read_step: (src_per_host * speed) as f32, timeline_mul: 1.0, scrub_frames: 0.0 };
                let out = warp.tick(&beats_block, &frame, &next_boundary, &read);
                (out.left, out.right)
            };
            let meta = &mut voice.complex;
            let jumped = (beat - meta.last_beat).abs() > 2.5 * beats_per_frame.max(1e-12);
            let restart = !meta.active || jumped || meta.config_tag != source.markers_key;
            meta.active = true;
            meta.config_tag = source.markers_key;
            meta.last_beat = beat;
            complex_voice_frame(
                meta,
                complex_engine,
                restart,
                beat,
                beats_per_frame,
                position,
                &ctx.block,
                &|from_beat, delta_host| ctx.source_at(from_beat, delta_host),
                &|pos| ctx.read(pos),
                bridge,
            )
        }
    };
    Some((left * launch.gain, right * launch.gain))
}

/// What a Complex voice reads and how its source maps to the timeline,
/// shared by the playing voice and the armed launch priming ahead.
struct ComplexContext<'a> {
    block: ComplexBlock,
    map: &'a WarpMap<'a>,
    anchor_beat: f64,
    beats_per_frame: f64,
    start_frame: f64,
    window: (f64, f64),
    read_end: f64,
    looping: bool,
    total: f64,
    samples: &'a [f32],
    overlay: Option<&'a SessionLiveOverlay>,
}

impl<'a> ComplexContext<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        voice: &SessionVoice,
        source: &'a SessionSource,
        map: &'a WarpMap<'a>,
        map_beat: f64,
        beats_per_frame: f64,
        host_rate: f32,
        speed: f64,
        allow_tail: bool,
    ) -> Self {
        let launch = &voice.launch;
        let pcm = &*source.pcm;
        let total = pcm.frames() as f64;
        let src_rate = pcm.sample_rate.max(1) as f64;
        let host = host_rate.max(1.0) as f64;
        let (ls, le) = window(launch, total);
        let looping = launch.looping && le - ls >= 1.0;
        let read_end = if allow_tail { total } else { le };
        let sample_bpm = map.bpm_at(map_beat, src_rate);
        let live_bpm = (beats_per_frame * host * 60.0).clamp(1.0, 999.0);
        let target_ratio = (live_bpm / sample_bpm).clamp(0.05, 16.0) as f32;
        let block = ComplexBlock {
            start: if looping { ls } else { 0.0 },
            end: read_end,
            src_sample_rate: src_rate as f32,
            host_sample_rate: host_rate.max(1.0),
            src_per_host: (src_rate / host) as f32,
            target_ratio,
            ratio_coeff: one_pole_coeff(host_rate.max(1.0), RATIO_SMOOTH_SECONDS),
            pitch_ratio: speed as f32,
            region_loop: looping,
        };
        Self {
            block,
            map,
            anchor_beat: voice.anchor_beat,
            beats_per_frame,
            start_frame: launch.start_frame,
            window: (ls, le),
            read_end,
            looping,
            total,
            samples: &pcm.samples,
            overlay: source.live_overlay.as_deref(),
        }
    }

    /// The source frame `delta_host` host frames from `from_beat`.
    fn source_at(&self, from_beat: f64, delta_host: f64) -> f64 {
        let (ls, le) = self.window;
        let elapsed = from_beat + delta_host * self.beats_per_frame - self.anchor_beat;
        let map_beat = if self.looping {
            let (begin, end) = (self.map.beat_at(ls), self.map.beat_at(le));
            let start = self.map.beat_at(self.start_frame.clamp(ls, le - 1.0));
            begin + (start - begin + elapsed).rem_euclid(end - begin)
        } else {
            self.map.beat_at(self.start_frame.clamp(0.0, self.total)) + elapsed
        };
        self.map.frame_at(map_beat)
    }

    fn read(&self, pos: f64) -> (f32, f32) {
        let (ls, le) = self.window;
        match (self.overlay, self.looping) {
            (_, false) if pos < 0.0 || pos >= self.read_end => (0.0, 0.0),
            (Some(overlay), true) => read_looped_stereo_with_overlay(self.samples, overlay, pos, ls, le),
            (Some(overlay), false) => read_stereo_with_overlay(self.samples, overlay, pos),
            (None, true) => read_looped_stereo_at(self.samples, pos, ls, le, false),
            (None, false) => sample_core::read_stereo_at(self.samples, pos),
        }
    }
}

/// Hand the engine [`prime_ahead`] finished to the voice `launch` just
/// fired, so it plays primed from its first frame.
fn adopt_ahead_prime(
    state: &mut SessionState,
    engines: &mut SessionComplexEngines,
    launch: SessionLaunch,
    deadline: f64,
    source: Option<&SessionSource>,
    beat: f64,
    beats_per_frame: f64,
) {
    let ahead = std::mem::take(&mut state.ahead);
    let Some(source) = source else {
        return;
    };
    let shifted = deadline - state.song_shift;
    let primed = !ahead.skipped
        && ahead.key == Some((launch.token, launch.clip, shifted.to_bits(), source.markers_key))
        && engines.next.is_primed();
    if primed && state.voice.active && state.voice.launch.token == launch.token && state.voice.launch.clip == launch.clip {
        std::mem::swap(&mut engines.voice, &mut engines.next);
        let meta = &mut state.voice.complex;
        meta.active = true;
        meta.config_tag = source.markers_key;
        meta.last_beat = beat - state.song_shift - beats_per_frame;
        meta.start = ComplexStart::Engine;
    }
}

/// Slice the armed Complex `launch`'s prime into `engines.next` while it
/// waits for `deadline`, so it fires primed instead of bridging. Starts only
/// with lead enough to finish (a launch on Play's first frame has none).
#[allow(clippy::too_many_arguments)]
fn prime_ahead(
    state: &mut SessionState,
    engines: &mut SessionComplexEngines,
    launch: SessionLaunch,
    deadline: f64,
    source: &SessionSource,
    beat: f64,
    beats_per_frame: f64,
    host_rate: f32,
    pitch: f32,
) {
    // The voice reads on the song-following timeline (see `song_shift`);
    // a wrap while priming changes the key and restarts the prime.
    let shifted = deadline - state.song_shift;
    let key = Some((launch.token, launch.clip, shifted.to_bits(), source.markers_key));
    let fresh = state.ahead.key != key;
    if fresh {
        let lead_frames = (deadline - beat) / beats_per_frame.max(1e-12);
        state.ahead = AheadPrime {
            key,
            skipped: lead_frames < f64::from(COMPLEX_PRIME_STRIDE) * 48.0,
            countdown: 0,
        };
    }
    if state.ahead.skipped {
        return;
    }
    if state.ahead.countdown > 0 {
        state.ahead.countdown -= 1;
        return;
    }
    state.ahead.countdown = COMPLEX_PRIME_STRIDE - 1;
    // The voice as `fire` will start it.
    let anchor_beat = if launch.legato && state.voice.active { state.voice.anchor_beat } else { shifted };
    let voice = SessionVoice { active: true, launch, anchor_beat, ..SessionVoice::default() };
    let pcm = &*source.pcm;
    let (src_rate, total) = (pcm.sample_rate.max(1) as f64, pcm.frames() as f64);
    let host = host_rate.max(1.0) as f64;
    let speed = 2f64.powf(f64::from(launch.transpose + pitch) / 12.0);
    let map = source.map(&launch);
    let Some((position, map_beat)) =
        expected_position(&voice, &map, shifted, beats_per_frame, src_rate, host, speed, total, false)
    else {
        state.ahead.skipped = true;
        return;
    };
    let ctx = ComplexContext::new(&voice, source, &map, map_beat, beats_per_frame, host_rate, speed, false);
    if fresh {
        engines.next.begin_prime(position, &ctx.block);
    }
    let from_deadline = |delta_host: f64| ctx.source_at(shifted, delta_host);
    engines.next.prime_step(1, &ctx.block, &from_deadline, &|pos| ctx.read(pos));
}

/// Mix the track's session voice into a block the arrangement already
/// rendered into `left`/`right` (ducking it while a clip sounds), and
/// report to `status`. `block_start` is the block's first rendered sample.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_session(
    state: &mut SessionState,
    engines: &mut SessionComplexEngines,
    playback: Option<&AudioSessionPlayback>,
    clock: ClockReading,
    song: Option<SongRenderMapping>,
    block_start: u64,
    host_rate: f32,
    pitch: f32,
    status: Option<&SessionStatusCell>,
    left: &mut [f32],
    right: &mut [f32],
) {
    let launch = playback.and_then(|playback| playback.launch);
    let playing = clock.playing && clock.beats_per_frame > 0.0;
    let now = clock.beat_at(block_start);
    if playing {
        if clock.play_serial != state.seen_serial {
            // A fresh Play: the current launch starts on its first frame.
            // If the launch carries a `sync_anchor` for this exact play pass,
            // anchor to that beat so a newly created track joins an
            // already-playing clip in sample-exact phase lock.
            state.seen_serial = clock.play_serial;
            state.song_shift = 0.0;
            state.last_song_beat = None;
            state.voice.active = false;
            state.fading.active = false;
            state.armed = launch
                .filter(|launch| launch.clip != 0)
                .map(|launch| {
                    let deadline = match launch.sync_anchor {
                        Some((serial, anchor)) if serial == clock.play_serial => anchor,
                        _ => now,
                    };
                    (SessionLaunch { legato: false, ..launch }, deadline)
                });
            state.seen_token = launch.map_or(state.seen_token, |launch| launch.token);
        } else if let Some(launch) = launch.filter(|launch| launch.token != state.seen_token) {
            state.seen_token = launch.token;
            let deadline = match launch.sync_anchor {
                Some((serial, anchor)) if serial == clock.play_serial => anchor,
                _ => {
                    let from = launch.issued_beat.map_or(now, |issued| issued.clamp(0.0, now.max(0.0)));
                    launch_deadline(from, true, launch.quantize).max(from)
                }
            };
            state.armed = Some((launch, deadline));
        }
    } else {
        // Stopped: what was armed never fires; what plays ramps out. A
        // launch made now is current for the next Play.
        state.armed = None;
        state.fade_out_voice(DECLICK_FRAMES as f32, engines);
        if let Some(launch) = launch {
            state.seen_token = launch.token;
        }
    }
    let source = |clip: u64| playback.and_then(|playback| playback.source(clip));
    for (offset, (left, right)) in left.iter_mut().zip(right.iter_mut()).enumerate() {
        let (beat, beats_per_frame) = if playing {
            (now + offset as f64 * clock.beats_per_frame, clock.beats_per_frame)
        } else {
            (state.last_beat + state.last_beats_per_frame, state.last_beats_per_frame)
        };
        if playing {
            let song_beat = song.and_then(|song| song.song_beat(block_start + offset as u64, offset));
            state.follow_song(song_beat, beats_per_frame, beat);
        }
        // Where voices read: the render beat, minus the song's net jumps.
        let voice_beat = beat - state.song_shift;
        if let Some((launch, deadline)) = state.armed {
            let due = beat >= deadline - 1e-6 * beats_per_frame;
            if due && (launch.clip == 0 || source(launch.clip).is_some()) {
                state.armed = None;
                let anchor_override = source(launch.clip).and_then(|src| {
                    same_clip_legato_anchor(
                        &state.voice,
                        &launch,
                        src,
                        deadline - state.song_shift,
                        beats_per_frame,
                        host_rate,
                        pitch,
                    )
                });
                state.fire(launch, deadline, anchor_override, engines);
                adopt_ahead_prime(state, engines, launch, deadline, source(launch.clip), beat, beats_per_frame);
            } else if playing && launch.clip != 0 && launch.warp == SessionWarp::Complex {
                if let Some(source) = source(launch.clip) {
                    prime_ahead(state, engines, launch, deadline, source, beat, beats_per_frame, host_rate, pitch);
                }
            }
        } else if playing
            && state.voice.active
            && !state.voice.launch.looping
            && state.voice.launch.follow_clip != 0
            && beats_per_frame > 0.0
        {
            let cur_clip = state.voice.launch.clip;
            let follow_id = state.voice.launch.follow_clip;
            if let (Some(cur_src), Some(follow_template), Some(next_src)) = (
                source(cur_clip),
                playback.and_then(|p| p.follow_launch(follow_id)),
                source(follow_id),
            ) {
                let pcm = &*cur_src.pcm;
                let (src_rate, total) = (pcm.sample_rate.max(1) as f64, pcm.frames() as f64);
                let host = host_rate.max(1.0) as f64;
                let speed = 2f64.powf(f64::from(state.voice.launch.transpose + pitch) / 12.0);
                let map = cur_src.map(&state.voice.launch);
                if let Some(end_beat) =
                    voice_end_beat(&state.voice, &map, beats_per_frame, src_rate, host, speed, total)
                {
                    if end_beat > state.voice.anchor_beat + 1e-6 {
                        let follow_deadline = end_beat + state.song_shift;
                        let follow_launch = SessionLaunch {
                            token: state.applied,
                            legato: false,
                            ..follow_template
                        };
                        if beat >= follow_deadline - 1e-6 * beats_per_frame {
                            state.fire(follow_launch, follow_deadline, None, engines);
                            adopt_ahead_prime(
                                state,
                                engines,
                                follow_launch,
                                follow_deadline,
                                Some(next_src),
                                beat,
                                beats_per_frame,
                            );
                        } else if follow_launch.warp == SessionWarp::Complex {
                            let lead_frames = (follow_deadline - beat) / beats_per_frame.max(1e-12);
                            if lead_frames <= f64::from(COMPLEX_PRIME_STRIDE) * 96.0 {
                                prime_ahead(
                                    state,
                                    engines,
                                    follow_launch,
                                    follow_deadline,
                                    next_src,
                                    beat,
                                    beats_per_frame,
                                    host_rate,
                                    pitch,
                                );
                            }
                        }
                    }
                }
            }
        }
        let (mut out_l, mut out_r) = (0.0, 0.0);
        if state.sounding() && beats_per_frame > 0.0 {
            let t = state.xfade.min(1.0);
            let (gain_in, gain_out) = if t < 1.0 {
                let angle = t * std::f32::consts::FRAC_PI_2;
                (angle.sin(), angle.cos())
            } else {
                (1.0, 0.0)
            };
            if state.voice.active {
                match source(state.voice.launch.clip).and_then(|source| {
                    voice_frame(
                        &mut state.voice,
                        &mut engines.voice,
                        source,
                        voice_beat,
                        beats_per_frame,
                        host_rate,
                        pitch,
                        false,
                    )
                }) {
                    Some((l, r)) => {
                        out_l += l * gain_in;
                        out_r += r * gain_in;
                    }
                    None => state.voice.active = false,
                }
            }
            if state.fading.active {
                if t >= 1.0 {
                    state.fading.active = false;
                } else if let Some((l, r)) = source(state.fading.launch.clip).and_then(|source| {
                    voice_frame(
                        &mut state.fading,
                        &mut engines.fading,
                        source,
                        voice_beat,
                        beats_per_frame,
                        host_rate,
                        pitch,
                        true,
                    )
                }) {
                    out_l += l * gain_out;
                    out_r += r * gain_out;
                }
            }
            state.xfade = (state.xfade + state.xfade_step).min(1.0);
        }
        // The arrangement steps aside while a clip sounds, and comes back
        // when it stops, under the declick ramp.
        let target = if state.voice.active || state.fading.active { 0.0 } else { 1.0 };
        let step = (1.0 / DECLICK_FRAMES) as f32;
        state.duck = if state.duck < target { (state.duck + step).min(target) } else { (state.duck - step).max(target) };
        *left = *left * state.duck + out_l;
        *right = *right * state.duck + out_r;
        state.last_beat = beat;
        state.last_beats_per_frame = beats_per_frame;
    }
    if let Some(status) = status {
        let voice = &state.voice;
        let (position_frame, source_rate, progress) = match source(voice.launch.clip).filter(|_| voice.active) {
            Some(source) => {
                let pcm = &*source.pcm;
                let host = host_rate.max(1.0) as f64;
                let speed = 2f64.powf(f64::from(voice.launch.transpose + pitch) / 12.0);
                let map = source.map(&voice.launch);
                let (beat, bpf) = (state.last_beat - state.song_shift, state.last_beats_per_frame);
                let (src, total) = (pcm.sample_rate.max(1) as f64, pcm.frames() as f64);
                let position = expected_position(voice, &map, beat, bpf, src, host, speed, total, false);
                let progress = clip_progress(voice, &map, beat, bpf, src, host, speed, total);
                (position.map_or(0.0, |(position, _)| position), pcm.sample_rate, progress)
            }
            None => (0.0, 0, ClipProgress::default()),
        };
        status.write(&SessionStatus {
            applied: state.applied,
            armed: state.armed.map_or(0, |(launch, _)| launch.token),
            playing_clip: if voice.active { voice.launch.clip } else { 0 },
            fires: state.fires,
            boundary_beat: state.boundary_beat,
            // Back on the render timeline, so a `sync_anchor` built from it
            // (and capture) lines up with launches.
            anchor_beat: voice.anchor_beat + state.song_shift,
            position_frame,
            source_rate,
            progress,
        });
    }
}

#[cfg(test)]
mod tests;
