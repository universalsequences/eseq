//! Quantized sampler retarget (spores-spec §5.3).
//!
//! `sampler-retarget` swaps what a playing sampler track plays — buffer,
//! start frame and loop region — at the next transport boundary, frame
//! exactly, and retriggers so Beats-warp playback continues from the new
//! start in time with the transport. The main thread makes the buffer
//! resident first (the audio thread never decodes or allocates), then queues
//! a [`SamplerRetargetRequest`] here. The audio callback drains the queue
//! once per block, arms each request at the boundary [`launch_deadline`]
//! picks on the render timeline (the same grid math as quantized scene
//! launches), and fires it as a `GBE_SAMPLER_RETARGET` + NOTE_ON pair at the
//! exact frame the boundary falls on. The sampler hands the outgoing voice
//! to its Beats fade voices (`BeatsWarp::retarget`), reading the old buffer
//! until it has faded, so the swap is a crossfade, not a click.
//!
//! Progress is readable from any thread through per-track atomics:
//! requested, armed (waiting for its boundary) and applied tokens, plus the
//! render-timeline beat the last retarget sounded at.

use crate::quantized_launch::{launch_deadline, LaunchQuantize};
use crate::sequencer::MAX_TRACKS;
use crossbeam_queue::ArrayQueue;
use std::sync::atomic::{AtomicU64, Ordering};

const QUEUE_CAPACITY: usize = 256;

/// Where a retarget lands: now (the next block), the next beat, or the next
/// bar of the render timeline. While the transport is stopped every
/// quantize fires at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RetargetQuantize {
    Now,
    Beat,
    #[default]
    Bar,
}

impl RetargetQuantize {
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().trim_start_matches(':').to_ascii_lowercase().as_str() {
            "now" | "off" | "immediate" => Some(Self::Now),
            "beat" | "1/4" => Some(Self::Beat),
            "bar" | "1 bar" => Some(Self::Bar),
            _ => None,
        }
    }

    pub fn launch_quantize(self) -> LaunchQuantize {
        match self {
            Self::Now => LaunchQuantize::Off,
            Self::Beat => LaunchQuantize::Quarter,
            Self::Bar => LaunchQuantize::Bar,
        }
    }
}

/// One retarget, with the buffer already resident in the graph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SamplerRetargetRequest {
    pub token: u64,
    pub track: usize,
    /// Audiograph buffer id (resident), or negative to keep the current one.
    pub buffer_id: i32,
    pub source_sample_rate: f32,
    /// Source frame the voice starts from.
    pub start_frame: f64,
    /// Loop region as `(start, len)` source frames: the note loops it. `None`
    /// plays the whole buffer with the track's own loop mode.
    pub loop_region: Option<(f64, f64)>,
    /// Beat-grid anchor (first downbeat) in source frames; `None` anchors at
    /// the loop start, else frame 0.
    pub anchor_frame: Option<f64>,
    /// Sample BPM for Beats warp; `None` keeps the track's.
    pub sample_bpm: Option<f32>,
    pub quantize: RetargetQuantize,
    /// Render-timeline beat the request was made at (playing only). The
    /// buffer may take longer to load than the boundary is away: the
    /// request still lands on the boundary it was meant for, by starting
    /// that much further in (see [`SamplerRetargetRequest::caught_up`]), so
    /// stems requested together play together however their loads finish.
    /// `None` arms against the block the request reaches the audio thread in.
    pub issued_beats: Option<f64>,
}

impl SamplerRetargetRequest {
    /// The region the sampler plays, as `(start, end)` source frames.
    pub fn region(&self) -> Option<(f64, f64)> {
        self.loop_region
            .filter(|(_, len)| *len >= 1.0)
            .map(|(start, len)| (start.max(0.0), start.max(0.0) + len))
    }

    /// This request as if it had fired `late_beats` ago: the start moves on
    /// by that many beats of source (at `sample_bpm`), wrapping in the loop
    /// region. Unchanged without a sample BPM to measure beats by.
    pub fn caught_up(&self, late_beats: f64) -> Self {
        let bpm = self.sample_bpm.unwrap_or(0.0) as f64;
        if late_beats <= 0.0 || bpm <= 0.0 || self.source_sample_rate <= 0.0 {
            return *self;
        }
        let mut start = self.start_frame + late_beats * 60.0 / bpm * self.source_sample_rate as f64;
        if let Some((lo, hi)) = self.region() {
            if start >= hi {
                start = lo + (start - lo).rem_euclid(hi - lo);
            }
        }
        Self { start_frame: start, ..*self }
    }

    pub fn anchor(&self) -> f64 {
        self.anchor_frame
            .or_else(|| self.region().map(|(start, _)| start))
            .unwrap_or(0.0)
            .max(0.0)
    }
}

/// A request waiting for its boundary on the audio thread.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArmedRetarget {
    pub request: SamplerRetargetRequest,
    /// Render-timeline beat it fires at.
    pub deadline_beats: f64,
}

#[derive(Default)]
struct TrackStatus {
    requested: AtomicU64,
    armed: AtomicU64,
    applied: AtomicU64,
    applied_beat_bits: AtomicU64,
}

/// What `sampler-retarget-status` reports for one track.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SamplerRetargetStatus {
    /// Newest token queued for the track (0 = never).
    pub requested: u64,
    /// Token armed on the audio thread, waiting for its boundary (0 = none).
    pub armed: u64,
    /// Newest token that has sounded.
    pub applied: u64,
    /// Render-timeline beat the applied retarget sounded at.
    pub applied_beat: f64,
}

impl SamplerRetargetStatus {
    /// Queued or armed but not yet sounded.
    pub fn pending(&self) -> bool {
        self.requested != 0 && self.requested != self.applied
    }
}

/// Main → audio retarget queue plus per-track progress (lives in
/// `SequencerState`).
pub struct SamplerRetargetMailbox {
    queue: ArrayQueue<SamplerRetargetRequest>,
    next_token: AtomicU64,
    status: Box<[TrackStatus]>,
}

impl Default for SamplerRetargetMailbox {
    fn default() -> Self {
        Self {
            queue: ArrayQueue::new(QUEUE_CAPACITY),
            next_token: AtomicU64::new(1),
            status: (0..MAX_TRACKS).map(|_| TrackStatus::default()).collect(),
        }
    }
}

impl SamplerRetargetMailbox {
    /// A fresh token, unique for the process.
    pub fn next_token(&self) -> u64 {
        self.next_token.fetch_add(1, Ordering::Relaxed)
    }

    /// Note that `token` is on its way for `track` (it may still be loading
    /// its buffer), so status reads report it pending before it is queued.
    pub fn note_requested(&self, track: usize, token: u64) {
        if let Some(status) = self.status.get(track) {
            status.requested.store(token, Ordering::Release);
        }
    }

    /// Queue a request whose buffer is resident. False when the track is
    /// out of range or the queue is full.
    pub fn submit(&self, request: SamplerRetargetRequest) -> bool {
        if request.track >= self.status.len() {
            return false;
        }
        self.note_requested(request.track, request.token);
        self.queue.push(request).is_ok()
    }

    /// Audio thread: the next queued request.
    pub fn pop(&self) -> Option<SamplerRetargetRequest> {
        self.queue.pop()
    }

    pub fn status(&self, track: usize) -> SamplerRetargetStatus {
        let Some(status) = self.status.get(track) else {
            return SamplerRetargetStatus::default();
        };
        SamplerRetargetStatus {
            requested: status.requested.load(Ordering::Acquire),
            armed: status.armed.load(Ordering::Acquire),
            applied: status.applied.load(Ordering::Acquire),
            applied_beat: f64::from_bits(status.applied_beat_bits.load(Ordering::Acquire)),
        }
    }

    /// Audio thread: `token` is waiting for its boundary on `track`.
    pub fn mark_armed(&self, track: usize, token: u64) {
        if let Some(status) = self.status.get(track) {
            status.armed.store(token, Ordering::Release);
        }
    }

    /// Audio thread: `token` sounded on `track` at render-timeline `beat`.
    pub fn mark_applied(&self, track: usize, token: u64, beat: f64) {
        if let Some(status) = self.status.get(track) {
            status.applied_beat_bits.store(beat.to_bits(), Ordering::Relaxed);
            status.applied.store(token, Ordering::Release);
            let _ = status
                .armed
                .compare_exchange(token, 0, Ordering::AcqRel, Ordering::Relaxed);
        }
    }

    /// A request that will never sound (track gone, not a sampler): report
    /// it settled so a caller waiting on it does not wait forever.
    pub fn mark_dropped(&self, track: usize, token: u64) {
        if let Some(status) = self.status.get(track) {
            let _ = status
                .armed
                .compare_exchange(token, 0, Ordering::AcqRel, Ordering::Relaxed);
            if status.requested.load(Ordering::Acquire) == token {
                status.applied.store(token, Ordering::Release);
            }
        }
    }
}

/// Arm `request` against the render timeline at `transport_beats` (the
/// block-start beat): the deadline is the next `quantize` boundary after the
/// beat it was issued at while playing (which may already have passed: it
/// then fires at once, caught up), else now.
pub fn arm(request: SamplerRetargetRequest, transport_beats: f64, playing: bool) -> ArmedRetarget {
    let from = match request.issued_beats {
        Some(issued) if playing => issued.clamp(0.0, transport_beats),
        _ => transport_beats,
    };
    ArmedRetarget {
        request,
        deadline_beats: launch_deadline(from, playing, request.quantize.launch_quantize()),
    }
}

/// The frame inside a block of `nframes` starting at `block_start_beats`
/// where `deadline_beats` falls, or `None` when it falls in a later block.
/// A deadline already passed fires at frame 0.
pub fn deadline_frame(
    deadline_beats: f64,
    block_start_beats: f64,
    beats_per_frame: f64,
    nframes: usize,
) -> Option<u32> {
    if nframes == 0 {
        return None;
    }
    let offset = deadline_beats - block_start_beats;
    if offset <= 1.0e-9 || beats_per_frame <= 0.0 {
        return Some(0);
    }
    // The boundary sounds on the first frame at or after it.
    let frame = (offset / beats_per_frame - 1.0e-6).ceil().max(0.0);
    (frame < nframes as f64).then_some(frame as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(quantize: RetargetQuantize) -> SamplerRetargetRequest {
        SamplerRetargetRequest {
            token: 7,
            track: 2,
            buffer_id: 3,
            source_sample_rate: 48_000.0,
            start_frame: 96_000.0,
            loop_region: Some((96_000.0, 192_000.0)),
            anchor_frame: None,
            sample_bpm: None,
            quantize,
            issued_beats: None,
        }
    }

    #[test]
    fn bar_quantize_arms_on_the_next_bar_and_fires_on_its_exact_frame() {
        // 120 BPM at 48 kHz: 24000 frames per beat.
        let beats_per_frame = 120.0 / (48_000.0 * 60.0);
        let armed = arm(request(RetargetQuantize::Bar), 5.3, true);
        assert_eq!(armed.deadline_beats, 8.0);
        // Block starting 100 frames before beat 8.
        let block_start = 8.0 - 100.0 * beats_per_frame;
        assert_eq!(deadline_frame(armed.deadline_beats, block_start, beats_per_frame, 512), Some(100));
        // The block before it does not fire.
        let earlier = block_start - 512.0 * beats_per_frame;
        assert_eq!(deadline_frame(armed.deadline_beats, earlier, beats_per_frame, 512), None);
    }

    #[test]
    fn beat_quantize_and_stopped_transport() {
        assert_eq!(arm(request(RetargetQuantize::Beat), 5.3, true).deadline_beats, 6.0);
        assert_eq!(arm(request(RetargetQuantize::Bar), 5.3, false).deadline_beats, 5.3);
        assert_eq!(arm(request(RetargetQuantize::Now), 5.3, true).deadline_beats, 5.3);
        assert_eq!(deadline_frame(5.3, 5.3, 0.001, 512), Some(0));
    }

    #[test]
    fn a_late_request_keeps_the_boundary_it_was_issued_for_and_catches_up() {
        // Issued at beat 5.3 for the next bar; its buffer loaded by 9.5.
        let late = SamplerRetargetRequest {
            issued_beats: Some(5.3),
            sample_bpm: Some(120.0),
            ..request(RetargetQuantize::Bar)
        };
        let armed = arm(late, 9.5, true);
        assert_eq!(armed.deadline_beats, 8.0);
        assert_eq!(deadline_frame(armed.deadline_beats, 9.5, 0.001, 512), Some(0));
        // 1.5 beats at 120 BPM of a 48 kHz source: 36000 frames further in.
        assert_eq!(late.caught_up(1.5).start_frame, 132_000.0);
        // Past the loop's end it wraps: region 96000..288000.
        assert_eq!(late.caught_up(9.5).start_frame, 132_000.0);
        // :now issued at the frontier lands at once, nothing to catch up.
        let now = SamplerRetargetRequest { issued_beats: Some(9.5), ..request(RetargetQuantize::Now) };
        assert_eq!(arm(now, 9.5, true).deadline_beats, 9.5);
        // Stopped: the issue beat is meaningless.
        assert_eq!(arm(late, 2.0, false).deadline_beats, 2.0);
    }

    #[test]
    fn status_tracks_requested_armed_applied() {
        let mailbox = SamplerRetargetMailbox::default();
        let token = mailbox.next_token();
        let mut req = request(RetargetQuantize::Bar);
        req.token = token;
        assert!(mailbox.submit(req));
        assert!(mailbox.status(2).pending());
        let popped = mailbox.pop().expect("queued");
        mailbox.mark_armed(popped.track, popped.token);
        assert_eq!(mailbox.status(2).armed, token);
        mailbox.mark_applied(2, token, 8.0);
        let status = mailbox.status(2);
        assert!(!status.pending());
        assert_eq!((status.armed, status.applied, status.applied_beat), (0, token, 8.0));
    }

    #[test]
    fn region_and_anchor_defaults() {
        let req = request(RetargetQuantize::Bar);
        assert_eq!(req.region(), Some((96_000.0, 288_000.0)));
        assert_eq!(req.anchor(), 96_000.0);
        let whole = SamplerRetargetRequest { loop_region: None, ..req };
        assert_eq!((whole.region(), whole.anchor()), (None, 0.0));
    }
}
