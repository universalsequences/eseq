//! Warp markers: the map between an audio source's frames and the clip's
//! beats (docs/warp-markers-spec.md §3).
//!
//! With fewer than two markers the map is one line, the warp's uniform
//! tempo: `sample_bpm` through `anchor_frame` (beat 0), or through the one
//! marker. With two or more it is piecewise linear between neighbouring
//! markers, and before the first and after the last the audio plays at
//! `sample_bpm` again, so moving a marker re-stretches only the two
//! segments beside it. Beats count from the clip's 1.1.1.
//!
//! Everything here is allocation-free, so the audio thread maps through a
//! borrowed [`WarpMap`] every frame.

use serde::{Deserialize, Serialize};

use super::warp_grid;

/// A source frame pinned to a beat of the clip.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct WarpMarker {
    pub frame: f64,
    pub beat: f64,
}

/// The least beat between two markers (a 1/1024 note).
const MIN_BEAT_GAP: f64 = 1.0 / 256.0;

/// Sort `markers` by beat and drop any that would make the map fold back
/// or degenerate: non-finite ones, and ones less than a frame or
/// [`MIN_BEAT_GAP`] past the last one kept.
pub fn normalize_markers(markers: &mut Vec<WarpMarker>) {
    markers.retain(|marker| marker.frame.is_finite() && marker.beat.is_finite() && marker.frame >= 0.0);
    markers.sort_by(|a, b| a.beat.total_cmp(&b.beat));
    let mut kept: Vec<WarpMarker> = Vec::with_capacity(markers.len());
    for &marker in markers.iter() {
        if kept.last().is_none_or(|last| marker.beat > last.beat + MIN_BEAT_GAP && marker.frame >= last.frame + 1.0) {
            kept.push(marker);
        }
    }
    *markers = kept;
}

/// `x` folded back into `window` `[start, end)` once it reaches the end
/// (what came before the window plays once; a loop then repeats it).
pub fn fold_past_end(x: f64, window: Option<(f64, f64)>) -> f64 {
    match window {
        Some((start, end)) if end > start && x >= end => start + (x - end).rem_euclid(end - start),
        _ => x,
    }
}

/// A fingerprint of `markers`, so their edits are told apart cheaply
/// (republishing a session clip, resetting a region's warp voice).
pub fn markers_key(markers: &[WarpMarker]) -> u64 {
    markers.iter().fold(markers.len() as u64, |key, marker| {
        (key.rotate_left(17) ^ marker.frame.to_bits()).rotate_left(17) ^ marker.beat.to_bits()
    })
}

/// The beat↔frame map of one warp, borrowed.
#[derive(Clone, Copy, Debug)]
pub struct WarpMap<'a> {
    markers: &'a [WarpMarker],
    /// The uniform line: frame of beat 0, frames per beat, and its tempo.
    anchor: f64,
    frames_per_beat: f64,
    bpm: f64,
}

impl<'a> WarpMap<'a> {
    /// `markers` must be normalized ([`normalize_markers`]). With two or
    /// more, `anchor_frame` is unused and `sample_bpm` is the tempo past
    /// the end markers.
    pub fn new(markers: &'a [WarpMarker], anchor_frame: f64, sample_bpm: f64, source_rate: f64) -> Self {
        let bpm = sample_bpm.clamp(20.0, 400.0);
        let frames_per_beat = 60.0 / bpm * source_rate.max(1.0);
        let anchor = match markers {
            [only] => only.frame - only.beat * frames_per_beat,
            _ => anchor_frame,
        };
        Self { markers, anchor, frames_per_beat, bpm }
    }

    /// The map is one line (fewer than two markers): `(frame of beat 0,
    /// frames per beat)`.
    pub fn line(&self) -> Option<(f64, f64)> {
        (self.markers.len() < 2).then_some((self.anchor, self.frames_per_beat))
    }

    /// Where `at` falls, where `key` reads a marker's beat or frame: past
    /// an end marker (which the uniform tempo carries on from), or in the
    /// segment between two markers.
    fn locate(&self, key: impl Fn(&WarpMarker) -> f64, at: f64) -> Located {
        let (first, last) = (self.markers[0], self.markers[self.markers.len() - 1]);
        if at < key(&first) {
            return Located::Outside(first);
        }
        if at > key(&last) {
            return Located::Outside(last);
        }
        let i = self.markers.partition_point(|marker| key(marker) <= at).clamp(1, self.markers.len() - 1);
        Located::Between(self.markers[i - 1], self.markers[i])
    }

    /// The source frame at `beat`.
    pub fn frame_at(&self, beat: f64) -> f64 {
        if let Some((anchor, fpb)) = self.line() {
            return anchor + beat * fpb;
        }
        match self.locate(|marker| marker.beat, beat) {
            Located::Outside(end) => end.frame + (beat - end.beat) * self.frames_per_beat,
            Located::Between(a, b) => a.frame + (beat - a.beat) * (b.frame - a.frame) / (b.beat - a.beat),
        }
    }

    /// The beat at source frame `frame`.
    pub fn beat_at(&self, frame: f64) -> f64 {
        if let Some((anchor, fpb)) = self.line() {
            return (frame - anchor) / fpb;
        }
        match self.locate(|marker| marker.frame, frame) {
            Located::Outside(end) => end.beat + (frame - end.frame) / self.frames_per_beat,
            Located::Between(a, b) => a.beat + (frame - a.frame) * (b.beat - a.beat) / (b.frame - a.frame),
        }
    }

    /// Source frames per beat at `beat` (the segment's slope).
    pub fn frames_per_beat_at(&self, beat: f64) -> f64 {
        if let Some((_, fpb)) = self.line() {
            return fpb;
        }
        match self.locate(|marker| marker.beat, beat) {
            Located::Outside(_) => self.frames_per_beat,
            Located::Between(a, b) => (b.frame - a.frame) / (b.beat - a.beat),
        }
    }

    /// The tempo the audio plays at around `beat`, in BPM of the source
    /// (what `sample_bpm` is for a uniform warp).
    pub fn bpm_at(&self, beat: f64, source_rate: f64) -> f64 {
        if self.line().is_some() {
            return self.bpm;
        }
        60.0 * source_rate.max(1.0) / self.frames_per_beat_at(beat).max(1e-9)
    }

    /// The next Beats segment boundary after `after_frame`: the grid of
    /// `preserve` in beats mapped to frames, transient-snapped like
    /// [`warp_grid::next_segment_boundary`] (which this is, for a line).
    pub fn next_segment_boundary(&self, after_frame: f64, source_rate: f64, preserve: i32, onsets: &[u32]) -> f64 {
        if let Some((anchor, _)) = self.line() {
            return warp_grid::next_segment_boundary(after_frame, anchor, self.bpm, source_rate, preserve, onsets);
        }
        let div = warp_grid::beats_per_division(preserve);
        // The first grid point past half a frame on; float rounding can put
        // it a hair short, and then the next one is past it (markers are
        // at least a frame and 1/256 beat apart).
        let k = (self.beat_at(after_frame + 0.5) / div).floor() + 1.0;
        let mut boundary = self.frame_at(k * div);
        if boundary <= after_frame + 0.5 {
            boundary = self.frame_at((k + 1.0) * div);
        }
        warp_grid::snap_to_onset_after(boundary, after_frame, source_rate, preserve, onsets)
    }
}

/// Where a beat or frame falls on a map of two or more markers.
enum Located {
    Outside(WarpMarker),
    Between(WarpMarker, WarpMarker),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marker(frame: f64, beat: f64) -> WarpMarker {
        WarpMarker { frame, beat }
    }

    #[test]
    fn without_two_markers_the_map_is_the_uniform_line() {
        // 120 BPM at 48 kHz: 24 000 frames a beat.
        let map = WarpMap::new(&[], 1_000.0, 120.0, 48_000.0);
        assert_eq!(map.frame_at(2.0), 49_000.0);
        assert_eq!(map.beat_at(49_000.0), 2.0);
        // One marker moves the line through it.
        let one = [marker(30_000.0, 1.0)];
        let map = WarpMap::new(&one, 1_000.0, 120.0, 48_000.0);
        assert_eq!(map.frame_at(1.0), 30_000.0);
        assert_eq!(map.frame_at(2.0), 54_000.0);
        assert_eq!(map.line(), Some((6_000.0, 24_000.0)));
    }

    #[test]
    fn markers_map_piecewise_and_return_to_the_warp_tempo_past_the_ends() {
        // Beat 0 at frame 0, beat 4 at 96 000 (120 BPM), beat 8 at
        // 240 000 (the second bar slower: 36 000 frames a beat).
        let markers = [marker(0.0, 0.0), marker(96_000.0, 4.0), marker(240_000.0, 8.0)];
        let map = WarpMap::new(&markers, 0.0, 120.0, 48_000.0);
        assert_eq!(map.frame_at(2.0), 48_000.0);
        assert_eq!(map.frame_at(6.0), 168_000.0);
        assert_eq!(map.beat_at(168_000.0), 6.0);
        assert_eq!(map.frames_per_beat_at(6.0), 36_000.0);
        assert!((map.bpm_at(6.0, 48_000.0) - 80.0).abs() < 1e-9);
        // Past the ends, the warp's own 120 BPM, not the end segments'.
        assert_eq!(map.frame_at(-1.0), -24_000.0);
        assert_eq!(map.frame_at(9.0), 264_000.0);
        assert_eq!(map.beat_at(264_000.0), 9.0);
        assert_eq!(map.frames_per_beat_at(9.0), 24_000.0);
        assert!((map.bpm_at(9.0, 48_000.0) - 120.0).abs() < 1e-9);
    }

    #[test]
    fn moving_an_inner_marker_leaves_the_audio_past_the_last_alone() {
        let before = [marker(0.0, 0.0), marker(48_000.0, 2.0), marker(96_000.0, 4.0)];
        let after = [marker(0.0, 0.0), marker(48_000.0, 3.0), marker(96_000.0, 4.0)];
        let (before, after) = (WarpMap::new(&before, 0.0, 120.0, 48_000.0), WarpMap::new(&after, 0.0, 120.0, 48_000.0));
        assert_ne!(before.frame_at(3.5), after.frame_at(3.5), "the segments beside it re-stretch");
        for beat in [-2.0, 4.0, 5.0, 12.0] {
            assert_eq!(before.frame_at(beat), after.frame_at(beat), "beat {beat}");
        }
    }

    #[test]
    fn grid_boundaries_follow_the_markers() {
        let markers = [marker(0.0, 0.0), marker(96_000.0, 4.0), marker(240_000.0, 8.0)];
        let map = WarpMap::new(&markers, 0.0, 120.0, 48_000.0);
        // Quarter notes: 24 000 frames apart in bar 1, 36 000 in bar 2.
        let quarter = warp_grid::PRESERVE_1_4;
        assert_eq!(map.next_segment_boundary(0.0, 48_000.0, quarter, &[]), 24_000.0);
        assert_eq!(map.next_segment_boundary(96_000.0, 48_000.0, quarter, &[]), 132_000.0);
        assert_eq!(map.next_segment_boundary(131_999.0, 48_000.0, quarter, &[]), 132_000.0);
        assert_eq!(map.next_segment_boundary(132_000.0, 48_000.0, quarter, &[]), 168_000.0);
        // Transients snap the mapped sixteenth grid to an onset nearby.
        let sixteenth = map.next_segment_boundary(96_000.0, 48_000.0, warp_grid::PRESERVE_TRANSIENTS, &[105_500]);
        assert_eq!(sixteenth, 105_500.0, "9 000 frames after the bar line, the onset 500 later");
    }

    #[test]
    fn a_line_map_matches_the_uniform_grid() {
        let map = WarpMap::new(&[], 777.0, 97.0, 44_100.0);
        for after in [0.0, 5_000.0, 123_456.0] {
            for preserve in 0..=6 {
                assert_eq!(
                    map.next_segment_boundary(after, 44_100.0, preserve, &[]),
                    warp_grid::next_segment_boundary(after, 777.0, 97.0, 44_100.0, preserve, &[]),
                );
            }
        }
    }

    #[test]
    fn normalizing_drops_markers_that_would_fold_the_map() {
        let mut markers = vec![
            marker(50.0, 2.0),
            marker(10.0, 0.0),
            marker(40.0, 3.0),
            marker(f64::NAN, 4.0),
            marker(90.0, 5.0),
            marker(90.5, 6.0),
            marker(200.0, 5.001),
        ];
        normalize_markers(&mut markers);
        assert_eq!(markers, vec![marker(10.0, 0.0), marker(50.0, 2.0), marker(90.0, 5.0)], "folds, NaN, under a frame or 1/256 beat apart");
    }
}
