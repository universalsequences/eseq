//! Slice voices in the region player (docs/audio-slice-events-spec.md).
//!
//! A slice is a short span of one of the track's clips, fired by a sequencer
//! (`seq-emit-slice`) instead of launched from the session grid. The
//! scheduler resolves each one to a [`SliceStart`] stamped with the sample
//! it sounds on; the audio callback hands it to the track's slot in the
//! block that sample falls in, and the node starts a voice on that exact
//! frame. Voices mix on top of the track's regions and session clip, read
//! the clip's resident source unwarped (rate is varispeed), and ramp in and
//! out over their own edge fades, so a cut never clicks.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering, fence};

use crossbeam_queue::ArrayQueue;

use super::session::AudioSessionPlayback;
use super::DECLICK_FRAMES;

/// Maximum active slice voices published per track for UI playhead display.
pub const MAX_REPORTED_SLICE_HEADS: usize = 4;

/// One currently sounding slice voice as reported for waveform/mixer UI.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActiveSliceHead {
    pub clip: u64,
    /// Current source playhead in seconds.
    pub position: f64,
    /// Actual sounding slice span `[start, end]` in source seconds (`start <= end`).
    pub start: f64,
    pub end: f64,
    /// Signed playback rate (`>= 0` forward, `< 0` reverse).
    pub rate: f32,
}

#[derive(Default)]
struct SliceHeadSlot {
    clip: AtomicU64,
    pos_bits: AtomicU64,
    start_bits: AtomicU64,
    end_bits: AtomicU64,
    rate_bits: AtomicU32,
}

/// Lock-free seqlock snapshot of up to [`MAX_REPORTED_SLICE_HEADS`] active
/// slice voices for one track (written on the audio thread, read on UI/App).
#[derive(Default)]
pub struct SliceHeadsCell {
    seq: AtomicU32,
    count: AtomicUsize,
    slots: [SliceHeadSlot; MAX_REPORTED_SLICE_HEADS],
}

impl SliceHeadsCell {
    pub fn write(&self, heads: &[ActiveSliceHead]) {
        let count = heads.len().min(MAX_REPORTED_SLICE_HEADS);
        self.seq.fetch_add(1, Ordering::Release);
        self.count.store(count, Ordering::Relaxed);
        for (slot, head) in self.slots.iter().zip(heads.iter().take(count)) {
            slot.clip.store(head.clip, Ordering::Relaxed);
            slot.pos_bits.store(head.position.to_bits(), Ordering::Relaxed);
            slot.start_bits.store(head.start.to_bits(), Ordering::Relaxed);
            slot.end_bits.store(head.end.to_bits(), Ordering::Relaxed);
            slot.rate_bits.store(head.rate.to_bits(), Ordering::Relaxed);
        }
        self.seq.fetch_add(1, Ordering::Release);
    }

    pub fn read(&self) -> ([ActiveSliceHead; MAX_REPORTED_SLICE_HEADS], usize) {
        let mut out = [ActiveSliceHead::default(); MAX_REPORTED_SLICE_HEADS];
        for _ in 0..8 {
            let s0 = self.seq.load(Ordering::Acquire);
            if s0 & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let count = self.count.load(Ordering::Relaxed).min(MAX_REPORTED_SLICE_HEADS);
            for (dst, slot) in out.iter_mut().take(count).zip(self.slots.iter()) {
                *dst = ActiveSliceHead {
                    clip: slot.clip.load(Ordering::Relaxed),
                    position: f64::from_bits(slot.pos_bits.load(Ordering::Relaxed)),
                    start: f64::from_bits(slot.start_bits.load(Ordering::Relaxed)),
                    end: f64::from_bits(slot.end_bits.load(Ordering::Relaxed)),
                    rate: f32::from_bits(slot.rate_bits.load(Ordering::Relaxed)),
                };
            }
            fence(Ordering::Acquire);
            if self.seq.load(Ordering::Relaxed) == s0 {
                return (out, count);
            }
        }
        (out, 0)
    }
}

/// Slices one track sounds at once. One more releases the oldest.
pub const MAX_SLICE_VOICES: usize = 16;
/// Extra voice slots that only ever hold a released voice's fade-out.
const RELEASE_TAILS: usize = 4;
const VOICE_SLOTS: usize = MAX_SLICE_VOICES + RELEASE_TAILS;
/// Slices the callback can hand one track in one block.
pub const SLICE_QUEUE_CAPACITY: usize = 64;

/// One slice as the audio thread plays it: everything resolved to numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliceStart {
    /// The audio-clock sample its first frame sounds on.
    pub sample_time: u64,
    pub clip: u64,
    /// Source frame the span starts at.
    pub start_frame: f64,
    /// Source frames in the span; 0: up to `limit_frame`.
    pub frames: f64,
    /// Source frame the span may not pass (the clip's end); 0, or past the
    /// source: the source's end. A span that starts at or past it plays
    /// nothing.
    pub limit_frame: f64,
    /// The longest it may sound, in host frames (a `:dur`); 0: use
    /// `max_seconds` if set, else the span.
    pub max_host_frames: u64,
    /// Optional cap in seconds when the caller does not know the host sample
    /// rate (live audition from the UI); ignored when `max_host_frames > 0`.
    pub max_seconds: f32,
    /// True for a one-shot live audition (clicking a chop on the waveform):
    /// plays immediately on the next audio block even when transport is
    /// stopped, and is not cancelled by transport stop.
    pub audition: bool,
    /// Source frames per source-rate frame: 1 is the source's own speed and
    /// pitch whatever the device rate. Negative plays the span backwards,
    /// from its end.
    pub rate: f32,
    /// Linear gain.
    pub gain: f32,
    pub fade_in_seconds: f32,
    pub fade_out_seconds: f32,
    /// Whose clip it is, as that track's slot plus one; 0: the track that
    /// plays it. A pool voice plays other tracks' clips
    /// (docs/voice-pool-spec.md): it reads the source the owner's slot
    /// published instead of holding a copy.
    pub source_slot: u32,
    /// Release everything else sounding on the track as this starts (a
    /// stolen pool voice).
    pub cut: bool,
}

impl Default for SliceStart {
    fn default() -> Self {
        Self {
            sample_time: 0,
            clip: 0,
            start_frame: 0.0,
            frames: 0.0,
            limit_frame: 0.0,
            max_host_frames: 0,
            max_seconds: 0.0,
            audition: false,
            rate: 1.0,
            gain: 1.0,
            fade_in_seconds: DEFAULT_SLICE_FADE_SECONDS,
            fade_out_seconds: DEFAULT_SLICE_FADE_SECONDS,
            source_slot: 0,
            cut: false,
        }
    }
}

/// The edge fade a slice gets when it names none (2 ms).
pub const DEFAULT_SLICE_FADE_SECONDS: f32 = 0.002;

#[derive(Clone, Copy, Default)]
struct SliceVoice {
    active: bool,
    clip: u64,
    /// `SliceStart::source_slot`.
    source_slot: u32,
    /// `SliceStart::cut`, until its first frame.
    cut: bool,
    /// Host frames until its first frame.
    wait: u64,
    /// Source frame the next host frame reads.
    position: f64,
    /// Sounding slice bounds `[start_frame, end_frame]` in source frames.
    start_frame: f64,
    end_frame: f64,
    /// Source sample rate for converting frames to seconds on readout.
    source_rate: u32,
    /// Signed playback rate (`>= 0` forward, `< 0` reverse).
    rate: f32,
    /// Source frames per host frame, signed.
    step: f64,
    /// Host frames sounded, and still to sound.
    age: u64,
    remaining: u64,
    /// Edge fades in host frames.
    fade_in: f32,
    fade_out: f32,
    gain: f32,
    /// Cut short (stolen, or the transport stopped): `release` runs 1..0.
    releasing: bool,
    release: f32,
    /// One-shot live audition: survives transport stop.
    audition: bool,
    /// Start order, for stealing the oldest.
    serial: u64,
}

/// The slice half of the region player's node state (inline, `Copy`).
#[derive(Clone, Copy)]
pub(super) struct SliceState {
    voices: [SliceVoice; VOICE_SLOTS],
    next_serial: u64,
}

impl SliceState {
    pub(super) fn new() -> Self {
        Self { voices: [SliceVoice::default(); VOICE_SLOTS], next_serial: 1 }
    }

    #[cfg(test)]
    fn sounding(&self) -> usize {
        self.voices.iter().filter(|voice| voice.active).count()
    }
}

/// What the node tells the control thread about a track's slices.
#[derive(Default)]
pub struct SliceReport {
    started: AtomicU64,
    dropped: AtomicU64,
    /// The clip of the last slice dropped because its source was not
    /// resident (0: none since the last [`SliceReport::take_missing`]).
    missing: AtomicU64,
    /// Active sounding slice voices as of the end of the last rendered block.
    heads: SliceHeadsCell,
    /// Voices sounding or waiting for their sample after the last block.
    sounding: AtomicU32,
    /// Peak of the slices' output in the last block (f32 bits).
    level: AtomicU32,
}

impl SliceReport {
    /// Slices that started a voice.
    pub fn started(&self) -> u64 {
        self.started.load(Ordering::Relaxed)
    }

    /// Slices that never sounded: no resident source, an empty span, or
    /// already over when they arrived.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// The clip a slice last missed its source for, once.
    pub fn take_missing(&self) -> Option<u64> {
        Some(self.missing.swap(0, Ordering::Relaxed)).filter(|clip| *clip != 0)
    }

    /// Voices sounding or waiting for their sample after the last rendered
    /// block, and the peak the slices reached in it: how the voice pool
    /// tells a finished one-shot from a sounding one, and a quiet one from a
    /// loud one.
    pub fn activity(&self) -> (u32, f32) {
        (self.sounding.load(Ordering::Relaxed), f32::from_bits(self.level.load(Ordering::Relaxed)))
    }

    /// Currently sounding slice voices (newest first).
    pub fn active_heads(&self) -> ([ActiveSliceHead; MAX_REPORTED_SLICE_HEADS], usize) {
        self.heads.read()
    }
}

/// A voice for `start` in a block starting at `block_start`, or `None` when
/// nothing of it can sound.
fn voice_for(start: &SliceStart, total: f64, source_rate: f64, host_rate: f64, block_start: u64) -> Option<SliceVoice> {
    let step = f64::from(start.rate) * source_rate / host_rate.max(1.0);
    if !step.is_finite() || step.abs() < 1e-6 || !(total >= 1.0) {
        return None;
    }
    let lo = start.start_frame.clamp(0.0, total);
    // A slice that starts at or past its clip's end plays nothing: it never
    // runs on into the rest of the source.
    let limit = if start.limit_frame > 0.0 { start.limit_frame.min(total) } else { total };
    let hi = if start.frames > 0.0 { (lo + start.frames).min(limit) } else { limit };
    if !(hi - lo >= 1.0) {
        return None;
    }
    // Forwards it reads `lo, lo + step, …` below `hi`; backwards
    // `hi - 1, hi - 1 - |step|, …` down to `lo` and no further, so a slow
    // reverse never steps out of its span (or below frame 0).
    let span = if step > 0.0 {
        ((hi - lo) / step).ceil() as u64
    } else {
        ((hi - 1.0 - lo) / -step).floor() as u64 + 1
    };
    let max_host_frames = if start.max_host_frames > 0 {
        start.max_host_frames
    } else if start.max_seconds.is_finite() && start.max_seconds > 0.0 {
        (f64::from(start.max_seconds) * host_rate.max(1.0)).round().max(1.0) as u64
    } else {
        0
    };
    let length = if max_host_frames > 0 { span.min(max_host_frames) } else { span };
    // Live audition with sample_time 0 starts immediately on frame 0 of this
    // block. Otherwise a slice handed over late keeps its place on the
    // timeline: it joins where it would have been, under its fade-in.
    let immediate = start.audition && start.sample_time == 0;
    let late = if immediate { 0 } else { block_start.saturating_sub(start.sample_time) };
    if late >= length {
        return None;
    }
    let origin = if step > 0.0 { lo } else { hi - 1.0 };
    let (span_lo, span_hi) = if step > 0.0 {
        (lo, (lo + step * length as f64).min(hi))
    } else {
        (((hi - 1.0) + step * length as f64).max(lo), hi)
    };
    let half = (length - late) as f32 * 0.5;
    let fade = |seconds: f32| (seconds.max(0.0) * host_rate as f32).min(half);
    Some(SliceVoice {
        active: true,
        clip: start.clip,
        source_slot: start.source_slot,
        cut: start.cut,
        wait: if immediate { 0 } else { start.sample_time.saturating_sub(block_start) },
        position: origin + step * late as f64,
        start_frame: span_lo,
        end_frame: span_hi.max(span_lo),
        source_rate: source_rate.round().max(1.0) as u32,
        rate: start.rate,
        step,
        age: 0,
        remaining: length - late,
        fade_in: fade(start.fade_in_seconds),
        fade_out: fade(start.fade_out_seconds),
        gain: if start.gain.is_finite() { start.gain } else { 0.0 },
        releasing: false,
        release: 1.0,
        audition: start.audition,
        serial: 0,
    })
}

/// Linear-interpolated stereo read; silence outside the source.
fn read_stereo(samples: &[f32], position: f64) -> (f32, f32) {
    let total = samples.len() / 2;
    if total == 0 || position < 0.0 {
        return (0.0, 0.0);
    }
    let index = position as usize;
    if index >= total {
        return (0.0, 0.0);
    }
    let next = (index + 1).min(total - 1);
    let frac = (position - index as f64) as f32;
    let (l0, r0) = (samples[index * 2], samples[index * 2 + 1]);
    let (l1, r1) = (samples[next * 2], samples[next * 2 + 1]);
    (l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac)
}

/// Where a new voice goes: a free slot, releasing the oldest voice first
/// when the track already sounds [`MAX_SLICE_VOICES`].
fn claim_slot(state: &mut SliceState) -> usize {
    let held = state.voices.iter().filter(|voice| voice.active && !voice.releasing).count();
    if held >= MAX_SLICE_VOICES {
        if let Some(oldest) =
            state.voices.iter_mut().filter(|voice| voice.active && !voice.releasing).min_by_key(|voice| voice.serial)
        {
            oldest.releasing = true;
        }
    }
    if let Some(free) = state.voices.iter().position(|voice| !voice.active) {
        return free;
    }
    // Every tail slot is still fading: the quietest one gives way.
    let mut quietest = 0;
    for (index, voice) in state.voices.iter().enumerate() {
        let candidate = &state.voices[quietest];
        if voice.releasing && (!candidate.releasing || voice.release < candidate.release) {
            quietest = index;
        }
    }
    quietest
}

/// Start the slices handed over for this block and add every voice to it.
/// `playing` false (the transport stopped) discards what was handed over
/// and ramps out what sounds. `playback(0)` is the track's own session
/// clips, `playback(n)` those of slot `n - 1` (a pool voice playing another
/// track's clip).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_slices<'a>(
    state: &mut SliceState,
    queue: &ArrayQueue<SliceStart>,
    report: &SliceReport,
    playback: impl Fn(u32) -> Option<&'a AudioSessionPlayback>,
    playing: bool,
    block_start: u64,
    host_rate: f32,
    left: &mut [f32],
    right: &mut [f32],
) {
    while let Some(start) = queue.pop() {
        if !playing && !start.audition {
            continue;
        }
        let Some(source) = playback(start.source_slot).and_then(|playback| playback.source(start.clip)) else {
            report.missing.store(start.clip, Ordering::Relaxed);
            report.dropped.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let pcm = &*source.pcm;
        let voice = voice_for(
            &start,
            pcm.frames() as f64,
            f64::from(pcm.sample_rate.max(1)),
            f64::from(host_rate),
            block_start,
        );
        let Some(mut voice) = voice else {
            report.dropped.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        voice.serial = state.next_serial;
        state.next_serial += 1;
        let slot = claim_slot(state);
        state.voices[slot] = voice;
        report.started.fetch_add(1, Ordering::Relaxed);
    }
    let release_step = (1.0 / DECLICK_FRAMES) as f32;
    // A cutting voice (a stolen pool voice's first slice) releases whatever
    // started before it, from the frame it starts on.
    let mut cuts: [(u64, u64); 4] = [(0, 0); 4];
    let mut cut_count = 0;
    for voice in &mut state.voices {
        if voice.active && voice.cut {
            // Its own first frame is in this block: the cut is done after it.
            voice.cut = voice.wait >= left.len() as u64;
            if cut_count < cuts.len() {
                cuts[cut_count] = (voice.serial, voice.wait);
                cut_count += 1;
            }
        }
    }
    let mut sounding = 0u32;
    let mut peak = 0.0f32;
    for voice in &mut state.voices {
        if !voice.active {
            continue;
        }
        // Frames until an older voice is cut (u64::MAX: it is not).
        let mut cut_in = cuts[..cut_count]
            .iter()
            .filter(|(serial, _)| *serial > voice.serial)
            .map(|(_, wait)| *wait)
            .min()
            .unwrap_or(u64::MAX);
        if cut_in != u64::MAX && (voice.wait > cut_in || (voice.wait == cut_in && voice.age == 0)) {
            // It had not started by the cut: it never does.
            voice.active = false;
            continue;
        }
        if !playing && !voice.audition {
            if voice.wait > 0 || voice.age == 0 {
                voice.active = false;
                continue;
            }
            voice.releasing = true;
        }
        let Some(source) = playback(voice.source_slot).and_then(|playback| playback.source(voice.clip)) else {
            voice.active = false;
            continue;
        };
        let samples = &source.pcm.samples[..];
        for (left, right) in left.iter_mut().zip(right.iter_mut()) {
            if cut_in != u64::MAX {
                if cut_in == 0 {
                    voice.releasing = true;
                    cut_in = u64::MAX;
                } else {
                    cut_in -= 1;
                }
            }
            if voice.wait > 0 {
                voice.wait -= 1;
                continue;
            }
            let mut gain = voice.gain;
            if (voice.age as f32) < voice.fade_in {
                gain *= (voice.age as f32 + 1.0) / (voice.fade_in + 1.0);
            }
            if (voice.remaining as f32) <= voice.fade_out {
                gain *= voice.remaining as f32 / (voice.fade_out + 1.0);
            }
            if voice.releasing {
                gain *= voice.release;
                voice.release -= release_step;
            }
            let (l, r) = read_stereo(samples, voice.position);
            let (l, r) = (l * gain, r * gain);
            peak = peak.max(l.abs()).max(r.abs());
            *left += l;
            *right += r;
            voice.position += voice.step;
            voice.age += 1;
            voice.remaining -= 1;
            if voice.remaining == 0 || (voice.releasing && voice.release <= 0.0) {
                voice.active = false;
                break;
            }
        }
        if voice.active {
            sounding += 1;
        }
    }
    report.sounding.store(sounding, Ordering::Relaxed);
    report.level.store(peak.to_bits(), Ordering::Relaxed);
    publish_active_heads(state, report);
}

fn publish_active_heads(state: &SliceState, report: &SliceReport) {
    let mut picked: [(u64, ActiveSliceHead); MAX_REPORTED_SLICE_HEADS] =
        [(0, ActiveSliceHead::default()); MAX_REPORTED_SLICE_HEADS];
    let mut count = 0usize;
    for voice in &state.voices {
        if !voice.active || voice.wait > 0 || voice.releasing || voice.source_rate == 0 {
            continue;
        }
        let inv_rate = 1.0 / f64::from(voice.source_rate);
        let start = (voice.start_frame * inv_rate).max(0.0);
        let end = (voice.end_frame * inv_rate).max(start);
        let position = (voice.position * inv_rate).clamp(start, end);
        let head = ActiveSliceHead {
            clip: voice.clip,
            position,
            start,
            end,
            rate: voice.rate,
        };
        let mut pos = count.min(MAX_REPORTED_SLICE_HEADS);
        if count < MAX_REPORTED_SLICE_HEADS {
            count += 1;
        } else if voice.serial <= picked[MAX_REPORTED_SLICE_HEADS - 1].0 {
            continue;
        } else {
            pos = MAX_REPORTED_SLICE_HEADS - 1;
        }
        while pos > 0 && voice.serial > picked[pos - 1].0 {
            if pos < MAX_REPORTED_SLICE_HEADS {
                picked[pos] = picked[pos - 1];
            }
            pos -= 1;
        }
        picked[pos] = (voice.serial, head);
    }
    let mut heads = [ActiveSliceHead::default(); MAX_REPORTED_SLICE_HEADS];
    for i in 0..count {
        heads[i] = picked[i].1;
    }
    report.heads.write(&heads[..count]);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::audio_track::{SessionSource, SourcePcm};

    const RATE: u32 = 48_000;

    /// A stereo source whose left channel is its frame index (plus 1, so
    /// frame 0 is audible) and whose right channel is its negative.
    fn ramp_playback(clip: u64, frames: usize, sample_rate: u32) -> AudioSessionPlayback {
        let samples: Vec<f32> = (0..frames).flat_map(|frame| [frame as f32 + 1.0, -(frame as f32 + 1.0)]).collect();
        AudioSessionPlayback {
            launch: None,
            sources: vec![SessionSource {
                clip,
                pcm: Arc::new(SourcePcm { samples: samples.into_boxed_slice(), sample_rate }),
                onsets: Arc::from([]),
                markers: Arc::from([]),
                markers_key: 0,
                edit_rev: 0,
                live_overlay: None,
            }],
            follow_clips: Vec::new(),
        }
    }

    struct Player {
        state: SliceState,
        queue: ArrayQueue<SliceStart>,
        report: SliceReport,
        playback: AudioSessionPlayback,
        /// Other slots' session clips, by slot.
        others: Vec<AudioSessionPlayback>,
        rendered: u64,
        left: Vec<f32>,
        right: Vec<f32>,
    }

    impl Player {
        fn new(playback: AudioSessionPlayback) -> Self {
            Self {
                state: SliceState::new(),
                queue: ArrayQueue::new(SLICE_QUEUE_CAPACITY),
                report: SliceReport::default(),
                playback,
                others: Vec::new(),
                rendered: 0,
                left: Vec::new(),
                right: Vec::new(),
            }
        }

        /// Render `frames` in blocks of `block`, handing each slice over in
        /// the block its sample falls in, as the callback does.
        fn render(&mut self, slices: &[SliceStart], frames: usize, block: usize, playing: bool) {
            let end = self.rendered + frames as u64;
            while self.rendered < end {
                let len = block.min((end - self.rendered) as usize);
                let range = self.rendered..self.rendered + len as u64;
                for slice in slices.iter().filter(|slice| range.contains(&slice.sample_time)) {
                    self.queue.push(*slice).unwrap();
                }
                let (mut left, mut right) = (vec![0.0; len], vec![0.0; len]);
                render_slices(
                    &mut self.state,
                    &self.queue,
                    &self.report,
                    |slot| match slot {
                        0 => Some(&self.playback),
                        slot => self.others.get(slot as usize - 1),
                    },
                    playing,
                    self.rendered,
                    RATE as f32,
                    &mut left,
                    &mut right,
                );
                self.left.extend(left);
                self.right.extend(right);
                self.rendered += len as u64;
            }
        }
    }

    fn hard(sample_time: u64, start_frame: f64, frames: f64) -> SliceStart {
        SliceStart {
            sample_time,
            clip: 7,
            start_frame,
            frames,
            fade_in_seconds: 0.0,
            fade_out_seconds: 0.0,
            ..SliceStart::default()
        }
    }

    #[test]
    fn a_slice_starts_on_its_sample_and_plays_exactly_its_span_at_any_block_size() {
        // 0.3 s of source from frame 1000, fired mid-block at sample 777.
        let slice = hard(777, 1000.0, 14_400.0);
        let mut reference: Option<Vec<f32>> = None;
        for block in [1, 64, 256, 480, 4096] {
            let mut player = Player::new(ramp_playback(7, RATE as usize, RATE));
            player.render(&[slice], 20_000, block, true);
            assert!(player.left[..777].iter().all(|sample| *sample == 0.0), "block {block}: silent before its sample");
            assert_eq!(player.left[777], 1001.0, "block {block}: first frame");
            assert_eq!(player.right[777], -1001.0, "block {block}: right channel");
            assert_eq!(player.left[777 + 14_399], 15_400.0, "block {block}: last frame");
            assert!(player.left[777 + 14_400..].iter().all(|sample| *sample == 0.0), "block {block}: silent after");
            assert_eq!((player.report.started(), player.report.dropped()), (1, 0));
            assert_eq!(player.state.sounding(), 0);
            match &reference {
                Some(reference) => assert_eq!(&player.left, reference, "block {block}: same audio"),
                None => reference = Some(player.left.clone()),
            }
        }
    }

    #[test]
    fn edge_fades_ramp_both_ends_and_shrink_to_fit_a_short_slice() {
        let constant = |frames: usize| AudioSessionPlayback {
            sources: vec![SessionSource {
                pcm: Arc::new(SourcePcm { samples: vec![1.0; frames * 2].into_boxed_slice(), sample_rate: RATE }),
                ..ramp_playback(7, 1, RATE).sources.remove(0)
            }],
            launch: None,
            follow_clips: Vec::new(),
        };
        // 1 ms fades (48 frames) on a 480-frame slice.
        let mut player = Player::new(constant(RATE as usize));
        let slice = SliceStart { fade_in_seconds: 0.001, fade_out_seconds: 0.001, ..hard(0, 0.0, 480.0) };
        player.render(&[slice], 600, 128, true);
        let out = &player.left;
        assert!(out[0] > 0.0 && out[0] < 0.05, "starts near silence: {}", out[0]);
        assert!(out[..48].windows(2).all(|pair| pair[1] > pair[0]), "rises");
        assert!(out[49..432].iter().all(|sample| *sample == 1.0), "full level between the fades");
        assert!(out[432..480].windows(2).all(|pair| pair[1] < pair[0]), "falls");
        assert!(out[479] > 0.0 && out[479] < 0.05, "ends near silence: {}", out[479]);
        assert_eq!(out[480], 0.0);

        // A fade longer than the slice takes half of it each side.
        let mut player = Player::new(constant(RATE as usize));
        let slice = SliceStart { fade_in_seconds: 1.0, fade_out_seconds: 1.0, ..hard(0, 0.0, 100.0) };
        player.render(&[slice], 200, 64, true);
        let peak = player.left.iter().copied().fold(0.0, f32::max);
        assert!(peak > 0.9 && peak <= 1.0, "peak {peak}");
        assert!(player.left[0] < 0.05 && player.left[99] < 0.05);
    }

    #[test]
    fn rate_repitches_reverses_and_follows_the_source_rate() {
        // Twice the speed: every other frame, half as long.
        let mut player = Player::new(ramp_playback(7, RATE as usize, RATE));
        player.render(&[SliceStart { rate: 2.0, ..hard(0, 100.0, 1000.0) }], 1000, 256, true);
        assert_eq!(player.left[..3], [101.0, 103.0, 105.0]);
        assert_eq!(player.left[499], 1099.0);
        assert_eq!(player.left[500], 0.0);

        // Backwards: the same span from its end.
        let mut player = Player::new(ramp_playback(7, RATE as usize, RATE));
        player.render(&[SliceStart { rate: -1.0, ..hard(0, 100.0, 1000.0) }], 1100, 256, true);
        assert_eq!(player.left[..2], [1100.0, 1099.0]);
        assert_eq!(player.left[999], 101.0);
        assert_eq!(player.left[1000], 0.0);

        // A 24 kHz source on a 48 kHz device plays at its own pitch: each
        // source frame lasts two host frames.
        let mut player = Player::new(ramp_playback(7, 24_000, 24_000));
        player.render(&[hard(0, 0.0, 100.0)], 300, 256, true);
        assert_eq!(player.left[..3], [1.0, 1.5, 2.0]);
        assert!(player.left[199] > 0.0);
        assert_eq!(player.left[200], 0.0);
    }

    #[test]
    fn a_duration_caps_the_span_and_the_clip_limit_bounds_it() {
        let mut player = Player::new(ramp_playback(7, RATE as usize, RATE));
        let capped = SliceStart { max_host_frames: 300, ..hard(0, 0.0, 1000.0) };
        // No length: up to the clip's end at frame 2500.
        let to_limit = SliceStart { limit_frame: 2500.0, ..hard(1000, 2000.0, 0.0) };
        player.render(&[capped, to_limit], 2000, 256, true);
        assert_eq!((player.left[299], player.left[300]), (300.0, 0.0));
        assert_eq!((player.left[1000], player.left[1499], player.left[1500]), (2001.0, 2500.0, 0.0));

        // Starting at or past the clip's end plays nothing, with or without
        // a length: the rest of the source is not the clip's.
        let mut player = Player::new(ramp_playback(7, RATE as usize, RATE));
        let at_end = SliceStart { limit_frame: 2500.0, ..hard(0, 2500.0, 0.0) };
        let past_end = SliceStart { limit_frame: 2500.0, ..hard(0, 3000.0, 400.0) };
        player.render(&[at_end, past_end], 600, 256, true);
        assert!(player.left.iter().all(|sample| *sample == 0.0), "nothing past the clip's end");
        assert_eq!(player.report.started(), 0);
    }

    #[test]
    fn a_slow_reverse_stays_inside_its_span() {
        // Half speed backwards over frames 0..100: 100, 99.5, … down to
        // frame 0 (value 1) and never below it.
        let mut player = Player::new(ramp_playback(7, RATE as usize, RATE));
        player.render(&[SliceStart { rate: -0.5, ..hard(0, 0.0, 100.0) }], 300, 256, true);
        assert_eq!(player.left[..3], [100.0, 99.5, 99.0]);
        assert_eq!((player.left[198], player.left[199]), (1.0, 0.0));
        // Inside the source it stops at its own start, not a frame before.
        let mut player = Player::new(ramp_playback(7, RATE as usize, RATE));
        player.render(&[SliceStart { rate: -0.5, ..hard(0, 100.0, 100.0) }], 300, 256, true);
        assert_eq!((player.left[198], player.left[199]), (101.0, 0.0));
    }

    #[test]
    fn overlapping_slices_mix_and_a_seventeenth_releases_the_oldest() {
        let mut player = Player::new(ramp_playback(7, RATE as usize, RATE));
        player.render(&[hard(0, 0.0, 1000.0), hard(10, 5000.0, 1000.0)], 1100, 256, true);
        assert_eq!(player.left[10], 11.0 + 5001.0, "two voices sum");

        let mut player = Player::new(ramp_playback(7, RATE as usize, RATE));
        let slices: Vec<SliceStart> =
            (0..=MAX_SLICE_VOICES as u64).map(|index| hard(index * 10, 0.0, 40_000.0)).collect();
        player.render(&slices, 1000, 256, true);
        assert_eq!(player.report.started(), MAX_SLICE_VOICES as u64 + 1);
        assert_eq!(player.state.sounding(), MAX_SLICE_VOICES, "the oldest faded out");
    }

    #[test]
    fn a_missing_source_is_reported_and_a_stop_ramps_voices_out() {
        let mut player = Player::new(ramp_playback(7, RATE as usize, RATE));
        player.render(&[SliceStart { clip: 99, ..hard(0, 0.0, 100.0) }], 256, 256, true);
        assert_eq!((player.report.started(), player.report.dropped()), (0, 1));
        assert_eq!(player.report.take_missing(), Some(99));
        assert_eq!(player.report.take_missing(), None);

        let slice = hard(256, 0.0, 40_000.0);
        player.render(&[slice], 512, 256, true);
        assert_eq!(player.state.sounding(), 1);
        // Stopped: it fades over the declick ramp, and a slice handed over
        // now never starts.
        player.render(&[hard(1000, 0.0, 100.0)], 512, 256, false);
        assert_eq!(player.state.sounding(), 0);
        let tail = &player.left[768..];
        assert!(tail[0] > 0.0, "still sounding into the ramp");
        assert!(tail[DECLICK_FRAMES as usize + 1..].iter().all(|sample| *sample == 0.0), "silent after the ramp");
        assert_eq!(player.report.started(), 1);
    }

    #[test]
    fn a_voice_plays_another_slots_clip_and_reports_its_activity() {
        // The track holds no clip of its own: clip 7 is slot 2's.
        let mut player = Player::new(AudioSessionPlayback::default());
        player.others = vec![
            AudioSessionPlayback::default(),
            AudioSessionPlayback::default(),
            ramp_playback(7, RATE as usize, RATE),
        ];
        let foreign = SliceStart { source_slot: 3, gain: 0.5, ..hard(100, 1000.0, 400.0) };
        player.render(&[foreign], 256, 256, true);
        assert_eq!(player.left[100], 500.5);
        assert_eq!(player.report.started(), 1);
        let (sounding, level) = player.report.activity();
        assert_eq!(sounding, 1);
        assert_eq!(level, 0.5 * 1156.0, "the block's peak: frame 1155 at half gain");
        player.render(&[], 512, 256, true);
        assert_eq!(player.left[499], 0.5 * 1400.0);
        assert_eq!(player.left[500], 0.0);
        assert_eq!(player.report.activity(), (0, 0.0), "over: the voice pool may hand the track on");

        // Without the owner's slot the clip is missing, and says so.
        player.others.truncate(2);
        player.render(&[SliceStart { sample_time: 800, ..foreign }], 256, 256, true);
        assert_eq!(player.report.take_missing(), Some(7));
        // A slot that does not exist is no source either.
        player.render(&[SliceStart { sample_time: 1100, source_slot: 9, ..foreign }], 256, 256, true);
        assert_eq!(player.report.dropped(), 2);
    }

    #[test]
    fn a_cutting_slice_releases_what_sounds_from_its_own_first_frame() {
        let constant = AudioSessionPlayback {
            sources: vec![SessionSource {
                pcm: Arc::new(SourcePcm { samples: vec![1.0; RATE as usize * 2].into_boxed_slice(), sample_rate: RATE }),
                ..ramp_playback(7, 1, RATE).sources.remove(0)
            }],
            launch: None,
            follow_clips: Vec::new(),
        };
        let mut player = Player::new(constant);
        let long = hard(0, 0.0, 40_000.0);
        // A stolen voice's first slice, mid-block, at a quarter of the level.
        let thief = SliceStart { cut: true, gain: 0.25, ..hard(1000, 0.0, 20_000.0) };
        // Scheduled before the steal for a later sample: it never starts.
        let orphan = hard(1000, 0.0, 30_000.0);
        player.render(&[long, orphan, thief], 4096, 256, true);
        let out = &player.left;
        assert!(out[..1000].iter().all(|sample| *sample == 1.0), "untouched until the cut");
        let ramp = DECLICK_FRAMES as usize;
        assert!(out[1000] > 1.0 && out[1000] <= 1.25, "the old voice ramps out under the new: {}", out[1000]);
        assert!(out[1000..1000 + ramp].windows(2).all(|pair| pair[1] <= pair[0]), "falls");
        assert!(out[1000 + ramp + 2..].iter().all(|sample| *sample == 0.25), "only the new slice remains");
        assert_eq!(player.state.sounding(), 1);
        // A later slice of the same chop adds to it: nothing is cut twice.
        player.render(&[hard(5000, 0.0, 100.0)], 2048, 256, true);
        assert_eq!(player.left[5050], 1.25);
        assert_eq!(player.left[5200], 0.25);
    }

    #[test]
    fn a_block_aligned_cutting_slice_still_ramps_out_sounding_voices() {
        let constant = AudioSessionPlayback {
            sources: vec![SessionSource {
                pcm: Arc::new(SourcePcm { samples: vec![1.0; RATE as usize * 2].into_boxed_slice(), sample_rate: RATE }),
                ..ramp_playback(7, 1, RATE).sources.remove(0)
            }],
            launch: None,
            follow_clips: Vec::new(),
        };
        let mut player = Player::new(constant);
        let long = hard(0, 0.0, 40_000.0);
        // Frame 0 of block 4 (1024 % 256 == 0): cut_in == 0 for both the
        // already-sounding voice (age > 0, wait == 0) and the unstarted
        // orphan (age == 0, wait == 0).
        let orphan = hard(1024, 0.0, 30_000.0);
        let thief = SliceStart { cut: true, gain: 0.25, ..hard(1024, 0.0, 20_000.0) };
        player.render(&[long, orphan, thief], 4096, 256, true);
        let out = &player.left;
        assert!(out[..1024].iter().all(|sample| *sample == 1.0), "untouched until the cut");
        let ramp = DECLICK_FRAMES as usize;
        assert!(
            out[1024] > 1.0 && out[1024] <= 1.25,
            "the sounding voice must ramp out under the cut instead of hard-clicking: {}",
            out[1024]
        );
        assert!(out[1024..1024 + ramp].windows(2).all(|pair| pair[1] <= pair[0]), "falls");
        assert!(out[1024 + ramp + 2..].iter().all(|sample| *sample == 0.25), "only the new slice remains");
        assert_eq!(player.state.sounding(), 1);
    }

    #[test]
    fn a_slice_handed_over_late_joins_where_it_would_have_been() {
        let mut player = Player::new(ramp_playback(7, RATE as usize, RATE));
        player.rendered = 500;
        player.queue.push(hard(400, 0.0, 1000.0)).unwrap();
        player.render(&[], 1000, 256, true);
        // 100 frames late: it reads frame 100 first and still ends at 1400.
        assert_eq!(player.left[0], 101.0);
        assert_eq!((player.left[899], player.left[900]), (1000.0, 0.0));
        // Entirely in the past: dropped.
        player.queue.push(hard(0, 0.0, 100.0)).unwrap();
        player.render(&[], 256, 256, true);
        assert_eq!(player.report.dropped(), 1);
    }

    #[test]
    fn audition_slices_play_immediately_when_stopped_and_cap_by_seconds() {
        let mut player = Player::new(ramp_playback(7, RATE as usize, RATE));
        player.rendered = 10_000;
        let audition = SliceStart {
            sample_time: 0,
            audition: true,
            max_seconds: 0.01, // 480 frames at 48 kHz
            ..hard(0, 200.0, 5_000.0)
        };
        player.queue.push(audition).unwrap();
        player.render(&[], 600, 256, false);
        assert_eq!(player.report.started(), 1);
        assert_eq!(player.left[0], 201.0);
        assert_eq!(player.left[479], 680.0);
        assert_eq!(player.left[480], 0.0);
    }

    #[test]
    fn slice_report_publishes_active_heads_for_forward_and_reverse_and_clears_on_stop() {
        let mut player = Player::new(ramp_playback(7, RATE as usize * 2, RATE));
        // Forward slice starting at 0.25s, 0.5s long, plus a newer reverse slice at 1.0s..1.5s.
        let fwd = hard(0, 12_000.0, 24_000.0);
        let rev = SliceStart { rate: -1.0, ..hard(0, 48_000.0, 24_000.0) };
        player.render(&[fwd, rev], 4_800, 256, true);
        let (heads, count) = player.report.active_heads();
        assert_eq!(count, 2, "both voices active");
        // Newest voice first (rev, then fwd).
        assert_eq!(heads[0].clip, 7);
        assert!(heads[0].rate < 0.0, "reverse slice rate negative: {:?}", heads[0]);
        assert!((heads[0].start - 1.0).abs() < 1e-3 && (heads[0].end - 1.5).abs() < 1e-3, "{:?}", heads[0]);
        assert!((heads[0].position - 1.4).abs() < 1e-3, "reverse moved 0.1s back from 1.5s: {:?}", heads[0]);
        assert_eq!(heads[1].clip, 7);
        assert!(heads[1].rate > 0.0, "forward slice rate positive: {:?}", heads[1]);
        assert!((heads[1].start - 0.25).abs() < 1e-3 && (heads[1].end - 0.75).abs() < 1e-3, "{:?}", heads[1]);
        assert!((heads[1].position - 0.35).abs() < 1e-3, "forward moved 0.1s ahead of 0.25s: {:?}", heads[1]);

        // Stopping transport clears active slice heads at once.
        player.render(&[], 512, 256, false);
        let (_, count_stopped) = player.report.active_heads();
        assert_eq!(count_stopped, 0, "stopped transport clears active slice heads");
    }
}
