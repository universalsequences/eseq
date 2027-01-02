//! Non-destructive audio clip waveform sculpting evaluator
//! (`docs/audio-clip-sculpting-spec.md` §5).
//!
//! Evaluates a clip's ordered [`ClipEdit`] stack off the audio thread into a
//! cached [`SourcePcm`], reusing the live session player's [`WarpMap`] and
//! [`BeatsWarp`] engine for folded warp passes.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::audio_track::{SessionLiveOverlay, SourcePcm};
use crate::instruments::beats_warp::{one_pole_coeff, BeatsBlock, BeatsFrame, BeatsWarp, RATIO_SMOOTH_SECONDS};
use crate::instruments::complex_warp::{ComplexBlock, ComplexWarp};
use crate::instruments::sample_core;
use crate::instruments::warp_map::{markers_key, WarpMap};
use crate::sequencer::{
    crossfade_gains, fade_shape, AudioClip, AudioClipId, ClipEdit, ClipEditOp, EdgeMode, EditPos, EditRange,
    FadeDirection, RegionWarp, SliceWarpMode, WarpMode,
};

/// Maximum duration (seconds) rendered in full when auto-folding a `Warp` op.
/// Longer stems (e.g., multi-minute Spores stems) are windowed around the
/// clip's active loop/start span with ±[`FOLD_LONG_MARGIN_BEATS`] beats margin.
pub const MAX_FULL_FOLD_SECONDS: f64 = 60.0;
const FOLD_LONG_MARGIN_BEATS: f64 = 32.0;

/// Maximum radius (ms) searched when snapping a boundary to a zero-crossing.
const ZERO_CROSS_RADIUS_MS: f64 = 5.0;

/// Transient staged Paste-Mix preview (not yet committed into `clip.edits`).
#[derive(Clone)]
pub struct StagedStamp {
    pub track: crate::sequencer::TrackId,
    pub clip: AudioClipId,
    /// When `Some(edit_id)`, editing an existing `PasteMix` / `PasteOverwrite`
    /// op in place from the `Edits` drawer; when `None`, appending a new op.
    pub editing_id: Option<u64>,
    /// True for `PasteOverwrite`, false for `PasteMix`.
    pub overwrite: bool,
    pub at: EditPos,
    /// Temporary or stored PCM of the slice being stamped.
    pub slice_pcm: Arc<SourcePcm>,
    /// Persisted sample-store reference if already stored (else persisted on commit).
    pub slice_source: Option<String>,
    pub label: String,
    pub gain_db: f32,
    pub pan: f32,
    pub transpose: f32,
    pub reversed: bool,
    pub fade_in_ms: f32,
    pub fade_out_ms: f32,
    /// When `Some`, this stamp is a "Lift Selection": silence this original
    /// range underneath before mix-pasting the lifted audio at `at`.
    pub cut_range: Option<(EditRange, EdgeMode)>,
    /// Normalized trim bounds `[trim_start, trim_end)` in `0.0..=1.0`.
    pub trim_start: f32,
    pub trim_end: f32,
    /// Per-slice warp mode, independent of the host clip's warp.
    pub warp_mode: SliceWarpMode,
    /// Native BPM of the slice when `warp_mode != Off`.
    pub slice_bpm: Option<f32>,
    /// Detected onsets of `slice_pcm` (for crisp `SliceWarpMode::Beats` transient slicing).
    pub slice_onsets: Arc<[u32]>,
}

/// Untrimmed playback duration (seconds) of `slice` on a canvas running at
/// `canvas_bpm` with per-slice `warp_mode`, `slice_bpm`, and `transpose`.
pub fn effective_slice_duration_seconds(
    slice: &SourcePcm,
    canvas_bpm: f64,
    warp_mode: SliceWarpMode,
    slice_bpm: Option<f32>,
    transpose: f32,
) -> f64 {
    let rate = f64::from(slice.sample_rate.max(1));
    let raw_sec = slice.frames() as f64 / rate;
    let pitch_speed = 2f64.powf(f64::from(transpose.clamp(-48.0, 48.0)) / 12.0);
    let canvas_bpm = canvas_bpm.clamp(20.0, 400.0);
    match warp_mode {
        SliceWarpMode::Off => raw_sec / pitch_speed,
        SliceWarpMode::Beats | SliceWarpMode::Complex | SliceWarpMode::ComplexPro => {
            let src_bpm = slice_bpm.map_or(canvas_bpm, f64::from).clamp(20.0, 400.0);
            raw_sec * (src_bpm / canvas_bpm)
        }
        SliceWarpMode::Repitch => {
            let src_bpm = slice_bpm.map_or(canvas_bpm, f64::from).clamp(20.0, 400.0);
            (raw_sec * (src_bpm / canvas_bpm)) / pitch_speed
        }
    }
}

impl StagedStamp {
    /// Untrimmed duration of this stamp (with per-slice warp and `transpose`) in seconds.
    pub fn full_duration_seconds(&self, canvas_bpm: f64) -> f64 {
        effective_slice_duration_seconds(
            &self.slice_pcm,
            canvas_bpm,
            self.warp_mode,
            self.slice_bpm,
            self.transpose,
        )
    }

    /// Trimmed duration of this stamp on a canvas (in seconds).
    pub fn duration_seconds(&self, canvas_bpm: f64) -> f64 {
        let span = (f64::from(self.trim_end) - f64::from(self.trim_start)).clamp(1e-4, 1.0);
        self.full_duration_seconds(canvas_bpm) * span
    }

    /// Build the equivalent [`ClipEditOp`] for preview evaluation (using
    /// `slice_source` placeholder when not yet written to disk).
    pub fn as_op(&self, source_ref: String) -> ClipEditOp {
        if self.overwrite {
            ClipEditOp::PasteOverwrite {
                at: self.at,
                slice_source: source_ref,
                label: self.label.clone(),
                gain_db: self.gain_db,
                pan: self.pan,
                transpose: self.transpose,
                reversed: self.reversed,
                edge: EdgeMode::MicroFade,
                xfade_ms: self.fade_in_ms.max(self.fade_out_ms),
                trim_start: self.trim_start,
                trim_end: self.trim_end,
                warp_mode: self.warp_mode,
                slice_bpm: self.slice_bpm,
            }
        } else {
            ClipEditOp::PasteMix {
                at: self.at,
                slice_source: source_ref,
                label: self.label.clone(),
                gain_db: self.gain_db,
                pan: self.pan,
                transpose: self.transpose,
                reversed: self.reversed,
                fade_in_ms: self.fade_in_ms,
                fade_out_ms: self.fade_out_ms,
                cut_range: self.cut_range.map(|(r, _)| r),
                cut_edge: self.cut_range.map(|(_, e)| e),
                trim_start: self.trim_start,
                trim_end: self.trim_end,
                warp_mode: self.warp_mode,
                slice_bpm: self.slice_bpm,
            }
        }
    }
}

/// Whether `warp` is acoustically transparent at `project_bpm`, meaning it
/// does not alter audio samples and does not need to fold into `clip.edits`
/// before applying a waveform sculpting op.
///
/// Note: `anchor_frame` shifts only the visual bar-1 grid origin and does not
/// stretch or gate audio when ratio == 1 and decay == 0, so a non-zero anchor
/// alone stays identity.
pub fn is_identity_warp(warp: &RegionWarp, project_bpm: f64) -> bool {
    if !warp.enabled {
        return true;
    }
    if !warp.markers.is_empty() {
        return false;
    }
    let effective_bpm = warp.effective_sample_bpm(project_bpm);
    if (effective_bpm - project_bpm).abs() > 1e-3 {
        return false;
    }
    if warp.mode == WarpMode::Beats && warp.decay > 1e-3 {
        return false;
    }
    true
}

/// Compute the source-frame crop bounds `(crop_start, crop_end)` when folding
/// `warp` on a clip whose source has `total_frames` frames at `src_rate` Hz.
/// `focus_frames` expands the crop window to include an edit range or paste
/// target outside the current loop window.
/// Returns `(0, 0)` to mean "render full source".
pub fn compute_fold_crop(
    clip: &AudioClip,
    total_frames: u64,
    src_rate: u32,
    project_bpm: f64,
    focus_frames: Option<(u64, u64)>,
) -> (u64, u64) {
    let rate = f64::from(src_rate.max(1));
    let effective_bpm = clip.warp.effective_sample_bpm(project_bpm);
    let map = WarpMap::new(&clip.warp.markers, clip.warp.anchor_frame as f64, effective_bpm, rate);
    let total_beats = (map.beat_at(total_frames as f64) - map.beat_at(0.0)).max(0.0);
    let rendered_seconds = total_beats * 60.0 / project_bpm.clamp(20.0, 400.0);
    if rendered_seconds <= MAX_FULL_FOLD_SECONDS {
        return (0, 0);
    }
    let loop_end = if clip.loop_end == 0 { total_frames } else { clip.loop_end.min(total_frames) };
    let mut active_start = clip.start_frame.min(clip.loop_start).min(total_frames);
    let mut active_end = loop_end.max(clip.start_frame).min(total_frames);
    if let Some((f_lo, f_hi)) = focus_frames {
        active_start = active_start.min(f_lo.min(total_frames));
        active_end = active_end.max(f_hi.min(total_frames));
    }
    let start_beat = map.beat_at(active_start as f64) - FOLD_LONG_MARGIN_BEATS;
    let end_beat = map.beat_at(active_end as f64) + FOLD_LONG_MARGIN_BEATS;
    let crop_start = map.frame_at(start_beat).floor().clamp(0.0, total_frames as f64) as u64;
    let crop_end = map.frame_at(end_beat).ceil().clamp((crop_start + 1).min(total_frames) as f64, total_frames as f64) as u64;
    (crop_start, crop_end)
}

/// Remap a pre-fold source frame into the uniform-tempo rendered buffer
/// produced by folding `warp` at `render_bpm` with `(crop_start, crop_end)`.
pub fn remap_frame_after_warp(
    old_frame: u64,
    warp: &RegionWarp,
    src_rate: u32,
    render_bpm: f64,
    crop_start_frame: u64,
) -> u64 {
    let rate = f64::from(src_rate.max(1));
    let effective_bpm = warp.effective_sample_bpm(render_bpm);
    let map = WarpMap::new(&warp.markers, warp.anchor_frame as f64, effective_bpm, rate);
    let start_beat = map.beat_at(crop_start_frame as f64);
    let beat = map.beat_at(old_frame as f64);
    let out_fpb = 60.0 / render_bpm.clamp(20.0, 400.0) * rate;
    ((beat - start_beat) * out_fpb).round().max(0.0) as u64
}

/// If `clip.warp` is non-identity at `project_bpm`, fold it into `clip.edits`
/// as `ClipEditOp::Warp`, remap `start_frame` / `loop_start` / `loop_end` /
/// `anchor_frame`, and reset `clip.warp` to a clean pass-through warp at
/// `project_bpm`. Returns `true` if a fold occurred (and whether a long stem
/// was cropped).
pub fn fold_warp_if_needed(
    clip: &mut AudioClip,
    current_frames: u64,
    src_rate: u32,
    project_bpm: f64,
    focus_frames: Option<(u64, u64)>,
) -> (bool, bool) {
    if is_identity_warp(&clip.warp, project_bpm) || current_frames == 0 {
        return (false, false);
    }
    let old_warp = clip.warp.clone();
    let render_bpm = project_bpm.clamp(20.0, 400.0);
    let (crop_start, crop_end) = compute_fold_crop(clip, current_frames, src_rate, render_bpm, focus_frames);
    let cropped = crop_start > 0 || crop_end > 0;

    let rate = f64::from(src_rate.max(1));
    let effective_bpm = old_warp.effective_sample_bpm(render_bpm);
    let map = WarpMap::new(&old_warp.markers, old_warp.anchor_frame as f64, effective_bpm, rate);
    let start_beat = map.beat_at(crop_start as f64);
    let end_src = if crop_end == 0 { current_frames } else { crop_end.min(current_frames) };
    let end_beat = map.beat_at(end_src as f64);
    let out_fpb = 60.0 / render_bpm * rate;
    let out_frames = ((end_beat - start_beat) * out_fpb).round().max(1.0) as u64;

    let remap = |frame: u64| -> u64 {
        remap_frame_after_warp(frame, &old_warp, src_rate, render_bpm, crop_start).min(out_frames)
    };
    clip.start_frame = remap(clip.start_frame);
    clip.loop_start = remap(clip.loop_start);
    if clip.loop_end != 0 {
        clip.loop_end = remap(clip.loop_end).max((clip.loop_start + 1).min(out_frames));
    }
    // Keep bar 1.1.1 at the same musical position on the new uniform buffer.
    let new_anchor = ((0.0 - start_beat) * out_fpb).round().max(0.0) as u64;

    clip.push_edit(ClipEditOp::Warp {
        warp: old_warp,
        render_bpm,
        source_frames: current_frames,
        crop_start_frame: crop_start,
        crop_end_frame: crop_end,
    });
    clip.warp = RegionWarp {
        enabled: true,
        mode: clip.warp.mode,
        sample_bpm: Some(render_bpm as f32),
        anchor_frame: new_anchor.min(out_frames),
        preserve: clip.warp.preserve,
        fill: clip.warp.fill,
        decay: 0.0,
        markers: Vec::new(),
    };
    (true, cropped)
}

/// Offline warp renderer sharing [`WarpMap`] and [`BeatsWarp`] with the live
/// session clip player (`crates/sequencer/src/audio_track/session/mod.rs`).
pub fn render_warp_offline(
    src: &SourcePcm,
    onsets: &[u32],
    warp: &RegionWarp,
    render_bpm: f64,
    crop_start_frame: u64,
    crop_end_frame: u64,
) -> SourcePcm {
    render_warp_offline_with_transpose(src, onsets, warp, render_bpm, crop_start_frame, crop_end_frame, 0.0)
}

/// Offline warp renderer that also applies `transpose_semitones` (matching
/// live `BeatsFrame::read_step` in Beats mode, `ComplexBlock::pitch_ratio` in
/// Complex mode, or varispeed resampling otherwise).
pub fn render_warp_offline_with_transpose(
    src: &SourcePcm,
    onsets: &[u32],
    warp: &RegionWarp,
    render_bpm: f64,
    crop_start_frame: u64,
    crop_end_frame: u64,
    transpose_semitones: f32,
) -> SourcePcm {
    render_warp_offline_cancellable(
        src,
        onsets,
        warp,
        render_bpm,
        crop_start_frame,
        crop_end_frame,
        transpose_semitones,
        &|| false,
    )
    .expect("uncancellable offline warp cannot cancel")
}

/// Cancellable variant of [`render_warp_offline_with_transpose`]; checks
/// `cancelled()` every 2048 frames and returns `None` immediately when a newer
/// interactive edit supersedes this render.
#[allow(clippy::too_many_arguments)]
pub fn render_warp_offline_cancellable(
    src: &SourcePcm,
    onsets: &[u32],
    warp: &RegionWarp,
    render_bpm: f64,
    crop_start_frame: u64,
    crop_end_frame: u64,
    transpose_semitones: f32,
    cancelled: &dyn Fn() -> bool,
) -> Option<SourcePcm> {
    let total = src.frames();
    let sr = src.sample_rate.max(1);
    let start_src = (crop_start_frame as usize).min(total) as f64;
    let end_src = if crop_end_frame == 0 { total } else { (crop_end_frame as usize).min(total) } as f64;
    if total < 2 || end_src <= start_src {
        return Some(SourcePcm { samples: src.samples.clone(), sample_rate: sr });
    }
    let speed = 2f64.powf(f64::from(transpose_semitones) / 12.0).clamp(0.05, 16.0);
    if !warp.enabled {
        let span = end_src - start_src;
        let out_frames = (span / speed).round().clamp(1.0, (MAX_FULL_FOLD_SECONDS * 2.0 * f64::from(sr)).max(1.0)) as usize;
        let mut out = vec![0.0f32; out_frames * 2];
        for i in 0..out_frames {
            if (i & 2047) == 0 && cancelled() {
                return None;
            }
            let pos = (start_src + i as f64 * speed).clamp(0.0, (total - 1) as f64);
            let (l, r) = sample_core::read_stereo_at(&src.samples, pos);
            out[i * 2] = l;
            out[i * 2 + 1] = r;
        }
        return Some(SourcePcm { samples: out.into_boxed_slice(), sample_rate: sr });
    }
    let src_rate = f64::from(sr);
    let render_bpm = render_bpm.clamp(20.0, 400.0);
    let effective_bpm = warp.effective_sample_bpm(render_bpm);
    let map = WarpMap::new(&warp.markers, warp.anchor_frame as f64, effective_bpm, src_rate);

    let start_beat = map.beat_at(start_src);
    let end_beat = map.beat_at(end_src);
    let out_fpb = 60.0 / render_bpm * src_rate;
    let out_frames = ((end_beat - start_beat) * out_fpb).round().clamp(1.0, (MAX_FULL_FOLD_SECONDS * 2.0 * src_rate).max(1.0)) as usize;
    let mut out = vec![0.0f32; out_frames * 2];

    let read = |pos: f64| sample_core::read_stereo_at(&src.samples, pos);
    match warp.mode {
        WarpMode::Repitch => {
            for i in 0..out_frames {
                if (i & 2047) == 0 && cancelled() {
                    return None;
                }
                let beat = start_beat + i as f64 / out_fpb;
                let pos = map.frame_at(beat).clamp(0.0, (total - 1) as f64);
                let (l, r) = read(pos);
                out[i * 2] = l;
                out[i * 2 + 1] = r;
            }
        }
        WarpMode::Beats => {
            let mut beats = BeatsWarp::default();
            let next_boundary = |after: f64| map.next_segment_boundary(after, src_rate, warp.preserve, onsets);
            let first_bpm = map.bpm_at(start_beat, src_rate);
            let first_ratio = (render_bpm / first_bpm).clamp(0.05, 16.0) as f32;
            beats.reset(start_src, first_ratio, next_boundary);
            let ratio_coeff = one_pole_coeff(sr as f32, RATIO_SMOOTH_SECONDS);
            let frame_in = BeatsFrame { read_step: speed as f32, timeline_mul: 1.0, scrub_frames: 0.0 };
            for i in 0..out_frames {
                if (i & 2047) == 0 && cancelled() {
                    return None;
                }
                let beat = start_beat + i as f64 / out_fpb;
                let expected = map.frame_at(beat).clamp(start_src, end_src);
                let seg_bpm = map.bpm_at(beat, src_rate);
                let target_ratio = (render_bpm / seg_bpm).clamp(0.05, 16.0) as f32;
                let block = BeatsBlock {
                    start: start_src,
                    end: end_src,
                    host_sample_rate: sr as f32,
                    src_per_host: 1.0,
                    target_ratio,
                    ratio_coeff,
                    fill: warp.fill,
                    decay: warp.decay,
                    region_loop: false,
                };
                beats.refresh_grid(next_boundary);
                beats.timeline = expected;
                let ticked = beats.tick(&block, &frame_in, &next_boundary, &read);
                out[i * 2] = ticked.left;
                out[i * 2 + 1] = ticked.right;
            }
        }
        WarpMode::Complex | WarpMode::ComplexPro => {
            let formant_preserve = warp.mode == WarpMode::ComplexPro;
            let mut complex = ComplexWarp::new();
            let first_bpm = map.bpm_at(start_beat, src_rate);
            let first_ratio = (render_bpm / first_bpm).clamp(0.05, 16.0) as f32;
            let ratio_coeff = one_pole_coeff(sr as f32, RATIO_SMOOTH_SECONDS);
            let total_f = total as f64;
            // Read across the full source buffer (not clamped at crop bounds) so
            // cropped trims retain natural pre/post-roll context with zero edge fade.
            let read_bounded = |pos: f64| {
                if pos < 0.0 || pos >= total_f {
                    (0.0, 0.0)
                } else {
                    read(pos)
                }
            };
            let first_block = ComplexBlock {
                start: start_src,
                end: end_src,
                src_sample_rate: sr as f32,
                host_sample_rate: sr as f32,
                src_per_host: 1.0,
                target_ratio: first_ratio,
                ratio_coeff,
                pitch_ratio: speed as f32,
                region_loop: false,
                formant_preserve,
            };
            let source_at_frame = |frame_f: f64| -> f64 {
                let b = start_beat + frame_f / out_fpb;
                map.frame_at(b)
            };
            complex.reset_mapped(start_src, &first_block, &|d| source_at_frame(d), &read_bounded);
            for i in 0..out_frames {
                if (i & 2047) == 0 && cancelled() {
                    return None;
                }
                let i_f = i as f64;
                let beat = start_beat + i_f / out_fpb;
                let expected = map.frame_at(beat).clamp(start_src, end_src);
                let seg_bpm = map.bpm_at(beat, src_rate);
                let target_ratio = (render_bpm / seg_bpm).clamp(0.05, 16.0) as f32;
                let block = ComplexBlock {
                    start: start_src,
                    end: end_src,
                    src_sample_rate: sr as f32,
                    host_sample_rate: sr as f32,
                    src_per_host: 1.0,
                    target_ratio,
                    ratio_coeff,
                    pitch_ratio: speed as f32,
                    region_loop: false,
                    formant_preserve,
                };
                let ticked = complex.tick_mapped(&block, expected, &|d| source_at_frame(i_f + d), &read_bounded);
                out[i * 2] = ticked.left;
                out[i * 2 + 1] = ticked.right;
            }
        }
    }
    Some(SourcePcm { samples: out.into_boxed_slice(), sample_rate: sr })
}

/// Convert an [`EditPos`] to a frame index in a buffer of `sample_rate` Hz
/// with nominal tempo `canvas_bpm` and downbeat `anchor_frame`.
pub fn resolve_edit_pos(pos: EditPos, sample_rate: u32, canvas_bpm: f64, anchor_frame: f64) -> f64 {
    match pos {
        EditPos::Frames { frame } => frame.max(0.0),
        EditPos::Beats { beat } => {
            let fpb = 60.0 / canvas_bpm.clamp(20.0, 400.0) * f64::from(sample_rate.max(1));
            (anchor_frame + beat * fpb).max(0.0)
        }
    }
}

/// Convert a frame offset into an [`EditPos`] (using `Beats` when the clip is
/// warped, `Frames` when unwarped).
pub fn frame_to_edit_pos(frame: f64, warped: bool, sample_rate: u32, canvas_bpm: f64, anchor_frame: f64) -> EditPos {
    if warped {
        let fpb = 60.0 / canvas_bpm.clamp(20.0, 400.0) * f64::from(sample_rate.max(1));
        EditPos::Beats { beat: (frame - anchor_frame) / fpb }
    } else {
        EditPos::Frames { frame: frame.max(0.0) }
    }
}

fn resolve_range(
    range: EditRange,
    frames: usize,
    sample_rate: u32,
    canvas_bpm: f64,
    anchor_frame: f64,
) -> Option<(usize, usize)> {
    let a = resolve_edit_pos(range.start, sample_rate, canvas_bpm, anchor_frame).round() as usize;
    let b = resolve_edit_pos(range.end, sample_rate, canvas_bpm, anchor_frame).round() as usize;
    let lo = a.min(b).min(frames);
    let hi = a.max(b).min(frames);
    (hi > lo).then_some((lo, hi))
}

fn mono_at(samples: &[f32], frame: usize) -> f32 {
    0.5 * (samples[frame * 2] + samples[frame * 2 + 1])
}

/// Find the frame nearest `target` within `±radius` where the mono mix crosses
/// zero (or attains minimum magnitude if no sign change exists).
fn snap_zero_crossing(samples: &[f32], frames: usize, target: usize, radius: usize) -> usize {
    if frames < 2 || radius == 0 {
        return target.min(frames);
    }
    let lo = target.saturating_sub(radius).max(1);
    let hi = (target + radius).min(frames - 1);
    let mut best_cross: Option<(usize, usize)> = None;
    let mut best_min = (target.min(frames - 1), mono_at(samples, target.min(frames - 1)).abs());
    for i in lo..=hi {
        let prev = mono_at(samples, i - 1);
        let curr = mono_at(samples, i);
        let dist = i.abs_diff(target);
        if (prev <= 0.0 && curr >= 0.0) || (prev >= 0.0 && curr <= 0.0) {
            if best_cross.is_none_or(|(_, best_d)| dist < best_d) {
                best_cross = Some((i, dist));
            }
        }
        let mag = curr.abs();
        if mag < best_min.1 {
            best_min = (i, mag);
        }
    }
    best_cross.map_or(best_min.0, |(idx, _)| idx)
}

fn edge_bounds(
    samples: &[f32],
    frames: usize,
    start: usize,
    end: usize,
    edge: EdgeMode,
    xfade_ms: f32,
    sample_rate: u32,
) -> (usize, usize, usize) {
    let sr = f64::from(sample_rate.max(1));
    match edge {
        EdgeMode::HardCut => (start, end, 0),
        EdgeMode::ZeroCross => {
            let radius = ((ZERO_CROSS_RADIUS_MS * 0.001) * sr).round() as usize;
            let s = snap_zero_crossing(samples, frames, start, radius);
            let e = snap_zero_crossing(samples, frames, end, radius);
            if e > s { (s, e, 0) } else { (start, end, 0) }
        }
        EdgeMode::MicroFade => {
            let xfade = ((f64::from(xfade_ms.clamp(0.0, 200.0)) * 0.001) * sr).round() as usize;
            let capped = xfade.min((end - start) / 2);
            (start, end, capped)
        }
    }
}

fn gain_from_db(db: f32) -> f32 {
    10f32.powf(db.clamp(-96.0, 36.0) / 20.0)
}

/// Cache key for the warped/resampled/trimmed slice PCM backing a live
/// [`SessionLiveOverlay`]. Deliberately excludes Gain, Pan, Fade, and `at`
/// position so dragging those controls updates the live overlay in O(1) with
/// zero PCM copies, zero FFTs, and zero waveform rebuilds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PreparedSliceKey {
    pub slice_ptr: usize,
    pub slice_frames: usize,
    pub slice_sr: u32,
    pub canvas_sr: u32,
    pub canvas_bpm_bits: u64,
    pub warp_mode: u8,
    pub slice_bpm_bits: Option<u32>,
    pub transpose_bits: u32,
    pub reversed: bool,
    pub trim_start_bits: u32,
    pub trim_end_bits: u32,
    pub max_out_frames: usize,
}

impl PreparedSliceKey {
    pub fn for_stamp(
        stamp: &StagedStamp,
        canvas_sr: u32,
        canvas_bpm: f64,
        canvas_frames: usize,
    ) -> Self {
        Self {
            slice_ptr: Arc::as_ptr(&stamp.slice_pcm) as usize,
            slice_frames: stamp.slice_pcm.frames(),
            slice_sr: stamp.slice_pcm.sample_rate,
            canvas_sr: canvas_sr.max(1),
            canvas_bpm_bits: canvas_bpm.clamp(20.0, 400.0).to_bits(),
            warp_mode: stamp.warp_mode as u8,
            slice_bpm_bits: stamp.slice_bpm.map(f32::to_bits),
            transpose_bits: stamp.transpose.clamp(-48.0, 48.0).to_bits(),
            reversed: stamp.reversed,
            trim_start_bits: stamp.trim_start.to_bits(),
            trim_end_bits: stamp.trim_end.to_bits(),
            max_out_frames: canvas_frames.max(1),
        }
    }
}

/// Prepare ONLY the tiny slice PCM for a live [`SessionLiveOverlay`], never
/// touching the host clip's full PCM buffer. Cancellable mid-FFT.
pub fn prepare_live_overlay_slice(
    stamp: &StagedStamp,
    canvas_rate: u32,
    canvas_bpm: f64,
    canvas_frames: usize,
    cache: &mut ClipEditCache,
    cancelled: &dyn Fn() -> bool,
) -> Option<(Arc<[f32]>, usize)> {
    let (samples, nominal_frames) = prepare_slice(
        &stamp.slice_pcm,
        canvas_rate.max(1),
        canvas_bpm,
        stamp.warp_mode,
        stamp.slice_bpm,
        &stamp.slice_onsets,
        stamp.transpose,
        stamp.reversed,
        stamp.trim_start,
        stamp.trim_end,
        canvas_frames.max(1),
        cache,
        cancelled,
    )?;
    Some((Arc::from(samples.into_boxed_slice()), nominal_frames))
}

/// Assemble a lightweight [`SessionLiveOverlay`] sharing `prepared_samples`
/// (`Arc<[f32]>`) with O(1) cost — called on every Gain/Pan/Fade/Position drag
/// tick with zero PCM cloning.
pub fn build_live_overlay(
    stamp: &StagedStamp,
    prepared_samples: Arc<[f32]>,
    nominal_frames: usize,
    canvas_pcm: &SourcePcm,
    canvas_bpm: f64,
    canvas_anchor: f64,
) -> SessionLiveOverlay {
    let sr = canvas_pcm.sample_rate.max(1);
    let canvas_frames = canvas_pcm.frames();
    let at_frame = resolve_edit_pos(stamp.at, sr, canvas_bpm, canvas_anchor).round() as usize;
    let cut_range = stamp.cut_range.and_then(|(range, edge)| {
        let (lo, hi) = resolve_range(range, canvas_frames, sr, canvas_bpm, canvas_anchor)?;
        let (s, e, xfade) = edge_bounds(&canvas_pcm.samples, canvas_frames, lo, hi, edge, 3.0, sr);
        (e > s).then_some((s, e, xfade))
    });
    let gain = gain_from_db(stamp.gain_db);
    let (pan_l, pan_r) = crate::effects::utility::pan_gains(stamp.pan);
    let sr_f = f64::from(sr);
    let (fade_in_frames, fade_out_frames) = if stamp.overwrite {
        let xfade_ms = stamp.fade_in_ms.max(stamp.fade_out_ms).clamp(0.0, 200.0);
        let xfade = ((f64::from(xfade_ms) * 0.001) * sr_f).round() as usize;
        (xfade, xfade)
    } else {
        let fi = (((f64::from(stamp.fade_in_ms.clamp(0.0, 500.0)) * 0.001) * sr_f).round() as usize)
            .min(nominal_frames / 2);
        let fo = (((f64::from(stamp.fade_out_ms.clamp(0.0, 500.0)) * 0.001) * sr_f).round() as usize)
            .min(nominal_frames / 2);
        (fi, fo)
    };
    SessionLiveOverlay {
        samples: prepared_samples,
        at_frame,
        nominal_frames,
        cut_range,
        overwrite: stamp.overwrite,
        gain_l: gain * pan_l,
        gain_r: gain * pan_r,
        fade_in_frames,
        fade_out_frames,
    }
}

/// Resolve `stamp.cut_range` into `(start_sec, end_sec)` on the canvas, if any.
pub fn stamp_cut_range_seconds(
    stamp: &StagedStamp,
    sample_rate: u32,
    canvas_bpm: f64,
    canvas_anchor: f64,
) -> Option<(f64, f64)> {
    let (range, _) = stamp.cut_range?;
    let rate = f64::from(sample_rate.max(1));
    let a = resolve_edit_pos(range.start, sample_rate, canvas_bpm, canvas_anchor) / rate;
    let b = resolve_edit_pos(range.end, sample_rate, canvas_bpm, canvas_anchor) / rate;
    let lo = a.min(b);
    let hi = a.max(b);
    (hi > lo + 1e-6).then_some((lo, hi))
}

fn apply_reverse(
    samples: &mut [f32],
    sample_rate: u32,
    start: usize,
    end: usize,
    edge: EdgeMode,
    xfade_ms: f32,
) -> (usize, usize) {
    let frames = samples.len() / 2;
    let (s, e, xfade) = edge_bounds(samples, frames, start, end, edge, xfade_ms, sample_rate);
    let len = e - s;
    if len < 2 {
        return (0, 0);
    }
    let mut rev = vec![0.0f32; len * 2];
    for i in 0..len {
        let src_i = e - 1 - i;
        rev[i * 2] = samples[src_i * 2];
        rev[i * 2 + 1] = samples[src_i * 2 + 1];
    }
    for i in 0..len {
        let dst = s + i;
        if xfade > 0 && i < xfade {
            let (outgoing, incoming) = crossfade_gains(i as f64 / xfade as f64);
            samples[dst * 2] = samples[dst * 2] * outgoing + rev[i * 2] * incoming;
            samples[dst * 2 + 1] = samples[dst * 2 + 1] * outgoing + rev[i * 2 + 1] * incoming;
            continue;
        } else if xfade > 0 && i >= len - xfade {
            let t = (len - 1 - i) as f64 / xfade as f64;
            let (outgoing, incoming) = crossfade_gains(t);
            samples[dst * 2] = samples[dst * 2] * outgoing + rev[i * 2] * incoming;
            samples[dst * 2 + 1] = samples[dst * 2 + 1] * outgoing + rev[i * 2 + 1] * incoming;
            continue;
        }
        samples[dst * 2] = rev[i * 2];
        samples[dst * 2 + 1] = rev[i * 2 + 1];
    }
    (s, e)
}

fn apply_silence(
    samples: &mut [f32],
    sample_rate: u32,
    start: usize,
    end: usize,
    edge: EdgeMode,
    xfade_ms: f32,
) -> (usize, usize) {
    let frames = samples.len() / 2;
    let (s, e, xfade) = edge_bounds(samples, frames, start, end, edge, xfade_ms, sample_rate);
    let len = e - s;
    if len == 0 {
        return (0, 0);
    }
    for i in 0..len {
        let env = if xfade > 0 && i < xfade {
            1.0 - (i as f32 / xfade as f32)
        } else if xfade > 0 && i >= len - xfade {
            1.0 - ((len - 1 - i) as f32 / xfade as f32)
        } else {
            0.0
        };
        let dst = s + i;
        samples[dst * 2] *= env;
        samples[dst * 2 + 1] *= env;
    }
    (s, e)
}

fn apply_gain(samples: &mut [f32], sample_rate: u32, start: usize, end: usize, gain_db: f32, xfade_ms: f32) {
    let len = end.saturating_sub(start);
    if len == 0 {
        return;
    }
    let target = gain_from_db(gain_db);
    let xfade = (((f64::from(xfade_ms.clamp(0.0, 200.0)) * 0.001) * f64::from(sample_rate.max(1))).round() as usize)
        .min(len / 2);
    for i in 0..len {
        let blend = if xfade > 0 && i < xfade {
            i as f32 / xfade as f32
        } else if xfade > 0 && i >= len - xfade {
            (len - 1 - i) as f32 / xfade as f32
        } else {
            1.0
        };
        let gain = 1.0 + (target - 1.0) * blend;
        let dst = start + i;
        samples[dst * 2] *= gain;
        samples[dst * 2 + 1] *= gain;
    }
}

fn apply_fade(samples: &mut [f32], start: usize, end: usize, direction: FadeDirection, curve: f32) {
    let len = end.saturating_sub(start);
    if len == 0 {
        return;
    }
    let denom = (len.saturating_sub(1)).max(1) as f64;
    let power = curve.clamp(0.1, 8.0);
    for i in 0..len {
        let t = match direction {
            FadeDirection::In => i as f64 / denom,
            FadeDirection::Out => 1.0 - (i as f64 / denom),
        };
        let g = fade_shape(t, power);
        let dst = start + i;
        samples[dst * 2] *= g;
        samples[dst * 2 + 1] *= g;
    }
}

/// Resample (and optionally time-stretch via `warp_mode` / `slice_bpm`)
/// `slice` into the canvas's sample rate with `transpose` (semitones),
/// `reversed`, and normalized trim `[trim_start, trim_end)`, cropping before
/// FFT/Beats warping to only the trimmed + in-canvas window (`max_out_frames`)
/// and caching the warped slice across Gain/Pan/Position/Fade tweaks.
///
/// Returns `Some((interleaved_stereo, nominal_trimmed_frames))` or `None` if cancelled.
#[allow(clippy::too_many_arguments)]
fn prepare_slice(
    slice: &Arc<SourcePcm>,
    canvas_rate: u32,
    canvas_bpm: f64,
    warp_mode: SliceWarpMode,
    slice_bpm: Option<f32>,
    slice_onsets: &[u32],
    transpose: f32,
    reversed: bool,
    trim_start: f32,
    trim_end: f32,
    max_out_frames: usize,
    cache: &mut ClipEditCache,
    cancelled: &dyn Fn() -> bool,
) -> Option<(Vec<f32>, usize)> {
    let src_frames = slice.frames();
    if src_frames == 0 || max_out_frames == 0 {
        return Some((Vec::new(), 0));
    }
    let t0 = f64::from(trim_start).clamp(0.0, 0.999);
    let t1 = f64::from(trim_end).clamp(t0 + 1e-4, 1.0);
    let canvas_bpm = canvas_bpm.clamp(20.0, 400.0);
    let transpose = transpose.clamp(-48.0, 48.0);

    match warp_mode {
        SliceWarpMode::Beats | SliceWarpMode::Complex | SliceWarpMode::ComplexPro => {
            let src_bpm = slice_bpm.map_or(canvas_bpm, f64::from).clamp(20.0, 400.0);
            let sr_ratio = f64::from(slice.sample_rate.max(1)) / f64::from(canvas_rate.max(1));
            let stretch_factor = src_bpm / canvas_bpm;
            let full_warped_frames = src_frames as f64 * stretch_factor;
            let full_out = full_warped_frames / sr_ratio;
            let start_out = (t0 * full_out).round();
            let end_out = (t1 * full_out).round().max(start_out + 1.0);
            let nominal_frames = (end_out - start_out).round().max(1.0) as usize;
            let out_frames = nominal_frames.min(max_out_frames);
            if out_frames == 0 {
                return Some((Vec::new(), nominal_frames));
            }

            let frac_span = (out_frames as f64 / full_out.max(1.0)).clamp(1e-6, 1.0);
            let (src_frac_lo, src_frac_hi) = if reversed {
                ((1.0 - t0 - frac_span).max(0.0), (1.0 - t0).min(1.0))
            } else {
                (t0, (t0 + frac_span).min(1.0))
            };
            let crop_start = (src_frac_lo * src_frames as f64)
                .floor()
                .clamp(0.0, (src_frames.saturating_sub(1)) as f64) as u64;
            let crop_end = (src_frac_hi * src_frames as f64)
                .ceil()
                .clamp((crop_start + 1).min(src_frames as u64) as f64, src_frames as f64) as u64;

            let cache_key = WarpedSliceKey {
                slice_ptr: Arc::as_ptr(slice) as usize,
                slice_frames: src_frames,
                slice_sr: slice.sample_rate,
                warp_mode: warp_mode as u8,
                src_bpm_bits: src_bpm.to_bits(),
                canvas_bpm_bits: canvas_bpm.to_bits(),
                transpose_bits: transpose.to_bits(),
                crop_start,
                crop_end,
            };
            let warped_buf = if let Some(hit) = cache.get_warped_slice(&cache_key) {
                hit
            } else {
                let mode = match warp_mode {
                    SliceWarpMode::Complex => WarpMode::Complex,
                    SliceWarpMode::ComplexPro => WarpMode::ComplexPro,
                    _ => WarpMode::Beats,
                };
                let warp = RegionWarp {
                    enabled: true,
                    mode,
                    sample_bpm: Some(src_bpm as f32),
                    anchor_frame: 0,
                    preserve: crate::instruments::warp_grid::PRESERVE_TRANSIENTS,
                    fill: crate::instruments::beats_warp::FILL_LOOP,
                    decay: 0.0,
                    markers: Vec::new(),
                };
                let rendered = Arc::new(render_warp_offline_cancellable(
                    slice,
                    slice_onsets,
                    &warp,
                    canvas_bpm,
                    crop_start,
                    crop_end,
                    transpose,
                    cancelled,
                )?);
                cache.insert_warped_slice(cache_key, Arc::clone(&rendered));
                rendered
            };

            let warped_frames = warped_buf.frames();
            if warped_frames == 0 {
                return Some((Vec::new(), nominal_frames));
            }
            let crop_offset_warped = crop_start as f64 * stretch_factor;
            let mut out = vec![0.0f32; out_frames * 2];
            for i in 0..out_frames {
                let raw_pos = (start_out + i as f64) * sr_ratio;
                let full_pos = if reversed {
                    (full_warped_frames - 1.0) - raw_pos
                } else {
                    raw_pos
                };
                let local_pos = (full_pos - crop_offset_warped).clamp(0.0, (warped_frames - 1) as f64);
                let (l, r) = sample_core::read_stereo_at(&warped_buf.samples, local_pos);
                out[i * 2] = l;
                out[i * 2 + 1] = r;
            }
            Some((out, nominal_frames))
        }
        SliceWarpMode::Repitch | SliceWarpMode::Off => {
            let tempo_ratio = if warp_mode == SliceWarpMode::Repitch {
                let src_bpm = slice_bpm.map_or(canvas_bpm, f64::from).clamp(20.0, 400.0);
                canvas_bpm / src_bpm
            } else {
                1.0
            };
            let speed = (f64::from(slice.sample_rate.max(1)) / f64::from(canvas_rate.max(1)))
                * tempo_ratio
                * 2f64.powf(f64::from(transpose) / 12.0);
            let full_out = (src_frames as f64) / speed;
            let start_out = (t0 * full_out).round();
            let end_out = (t1 * full_out).round().max(start_out + 1.0);
            let nominal_frames = (end_out - start_out).round().max(1.0) as usize;
            let out_frames = nominal_frames.min(max_out_frames);
            let mut out = vec![0.0f32; out_frames * 2];
            for i in 0..out_frames {
                if (i & 4095) == 0 && cancelled() {
                    return None;
                }
                let raw_pos = (start_out + i as f64) * speed;
                let pos = if reversed {
                    ((src_frames as f64 - 1.0) - raw_pos).clamp(0.0, (src_frames - 1) as f64)
                } else {
                    raw_pos.clamp(0.0, (src_frames - 1) as f64)
                };
                let (l, r) = sample_core::read_stereo_at(&slice.samples, pos);
                out[i * 2] = l;
                out[i * 2 + 1] = r;
            }
            Some((out, nominal_frames))
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_paste_mix(
    samples: &mut [f32],
    canvas_rate: u32,
    canvas_bpm: f64,
    at_frame: usize,
    slice: &Arc<SourcePcm>,
    slice_onsets: &[u32],
    warp_mode: SliceWarpMode,
    slice_bpm: Option<f32>,
    gain_db: f32,
    pan: f32,
    transpose: f32,
    reversed: bool,
    fade_in_ms: f32,
    fade_out_ms: f32,
    trim_start: f32,
    trim_end: f32,
    cache: &mut ClipEditCache,
    cancelled: &dyn Fn() -> bool,
) -> Option<(usize, usize)> {
    let canvas_frames = samples.len() / 2;
    if at_frame >= canvas_frames {
        return Some((0, 0));
    }
    let max_out = canvas_frames - at_frame;
    let (stamped, nominal_frames) = prepare_slice(
        slice,
        canvas_rate,
        canvas_bpm,
        warp_mode,
        slice_bpm,
        slice_onsets,
        transpose,
        reversed,
        trim_start,
        trim_end,
        max_out,
        cache,
        cancelled,
    )?;
    let slice_frames = stamped.len() / 2;
    if slice_frames == 0 {
        return Some((0, 0));
    }
    let gain = gain_from_db(gain_db);
    let (pan_l, pan_r) = crate::effects::utility::pan_gains(pan);
    let sr = f64::from(canvas_rate.max(1));
    let fi = ((f64::from(fade_in_ms.clamp(0.0, 500.0)) * 0.001) * sr).round() as usize;
    let fo = ((f64::from(fade_out_ms.clamp(0.0, 500.0)) * 0.001) * sr).round() as usize;
    let fi = fi.min(nominal_frames / 2);
    let fo = fo.min(nominal_frames / 2);

    let count = slice_frames.min(max_out);
    for i in 0..count {
        let mut env = gain;
        if fi > 0 && i < fi {
            env *= i as f32 / fi as f32;
        }
        if fo > 0 && i >= nominal_frames - fo {
            env *= (nominal_frames - 1 - i) as f32 / fo as f32;
        }
        let dst = at_frame + i;
        samples[dst * 2] += stamped[i * 2] * env * pan_l;
        samples[dst * 2 + 1] += stamped[i * 2 + 1] * env * pan_r;
    }
    Some((at_frame, at_frame + count))
}

#[allow(clippy::too_many_arguments)]
fn apply_paste_overwrite(
    samples: &mut [f32],
    canvas_rate: u32,
    canvas_bpm: f64,
    at_frame: usize,
    slice: &Arc<SourcePcm>,
    slice_onsets: &[u32],
    warp_mode: SliceWarpMode,
    slice_bpm: Option<f32>,
    gain_db: f32,
    pan: f32,
    transpose: f32,
    reversed: bool,
    edge: EdgeMode,
    xfade_ms: f32,
    trim_start: f32,
    trim_end: f32,
    cache: &mut ClipEditCache,
    cancelled: &dyn Fn() -> bool,
) -> Option<(usize, usize)> {
    let canvas_frames = samples.len() / 2;
    if at_frame >= canvas_frames {
        return Some((0, 0));
    }
    let max_out = canvas_frames - at_frame;
    let (stamped, _nominal_frames) = prepare_slice(
        slice,
        canvas_rate,
        canvas_bpm,
        warp_mode,
        slice_bpm,
        slice_onsets,
        transpose,
        reversed,
        trim_start,
        trim_end,
        max_out,
        cache,
        cancelled,
    )?;
    let slice_frames = stamped.len() / 2;
    if slice_frames == 0 {
        return Some((0, 0));
    }
    let end_frame = (at_frame + slice_frames).min(canvas_frames);
    let (s, e, xfade) = edge_bounds(samples, canvas_frames, at_frame, end_frame, edge, xfade_ms, canvas_rate);
    let count = (e - s).min(slice_frames);
    if count == 0 {
        return Some((0, 0));
    }
    let gain = gain_from_db(gain_db);
    let (pan_l, pan_r) = crate::effects::utility::pan_gains(pan);
    for i in 0..count {
        let dst = s + i;
        let sl = stamped[i * 2] * gain * pan_l;
        let sr = stamped[i * 2 + 1] * gain * pan_r;
        if xfade > 0 && i < xfade {
            let (out_g, in_g) = crossfade_gains(i as f64 / xfade as f64);
            samples[dst * 2] = samples[dst * 2] * out_g + sl * in_g;
            samples[dst * 2 + 1] = samples[dst * 2 + 1] * out_g + sr * in_g;
        } else if xfade > 0 && i >= count - xfade {
            let (out_g, in_g) = crossfade_gains((count - 1 - i) as f64 / xfade as f64);
            samples[dst * 2] = samples[dst * 2] * out_g + sl * in_g;
            samples[dst * 2 + 1] = samples[dst * 2 + 1] * out_g + sr * in_g;
        } else {
            samples[dst * 2] = sl;
            samples[dst * 2 + 1] = sr;
        }
    }
    Some((s, s + count))
}

fn apply_duplicate(
    samples: &[f32],
    sample_rate: u32,
    start: usize,
    end: usize,
    edge: EdgeMode,
    xfade_ms: f32,
) -> Vec<f32> {
    let frames = samples.len() / 2;
    let (s, e, xfade) = edge_bounds(samples, frames, start, end, edge, xfade_ms, sample_rate);
    let span = e.saturating_sub(s);
    if span == 0 {
        return samples.to_vec();
    }
    let out_frames = frames + span;
    let mut out = Vec::with_capacity(out_frames * 2);
    out.extend_from_slice(&samples[..e * 2]);
    out.extend_from_slice(&samples[s * 2..e * 2]);
    if e < frames {
        out.extend_from_slice(&samples[e * 2..]);
    }
    if xfade > 0 {
        let tail_avail = frames.saturating_sub(e);
        if tail_avail > 0 {
            let seam = xfade.min(span).min(tail_avail);
            for i in 0..seam {
                let t = i as f64 / seam as f64;
                let (out_g, in_g) = crossfade_gains(t);
                let dst = e + i;
                out[dst * 2] = samples[(e + i) * 2] * out_g + samples[(s + i) * 2] * in_g;
                out[dst * 2 + 1] = samples[(e + i) * 2 + 1] * out_g + samples[(s + i) * 2 + 1] * in_g;
            }
        }
    }
    out
}

/// Deterministic fingerprint of one edit op for prefix caching.
fn op_fingerprint(op: &ClipEditOp) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    match op {
        ClipEditOp::Warp { warp, render_bpm, source_frames, crop_start_frame, crop_end_frame } => {
            1u8.hash(&mut h);
            warp.enabled.hash(&mut h);
            (warp.mode as u8).hash(&mut h);
            warp.sample_bpm.map(f32::to_bits).hash(&mut h);
            warp.anchor_frame.hash(&mut h);
            warp.preserve.hash(&mut h);
            warp.fill.hash(&mut h);
            warp.decay.to_bits().hash(&mut h);
            markers_key(&warp.markers).hash(&mut h);
            render_bpm.to_bits().hash(&mut h);
            source_frames.hash(&mut h);
            crop_start_frame.hash(&mut h);
            crop_end_frame.hash(&mut h);
        }
        ClipEditOp::Reverse { range, edge, xfade_ms } => {
            2u8.hash(&mut h);
            hash_range(&mut h, *range);
            (*edge as u8).hash(&mut h);
            xfade_ms.to_bits().hash(&mut h);
        }
        ClipEditOp::Silence { range, edge, xfade_ms } => {
            3u8.hash(&mut h);
            hash_range(&mut h, *range);
            (*edge as u8).hash(&mut h);
            xfade_ms.to_bits().hash(&mut h);
        }
        ClipEditOp::Gain { range, gain_db, xfade_ms } => {
            4u8.hash(&mut h);
            hash_range(&mut h, *range);
            gain_db.to_bits().hash(&mut h);
            xfade_ms.to_bits().hash(&mut h);
        }
        ClipEditOp::Fade { range, direction, curve } => {
            5u8.hash(&mut h);
            hash_range(&mut h, *range);
            (*direction as u8).hash(&mut h);
            curve.to_bits().hash(&mut h);
        }
        ClipEditOp::PasteMix { at, slice_source, gain_db, pan, transpose, reversed, fade_in_ms, fade_out_ms, cut_range, cut_edge, trim_start, trim_end, warp_mode, slice_bpm, .. } => {
            6u8.hash(&mut h);
            hash_pos(&mut h, *at);
            slice_source.hash(&mut h);
            gain_db.to_bits().hash(&mut h);
            pan.to_bits().hash(&mut h);
            transpose.to_bits().hash(&mut h);
            reversed.hash(&mut h);
            fade_in_ms.to_bits().hash(&mut h);
            fade_out_ms.to_bits().hash(&mut h);
            trim_start.to_bits().hash(&mut h);
            trim_end.to_bits().hash(&mut h);
            (*warp_mode as u8).hash(&mut h);
            slice_bpm.map(f32::to_bits).hash(&mut h);
            if let Some(r) = cut_range {
                1u8.hash(&mut h);
                hash_range(&mut h, *r);
                (cut_edge.unwrap_or(EdgeMode::MicroFade) as u8).hash(&mut h);
            } else {
                0u8.hash(&mut h);
            }
        }
        ClipEditOp::PasteOverwrite { at, slice_source, gain_db, pan, transpose, reversed, edge, xfade_ms, trim_start, trim_end, warp_mode, slice_bpm, .. } => {
            7u8.hash(&mut h);
            hash_pos(&mut h, *at);
            slice_source.hash(&mut h);
            gain_db.to_bits().hash(&mut h);
            pan.to_bits().hash(&mut h);
            transpose.to_bits().hash(&mut h);
            reversed.hash(&mut h);
            (*edge as u8).hash(&mut h);
            xfade_ms.to_bits().hash(&mut h);
            trim_start.to_bits().hash(&mut h);
            trim_end.to_bits().hash(&mut h);
            (*warp_mode as u8).hash(&mut h);
            slice_bpm.map(f32::to_bits).hash(&mut h);
        }
        ClipEditOp::Duplicate { range, edge, xfade_ms } => {
            8u8.hash(&mut h);
            hash_range(&mut h, *range);
            (*edge as u8).hash(&mut h);
            xfade_ms.to_bits().hash(&mut h);
        }
    }
    h.finish()
}

fn hash_pos(h: &mut impl Hasher, pos: EditPos) {
    match pos {
        EditPos::Frames { frame } => {
            0u8.hash(h);
            frame.to_bits().hash(h);
        }
        EditPos::Beats { beat } => {
            1u8.hash(h);
            beat.to_bits().hash(h);
        }
    }
}

fn hash_range(h: &mut impl Hasher, range: EditRange) {
    hash_pos(h, range.start);
    hash_pos(h, range.end);
}

#[derive(Clone)]
struct CachedLayer {
    prefix_hash: u64,
    pcm: Arc<SourcePcm>,
    canvas_bpm: f64,
    anchor_frame: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WarpedSliceKey {
    slice_ptr: usize,
    slice_frames: usize,
    slice_sr: u32,
    warp_mode: u8,
    src_bpm_bits: u64,
    canvas_bpm_bits: u64,
    transpose_bits: u32,
    crop_start: u64,
    crop_end: u64,
}

const MAX_WARPED_SLICE_CACHE: usize = 4;

/// Per-clip prefix cache + warped-slice cache so live wet-stamp dragging or
/// tweaking Gain/Pan/Position/Fade skips re-running heavy FFT/Beats stretches.
#[derive(Default)]
pub struct ClipEditCache {
    layers: HashMap<AudioClipId, Vec<CachedLayer>>,
    warped_slices: Vec<(WarpedSliceKey, Arc<SourcePcm>)>,
}

impl ClipEditCache {
    pub fn invalidate(&mut self, clip: AudioClipId) {
        self.layers.remove(&clip);
    }

    pub fn clear(&mut self) {
        self.layers.clear();
        self.warped_slices.clear();
    }

    fn get_warped_slice(&self, key: &WarpedSliceKey) -> Option<Arc<SourcePcm>> {
        self.warped_slices
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, pcm)| Arc::clone(pcm))
    }

    fn insert_warped_slice(&mut self, key: WarpedSliceKey, pcm: Arc<SourcePcm>) {
        if let Some(pos) = self.warped_slices.iter().position(|(k, _)| k == &key) {
            self.warped_slices.remove(pos);
        }
        if self.warped_slices.len() >= MAX_WARPED_SLICE_CACHE {
            self.warped_slices.remove(0);
        }
        self.warped_slices.push((key, pcm));
    }
}

/// Output of [`evaluate_clip_stack_cancellable`].
pub struct EvaluatedClipStack {
    pub pcm: Arc<SourcePcm>,
    /// Stack fingerprint for incremental waveform patching on subsequent edits.
    pub stack_hash: u64,
    /// Exact frame range `[lo, hi)` that changed relative to `prev_stack_hash`
    /// (when every edit applied after `prev_stack_hash` was an in-place
    /// same-length op), enabling O(dirty) waveform pyramid patching.
    pub dirty_range: Option<(usize, usize)>,
}

fn union_dirty(acc: Option<(usize, usize)>, next: (usize, usize)) -> Option<(usize, usize)> {
    if next.1 <= next.0 {
        return acc;
    }
    Some(match acc {
        Some((lo, hi)) => (lo.min(next.0), hi.max(next.1)),
        None => next,
    })
}

/// Base stack hash of an unedited clip (matches `prev_stack_hash` for a clip
/// whose registered waveform is the raw base source).
pub fn base_stack_hash(
    base_pcm: &Arc<SourcePcm>,
    base_onsets: &[u32],
    initial_bpm: f64,
    initial_anchor: f64,
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    Arc::as_ptr(base_pcm).hash(&mut h);
    base_pcm.frames().hash(&mut h);
    base_pcm.sample_rate.hash(&mut h);
    initial_bpm.to_bits().hash(&mut h);
    initial_anchor.to_bits().hash(&mut h);
    base_onsets.len().hash(&mut h);
    h.finish()
}

/// Evaluate `clip.edits` (plus an optional live [`StagedStamp`] preview) onto
/// `base_pcm`, using and updating `cache`.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_clip_stack<'a>(
    clip_id: AudioClipId,
    base_pcm: &Arc<SourcePcm>,
    base_onsets: &[u32],
    initial_bpm: f64,
    initial_anchor: f64,
    edits: &[ClipEdit],
    staged: Option<&StagedStamp>,
    resolve_slice: &dyn Fn(&str) -> Option<(Arc<SourcePcm>, Arc<[u32]>)>,
    cache: &'a mut ClipEditCache,
) -> Arc<SourcePcm> {
    evaluate_clip_stack_cancellable(
        clip_id,
        base_pcm,
        base_onsets,
        initial_bpm,
        initial_anchor,
        edits,
        staged,
        None,
        None,
        resolve_slice,
        cache,
        &|| false,
    )
    .expect("uncancellable clip stack eval cannot cancel")
    .pcm
}

/// Cancellable variant of [`evaluate_clip_stack`] for the background worker:
/// returns `None` immediately if `cancelled()` turns true mid-render.
///
/// - `skip_edit_id`: when re-opening a tail edit in-place via a live overlay,
///   skip that edit here so the overlay sits cleanly on top of the pre-edit canvas.
/// - `prev_stack_hash`: if provided, tracks the exact dirty frame range relative
///   to that previously-rendered stack hash for incremental peak patching.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_clip_stack_cancellable<'a>(
    clip_id: AudioClipId,
    base_pcm: &Arc<SourcePcm>,
    base_onsets: &[u32],
    initial_bpm: f64,
    initial_anchor: f64,
    edits: &[ClipEdit],
    staged: Option<&StagedStamp>,
    skip_edit_id: Option<u64>,
    prev_stack_hash: Option<u64>,
    resolve_slice: &dyn Fn(&str) -> Option<(Arc<SourcePcm>, Arc<[u32]>)>,
    cache: &'a mut ClipEditCache,
    cancelled: &dyn Fn() -> bool,
) -> Option<EvaluatedClipStack> {
    let base_hash = base_stack_hash(base_pcm, base_onsets, initial_bpm, initial_anchor);
    let has_active = edits
        .iter()
        .any(|edit| !edit.bypassed && skip_edit_id != Some(edit.id));
    if !has_active && staged.is_none() {
        cache.invalidate(clip_id);
        return Some(EvaluatedClipStack {
            pcm: Arc::clone(base_pcm),
            stack_hash: base_hash,
            dirty_range: None,
        });
    }

    let mut cur_pcm = Arc::clone(base_pcm);
    let mut cur_bpm = initial_bpm.clamp(20.0, 400.0);
    let mut cur_anchor = initial_anchor;
    let mut cur_hash = base_hash;

    // Incremental dirty tracking relative to `prev_stack_hash`.
    let mut matched_prev = prev_stack_hash == Some(base_hash);
    let mut patch_valid = matched_prev;
    let mut dirty_acc: Option<(usize, usize)> = None;

    let cached = cache.layers.remove(&clip_id).unwrap_or_default();
    let mut new_layers: Vec<CachedLayer> = Vec::with_capacity(edits.len());

    for (idx, edit) in edits.iter().enumerate() {
        if cancelled() {
            cache.layers.insert(clip_id, cached);
            return None;
        }
        // When staging an in-place edit of an existing op, substitute the staged op here.
        let substituted_op;
        let op_ref = if skip_edit_id == Some(edit.id) {
            new_layers.push(CachedLayer {
                prefix_hash: cur_hash,
                pcm: Arc::clone(&cur_pcm),
                canvas_bpm: cur_bpm,
                anchor_frame: cur_anchor,
            });
            continue;
        } else if let Some(stamp) = staged.filter(|s| s.editing_id == Some(edit.id)) {
            substituted_op = stamp.as_op("__staged__".into());
            &substituted_op
        } else if edit.bypassed {
            new_layers.push(CachedLayer {
                prefix_hash: cur_hash,
                pcm: Arc::clone(&cur_pcm),
                canvas_bpm: cur_bpm,
                anchor_frame: cur_anchor,
            });
            continue;
        } else {
            &edit.op
        };

        let mut h = std::collections::hash_map::DefaultHasher::new();
        cur_hash.hash(&mut h);
        op_fingerprint(op_ref).hash(&mut h);
        if staged.is_some_and(|s| s.editing_id == Some(edit.id)) {
            // Never cache substituted in-place staging into persistent prefix hash.
            0xDEAD_BEEFu64.hash(&mut h);
        }
        let next_hash = h.finish();

        if staged.is_none_or(|s| s.editing_id != Some(edit.id)) && skip_edit_id.is_none() {
            if let Some(hit) = cached.get(idx).filter(|layer| layer.prefix_hash == next_hash) {
                cur_pcm = Arc::clone(&hit.pcm);
                cur_bpm = hit.canvas_bpm;
                cur_anchor = hit.anchor_frame;
                cur_hash = next_hash;
                new_layers.push(hit.clone());
                if prev_stack_hash == Some(cur_hash) {
                    matched_prev = true;
                    patch_valid = true;
                    dirty_acc = None;
                } else if matched_prev {
                    // Prefix cache hit after `prev_stack_hash`: we didn't run
                    // the op so we don't have its dirty range.
                    patch_valid = false;
                }
                continue;
            }
        }

        let staged_slice_override = staged
            .filter(|s| s.editing_id == Some(edit.id))
            .map(|s| (Arc::clone(&s.slice_pcm), Arc::clone(&s.slice_onsets)));
        let Some((next_pcm, next_bpm, next_anchor, op_dirty)) = apply_single_op(
            &cur_pcm,
            base_onsets,
            cur_bpm,
            cur_anchor,
            op_ref,
            &|src| {
                if src == "__staged__" {
                    staged_slice_override.clone()
                } else {
                    resolve_slice(src)
                }
            },
            cache,
            cancelled,
        ) else {
            cache.layers.insert(clip_id, cached);
            return None;
        };
        if matched_prev && patch_valid {
            match op_dirty {
                Some(range) => dirty_acc = union_dirty(dirty_acc, range),
                None => patch_valid = false,
            }
        }
        cur_pcm = Arc::new(next_pcm);
        cur_bpm = next_bpm;
        cur_anchor = next_anchor;
        cur_hash = next_hash;
        if prev_stack_hash == Some(cur_hash) {
            matched_prev = true;
            patch_valid = true;
            dirty_acc = None;
        }
        if staged.is_none_or(|s| s.editing_id != Some(edit.id)) && skip_edit_id.is_none() {
            new_layers.push(CachedLayer {
                prefix_hash: cur_hash,
                pcm: Arc::clone(&cur_pcm),
                canvas_bpm: cur_bpm,
                anchor_frame: cur_anchor,
            });
        }
    }

    // Keep cached layers for the committed prefix (not polluted by transient staging).
    if staged.is_none_or(|s| s.editing_id.is_none()) && skip_edit_id.is_none() {
        cache.layers.insert(clip_id, new_layers);
    } else {
        cache.layers.insert(clip_id, cached);
    }

    // If staging a brand-new stamp on top of the stack, apply it directly on `cur_pcm`.
    if let Some(stamp) = staged.filter(|s| s.editing_id.is_none()) {
        let op = stamp.as_op("__staged__".into());
        let (out, _, _, op_dirty) = apply_single_op(
            &cur_pcm,
            base_onsets,
            cur_bpm,
            cur_anchor,
            &op,
            &|_| Some((Arc::clone(&stamp.slice_pcm), Arc::clone(&stamp.slice_onsets))),
            cache,
            cancelled,
        )?;
        if matched_prev && patch_valid {
            match op_dirty {
                Some(range) => dirty_acc = union_dirty(dirty_acc, range),
                None => patch_valid = false,
            }
        }
        return Some(EvaluatedClipStack {
            pcm: Arc::new(out),
            stack_hash: cur_hash,
            dirty_range: if matched_prev && patch_valid { dirty_acc } else { None },
        });
    }

    Some(EvaluatedClipStack {
        pcm: cur_pcm,
        stack_hash: cur_hash,
        dirty_range: if matched_prev && patch_valid {
            dirty_acc.or(Some((0, 0)))
        } else {
            None
        },
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_single_op(
    input: &SourcePcm,
    base_onsets: &[u32],
    canvas_bpm: f64,
    anchor_frame: f64,
    op: &ClipEditOp,
    resolve_slice: &dyn Fn(&str) -> Option<(Arc<SourcePcm>, Arc<[u32]>)>,
    cache: &mut ClipEditCache,
    cancelled: &dyn Fn() -> bool,
) -> Option<(SourcePcm, f64, f64, Option<(usize, usize)>)> {
    match op {
        ClipEditOp::Warp { warp, render_bpm, crop_start_frame, crop_end_frame, .. } => {
            let rendered = render_warp_offline_cancellable(
                input,
                base_onsets,
                warp,
                *render_bpm,
                *crop_start_frame,
                *crop_end_frame,
                0.0,
                cancelled,
            )?;
            let sr = f64::from(input.sample_rate.max(1));
            let effective_bpm = warp.effective_sample_bpm(*render_bpm);
            let map = WarpMap::new(&warp.markers, warp.anchor_frame as f64, effective_bpm, sr);
            let start_beat = map.beat_at(*crop_start_frame as f64);
            let out_fpb = 60.0 / render_bpm.clamp(20.0, 400.0) * sr;
            let new_anchor = ((0.0 - start_beat) * out_fpb).max(0.0);
            Some((rendered, render_bpm.clamp(20.0, 400.0), new_anchor, None))
        }
        ClipEditOp::Reverse { range, edge, xfade_ms } => {
            let mut samples = input.samples.to_vec();
            let frames = samples.len() / 2;
            let dirty = if let Some((s, e)) = resolve_range(*range, frames, input.sample_rate, canvas_bpm, anchor_frame) {
                apply_reverse(&mut samples, input.sample_rate, s, e, *edge, *xfade_ms)
            } else {
                (0, 0)
            };
            Some((SourcePcm { samples: samples.into_boxed_slice(), sample_rate: input.sample_rate }, canvas_bpm, anchor_frame, Some(dirty)))
        }
        ClipEditOp::Silence { range, edge, xfade_ms } => {
            let mut samples = input.samples.to_vec();
            let frames = samples.len() / 2;
            let dirty = if let Some((s, e)) = resolve_range(*range, frames, input.sample_rate, canvas_bpm, anchor_frame) {
                apply_silence(&mut samples, input.sample_rate, s, e, *edge, *xfade_ms)
            } else {
                (0, 0)
            };
            Some((SourcePcm { samples: samples.into_boxed_slice(), sample_rate: input.sample_rate }, canvas_bpm, anchor_frame, Some(dirty)))
        }
        ClipEditOp::Gain { range, gain_db, xfade_ms } => {
            let mut samples = input.samples.to_vec();
            let frames = samples.len() / 2;
            let dirty = if let Some((s, e)) = resolve_range(*range, frames, input.sample_rate, canvas_bpm, anchor_frame) {
                apply_gain(&mut samples, input.sample_rate, s, e, *gain_db, *xfade_ms);
                (s, e)
            } else {
                (0, 0)
            };
            Some((SourcePcm { samples: samples.into_boxed_slice(), sample_rate: input.sample_rate }, canvas_bpm, anchor_frame, Some(dirty)))
        }
        ClipEditOp::Fade { range, direction, curve } => {
            let mut samples = input.samples.to_vec();
            let frames = samples.len() / 2;
            let dirty = if let Some((s, e)) = resolve_range(*range, frames, input.sample_rate, canvas_bpm, anchor_frame) {
                apply_fade(&mut samples, s, e, *direction, *curve);
                (s, e)
            } else {
                (0, 0)
            };
            Some((SourcePcm { samples: samples.into_boxed_slice(), sample_rate: input.sample_rate }, canvas_bpm, anchor_frame, Some(dirty)))
        }
        ClipEditOp::PasteMix { at, slice_source, gain_db, pan, transpose, reversed, fade_in_ms, fade_out_ms, cut_range, cut_edge, trim_start, trim_end, warp_mode, slice_bpm, .. } => {
            let mut samples = input.samples.to_vec();
            let frames = samples.len() / 2;
            let mut dirty: Option<(usize, usize)> = None;
            if let Some(range) = cut_range {
                if let Some((s, e)) = resolve_range(*range, frames, input.sample_rate, canvas_bpm, anchor_frame) {
                    let cut_dirty = apply_silence(&mut samples, input.sample_rate, s, e, cut_edge.unwrap_or(EdgeMode::MicroFade), 3.0);
                    dirty = union_dirty(dirty, cut_dirty);
                }
            }
            if let Some((slice, slice_onsets)) = resolve_slice(slice_source) {
                let at_frame = resolve_edit_pos(*at, input.sample_rate, canvas_bpm, anchor_frame).round() as usize;
                let paste_dirty = apply_paste_mix(
                    &mut samples,
                    input.sample_rate,
                    canvas_bpm,
                    at_frame,
                    &slice,
                    &slice_onsets,
                    *warp_mode,
                    *slice_bpm,
                    *gain_db,
                    *pan,
                    *transpose,
                    *reversed,
                    *fade_in_ms,
                    *fade_out_ms,
                    *trim_start,
                    *trim_end,
                    cache,
                    cancelled,
                )?;
                dirty = union_dirty(dirty, paste_dirty);
            }
            Some((SourcePcm { samples: samples.into_boxed_slice(), sample_rate: input.sample_rate }, canvas_bpm, anchor_frame, Some(dirty.unwrap_or((0, 0)))))
        }
        ClipEditOp::PasteOverwrite { at, slice_source, gain_db, pan, transpose, reversed, edge, xfade_ms, trim_start, trim_end, warp_mode, slice_bpm, .. } => {
            let mut samples = input.samples.to_vec();
            let mut dirty = (0, 0);
            if let Some((slice, slice_onsets)) = resolve_slice(slice_source) {
                let at_frame = resolve_edit_pos(*at, input.sample_rate, canvas_bpm, anchor_frame).round() as usize;
                dirty = apply_paste_overwrite(
                    &mut samples,
                    input.sample_rate,
                    canvas_bpm,
                    at_frame,
                    &slice,
                    &slice_onsets,
                    *warp_mode,
                    *slice_bpm,
                    *gain_db,
                    *pan,
                    *transpose,
                    *reversed,
                    *edge,
                    *xfade_ms,
                    *trim_start,
                    *trim_end,
                    cache,
                    cancelled,
                )?;
            }
            Some((SourcePcm { samples: samples.into_boxed_slice(), sample_rate: input.sample_rate }, canvas_bpm, anchor_frame, Some(dirty)))
        }
        ClipEditOp::Duplicate { range, edge, xfade_ms } => {
            let frames = input.frames();
            let samples = if let Some((s, e)) = resolve_range(*range, frames, input.sample_rate, canvas_bpm, anchor_frame) {
                apply_duplicate(&input.samples, input.sample_rate, s, e, *edge, *xfade_ms)
            } else {
                input.samples.to_vec()
            };
            Some((SourcePcm { samples: samples.into_boxed_slice(), sample_rate: input.sample_rate }, canvas_bpm, anchor_frame, None))
        }
    }
}

/// Peak magnitude inside `[start, end)` frames, used to compute Normalize dB.
pub fn region_peak(pcm: &SourcePcm, start_frame: usize, end_frame: usize) -> f32 {
    let frames = pcm.frames();
    let s = start_frame.min(frames);
    let e = end_frame.min(frames);
    if e <= s {
        return 0.0;
    }
    pcm.samples[s * 2..e * 2].iter().fold(0.0f32, |acc, &v| acc.max(v.abs()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instruments::warp_map::WarpMarker;

    fn ramp_pcm(frames: usize, sample_rate: u32) -> Arc<SourcePcm> {
        let mut samples = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let v = i as f32 / frames.max(1) as f32;
            samples.push(v);
            samples.push(-v);
        }
        Arc::new(SourcePcm { samples: samples.into_boxed_slice(), sample_rate })
    }

    #[test]
    fn reverse_hard_cut_reverses_exact_span_and_leaves_neighbors_untouched() {
        let base = ramp_pcm(100, 1000);
        let edits = vec![ClipEdit {
            id: 1,
            bypassed: false,
            op: ClipEditOp::Reverse {
                range: EditRange { start: EditPos::Frames { frame: 20.0 }, end: EditPos::Frames { frame: 50.0 } },
                edge: EdgeMode::HardCut,
                xfade_ms: 0.0,
            },
        }];
        let mut cache = ClipEditCache::default();
        let out = evaluate_clip_stack(AudioClipId(1), &base, &[], 120.0, 0.0, &edits, None, &|_| None, &mut cache);
        assert_eq!(out.samples[19 * 2], base.samples[19 * 2]);
        assert_eq!(out.samples[50 * 2], base.samples[50 * 2]);
        assert!((out.samples[20 * 2] - base.samples[49 * 2]).abs() < 1e-6);
        assert!((out.samples[49 * 2] - base.samples[20 * 2]).abs() < 1e-6);
        // Second reverse restores identity.
        let mut double = edits.clone();
        double.push(ClipEdit { id: 2, bypassed: false, op: edits[0].op.clone() });
        let restored = evaluate_clip_stack(AudioClipId(1), &base, &[], 120.0, 0.0, &double, None, &|_| None, &mut cache);
        assert_eq!(restored.samples, base.samples);
    }

    #[test]
    fn paste_mix_adds_slice_at_beat_position_and_respects_pitch_and_gain() {
        let sr = 1000;
        // At 120 BPM, 1 beat = 500 frames.
        let base = Arc::new(SourcePcm { samples: vec![0.25f32; 2000 * 2].into_boxed_slice(), sample_rate: sr });
        let kick = Arc::new(SourcePcm { samples: vec![0.5f32; 100 * 2].into_boxed_slice(), sample_rate: sr });
        let edits = vec![ClipEdit {
            id: 1,
            bypassed: false,
            op: ClipEditOp::PasteMix {
                at: EditPos::Beats { beat: 1.0 },
                slice_source: "samples/kick.wav".into(),
                label: "kick".into(),
                gain_db: 0.0,
                pan: 0.0,
                transpose: -12.0, // half speed -> 200 frames long
                reversed: false,
                fade_in_ms: 0.0,
                fade_out_ms: 0.0,
                cut_range: None,
                cut_edge: None,
                trim_start: 0.0,
                trim_end: 1.0,
                warp_mode: SliceWarpMode::Off,
                slice_bpm: None,
            },
        }];
        let mut cache = ClipEditCache::default();
        let out = evaluate_clip_stack(
            AudioClipId(7),
            &base,
            &[],
            120.0,
            0.0,
            &edits,
            None,
            &|s| (s == "samples/kick.wav").then(|| (Arc::clone(&kick), Arc::from([]))),
            &mut cache,
        );
        // Frame 499 (before beat 1) untouched; frame 550 inside stretched kick = 0.25 + 0.5 = 0.75; frame 700 untouched.
        assert!((out.samples[499 * 2] - 0.25).abs() < 1e-5);
        assert!((out.samples[550 * 2] - 0.75).abs() < 1e-5);
        assert!((out.samples[695 * 2] - 0.75).abs() < 1e-5);
        assert!((out.samples[700 * 2] - 0.25).abs() < 1e-5);
    }

    #[test]
    fn fold_warp_preserves_loop_brace_and_resets_top_warp_to_identity() {
        let mut clip = AudioClip::new(AudioClipId(1), "samples/vocal.wav");
        clip.warp = RegionWarp {
            enabled: true,
            mode: WarpMode::Beats,
            sample_bpm: Some(60.0), // 1 beat = 1000 frames at 1000 Hz
            anchor_frame: 100,
            preserve: 4,
            fill: 1,
            decay: 0.82,
            markers: vec![
                WarpMarker { frame: 100.0, beat: 0.0 },
                WarpMarker { frame: 1100.0, beat: 1.0 },
            ],
        };
        clip.start_frame = 100;
        clip.loop_start = 100;
        clip.loop_end = 1100;
        assert!(!is_identity_warp(&clip.warp, 120.0));

        // Folding at 120 BPM (1 beat = 500 frames at 1000 Hz):
        // Old beat 0 (frame 100) maps to 50 frames (since frame 0 is beat -0.1 = -50 frames -> shifted to 0, anchor = 50).
        let (folded, cropped) = fold_warp_if_needed(&mut clip, 2100, 1000, 120.0, None);
        assert!(folded);
        assert!(!cropped);
        assert_eq!(clip.edits.len(), 1);
        assert!(is_identity_warp(&clip.warp, 120.0));
        assert!(clip.warp.markers.is_empty());
        assert_eq!(clip.warp.decay, 0.0);
        // Loop length was 1 beat (1000 frames at 60 BPM) -> now 1 beat (500 frames at 120 BPM).
        assert_eq!(clip.loop_end - clip.loop_start, 500);
        assert_eq!(clip.warp.anchor_frame, 50);
    }

    #[test]
    fn historical_warp_decay_edit_reevaluates_downstream_paste_mix() {
        let sr = 4000;
        let base = Arc::new(SourcePcm { samples: vec![0.5f32; sr as usize * 2].into_boxed_slice(), sample_rate: sr });
        let kick = Arc::new(SourcePcm { samples: vec![0.4f32; 200 * 2].into_boxed_slice(), sample_rate: sr });
        let make_edits = |decay: f32| {
            vec![
                ClipEdit {
                    id: 1,
                    bypassed: false,
                    op: ClipEditOp::Warp {
                        warp: RegionWarp {
                            enabled: true,
                            mode: WarpMode::Beats,
                            sample_bpm: Some(120.0),
                            anchor_frame: 0,
                            preserve: 2, // 1/8 note
                            fill: 1,
                            decay,
                            markers: Vec::new(),
                        },
                        render_bpm: 120.0,
                        source_frames: sr as u64,
                        crop_start_frame: 0,
                        crop_end_frame: 0,
                    },
                },
                ClipEdit {
                    id: 2,
                    bypassed: false,
                    op: ClipEditOp::PasteMix {
                        at: EditPos::Beats { beat: 0.5 },
                        slice_source: "kick".into(),
                        label: "kick".into(),
                        gain_db: 0.0,
                        pan: 0.0,
                        transpose: 0.0,
                        reversed: false,
                        fade_in_ms: 0.0,
                        fade_out_ms: 0.0,
                        cut_range: None,
                        cut_edge: None,
                        trim_start: 0.0,
                        trim_end: 1.0,
                        warp_mode: SliceWarpMode::Off,
                        slice_bpm: None,
                    },
                },
            ]
        };
        let mut cache = ClipEditCache::default();
        let high_decay = evaluate_clip_stack(
            AudioClipId(9),
            &base,
            &[],
            120.0,
            0.0,
            &make_edits(0.95),
            None,
            &|_| Some((Arc::clone(&kick), Arc::from([]))),
            &mut cache,
        );
        let low_decay = evaluate_clip_stack(
            AudioClipId(9),
            &base,
            &[],
            120.0,
            0.0,
            &make_edits(0.0),
            None,
            &|_| Some((Arc::clone(&kick), Arc::from([]))),
            &mut cache,
        );
        // At beat 0.5 (frame 1000), kick is still present in both, while vocal energy differs outside the kick.
        let energy = |pcm: &SourcePcm, from: usize, to: usize| -> f32 {
            pcm.samples[from * 2..to * 2].iter().map(|v| v * v).sum()
        };
        assert!(energy(&low_decay, 500, 900) > energy(&high_decay, 500, 900) * 1.2);
        // Kick peak added cleanly at frame 1050 even under high decay.
        assert!(high_decay.samples[1050 * 2] >= 0.39);
    }

    #[test]
    fn paste_mix_per_slice_warp_stretches_independently_of_host_clip_warp() {
        let sr = 1000;
        // 2-second silent canvas at 120 BPM.
        let base = Arc::new(SourcePcm { samples: vec![0.0f32; 2000 * 2].into_boxed_slice(), sample_rate: sr });
        // 500-frame (0.5 s) slice: at 240 BPM on a 120 BPM canvas, Beats/Repitch stretches it 2x to 1000 frames.
        let slice = Arc::new(SourcePcm { samples: vec![0.5f32; 500 * 2].into_boxed_slice(), sample_rate: sr });
        let make = |warp_mode: SliceWarpMode, slice_bpm: Option<f32>| {
            vec![ClipEdit {
                id: 1,
                bypassed: false,
                op: ClipEditOp::PasteMix {
                    at: EditPos::Frames { frame: 0.0 },
                    slice_source: "slice".into(),
                    label: "loop".into(),
                    gain_db: 0.0,
                    pan: 0.0,
                    transpose: 0.0,
                    reversed: false,
                    fade_in_ms: 0.0,
                    fade_out_ms: 0.0,
                    cut_range: None,
                    cut_edge: None,
                    trim_start: 0.0,
                    trim_end: 1.0,
                    warp_mode,
                    slice_bpm,
                },
            }]
        };
        let mut cache = ClipEditCache::default();
        let off = evaluate_clip_stack(
            AudioClipId(11),
            &base,
            &[],
            120.0,
            0.0,
            &make(SliceWarpMode::Off, Some(240.0)),
            None,
            &|_| Some((Arc::clone(&slice), Arc::from([]))),
            &mut cache,
        );
        // Off: natural 500 frames (frame 450 audible, frame 600 silent).
        assert!(off.samples[450 * 2].abs() > 0.4);
        assert!(off.samples[600 * 2].abs() < 1e-5);

        let beats = evaluate_clip_stack(
            AudioClipId(12),
            &base,
            &[],
            120.0,
            0.0,
            &make(SliceWarpMode::Beats, Some(240.0)),
            None,
            &|_| Some((Arc::clone(&slice), Arc::from([]))),
            &mut cache,
        );
        // Beats @ 240 BPM on 120 BPM canvas -> 2x length (1000 frames: frame 900 audible, frame 1050 silent).
        assert!(beats.samples[900 * 2].abs() > 0.25);
        assert!(beats.samples[1050 * 2].abs() < 1e-5);

        let complex = evaluate_clip_stack(
            AudioClipId(14),
            &base,
            &[],
            120.0,
            0.0,
            &make(SliceWarpMode::Complex, Some(240.0)),
            None,
            &|_| Some((Arc::clone(&slice), Arc::from([]))),
            &mut cache,
        );
        // Complex @ 240 BPM on 120 BPM canvas -> 2x length (1000 frames: audible in [500..1000), silent past 1000).
        let complex_second_half_peak = (500..1000)
            .map(|i| complex.samples[i * 2].abs())
            .fold(0.0_f32, f32::max);
        assert!(complex_second_half_peak > 0.15, "peak={complex_second_half_peak}");
        assert!(complex.samples[1050 * 2].abs() < 1e-5);

        let repitch = evaluate_clip_stack(
            AudioClipId(13),
            &base,
            &[],
            120.0,
            0.0,
            &make(SliceWarpMode::Repitch, Some(240.0)),
            None,
            &|_| Some((Arc::clone(&slice), Arc::from([]))),
            &mut cache,
        );
        assert!(repitch.samples[900 * 2].abs() > 0.4);
        assert!(repitch.samples[1050 * 2].abs() < 1e-5);
    }
}
