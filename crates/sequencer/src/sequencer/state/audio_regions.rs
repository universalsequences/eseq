//! Audio regions on the arrangement (docs/audio-tracks-spec.md §9).
//!
//! An audio track's lane is a sorted, non-overlapping list of regions, each
//! playing a span of one immutable source file at its native speed (warp
//! off). Regions live in `ProjectArrangement` beside the clip lanes so they
//! share its validation, undo patches and track remaps, and take their ids
//! from the same `ClipId` allocator so arrangement selection addresses clips
//! and regions alike. They are never compiled into song rows: the region
//! player reads them directly (`app::audio_tracks`).

use super::*;
use crate::instruments::warp_map::{fold_past_end, normalize_markers, WarpMap, WarpMarker};

/// Identity of an immutable audio source owned by the project. Allocated
/// from `ProjectArrangement::next_audio_source_id`, never reused.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AudioSourceId(pub u64);

/// What the project knows about one source file without decoding it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioSourceMeta {
    /// File name inside the project's audio folder (`<sha256>.wav`).
    pub file: String,
    /// Display name (the dropped sample's title).
    pub name: String,
    pub sample_rate: u32,
    /// Channel count of the original file; playback is always stereo.
    pub channels: u16,
    pub frames: u64,
}

impl AudioSourceMeta {
    pub fn duration_seconds(&self) -> f64 {
        self.frames as f64 / self.sample_rate.max(1) as f64
    }
}

/// Stereo channel routing applied non-destructively per audio region
/// (docs/audio-tracks-daw-parity-spec.md §2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ChannelMode {
    #[default]
    Stereo,
    Mono,
    Left,
    Right,
    Swap,
}

impl ChannelMode {
    pub fn apply(self, left: f32, right: f32) -> (f32, f32) {
        match self {
            Self::Stereo => (left, right),
            Self::Mono => {
                let mono = 0.5 * (left + right);
                (mono, mono)
            }
            Self::Left => (left, left),
            Self::Right => (right, right),
            Self::Swap => (right, left),
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "stereo" => Some(Self::Stereo),
            "mono" => Some(Self::Mono),
            "left" | "l" => Some(Self::Left),
            "right" | "r" => Some(Self::Right),
            "swap" => Some(Self::Swap),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Stereo => "stereo",
            Self::Mono => "mono",
            Self::Left => "left",
            Self::Right => "right",
            Self::Swap => "swap",
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Self::Stereo
    }
}

/// Time-stretching mode for a warped [`AudioRegion`]
/// (docs/audio-tracks-daw-parity-spec.md §3.2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WarpMode {
    #[default]
    Beats,
    Complex,
    ComplexPro,
    Repitch,
}

impl WarpMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "beats" => Some(Self::Beats),
            "complex" => Some(Self::Complex),
            "complex-pro" | "complex_pro" | "complex pro" | "pro" => Some(Self::ComplexPro),
            "repitch" | "re-pitch" => Some(Self::Repitch),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Beats => "beats",
            Self::Complex => "complex",
            Self::ComplexPro => "complex-pro",
            Self::Repitch => "repitch",
        }
    }
}

fn default_warp_preserve() -> i32 {
    crate::instruments::warp_grid::PRESERVE_TRANSIENTS
}

fn default_warp_fill() -> i32 {
    crate::instruments::beats_warp::FILL_LOOP
}

/// Non-destructive warp settings on an [`AudioRegion`].
///
/// Uniform `sample_bpm` + `anchor_frame` ship in P3; all beat↔frame math
/// routes through [`AudioRegion::source_frames_per_beat`] /
/// [`AudioRegion::source_frame_delta`] so piecewise-linear warp markers (P8)
/// can slot into the same seam without rewriting playback or editing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RegionWarp {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub mode: WarpMode,
    /// Detected or user-edited native tempo of the audio source (20..=400 BPM).
    /// `None` uses the project BPM until initialized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_bpm: Option<f32>,
    /// Source frame of the downbeat anchor for the Beats grid.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub anchor_frame: u64,
    /// `warp_grid::PRESERVE_*` (0..=6; default 6 = Transients).
    #[serde(default = "default_warp_preserve")]
    pub preserve: i32,
    /// `beats_warp::FILL_*` (0 = Off, 1 = Loop, 2 = PingPong; default 1 = Loop).
    #[serde(default = "default_warp_fill")]
    pub fill: i32,
    /// Beats-mode segment transient envelope decay (0.0..=1.0).
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub decay: f32,
    /// Warp markers (docs/warp-markers-spec.md §3), normalized: with two or
    /// more the beat↔frame map is piecewise between them; with fewer it is
    /// `sample_bpm` through `anchor_frame` (or the one marker).
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "deserialize_markers")]
    pub markers: Vec<WarpMarker>,
}

/// Markers as saved, normalized: a hand-edited or older file never hands
/// the players a map that folds back.
fn deserialize_markers<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<WarpMarker>, D::Error> {
    let mut markers = Vec::<WarpMarker>::deserialize(deserializer)?;
    normalize_markers(&mut markers);
    Ok(markers)
}

impl Default for RegionWarp {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: WarpMode::Beats,
            sample_bpm: None,
            anchor_frame: 0,
            preserve: default_warp_preserve(),
            fill: default_warp_fill(),
            decay: 0.0,
            markers: Vec::new(),
        }
    }
}

impl RegionWarp {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The beat↔frame map at `project_bpm` (which a warp with no tempo
    /// follows) for a source at `source_rate`.
    pub fn map(&self, project_bpm: f64, source_rate: f64) -> WarpMap<'_> {
        WarpMap::new(&self.markers, self.anchor_frame as f64, self.effective_sample_bpm(project_bpm), source_rate)
    }

    /// Effective native BPM of the sample, clamped to `[20, 400]`.
    pub fn effective_sample_bpm(&self, project_bpm: f64) -> f64 {
        self.sample_bpm
            .filter(|bpm| bpm.is_finite() && *bpm > 0.0)
            .map(|bpm| (bpm as f64).clamp(20.0, 400.0))
            .unwrap_or_else(|| project_bpm.clamp(20.0, 400.0))
    }
}

/// One region on an audio lane: over `[start_beat, end_beat)` the track plays
/// its source from `source_offset` at native speed, repitched by `transpose`
/// (warp off: pitch and speed move together). A looping region jumps back to
/// `loop_start` whenever it reaches `loop_end`, so extending it repeats the
/// loop; otherwise a span longer than the audio left plays silence past the
/// end, as a tempo change can produce.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioRegion {
    /// Drawn from the same allocator as `ArrClip::id`.
    pub id: ClipId,
    pub source: AudioSourceId,
    pub start_beat: f64,
    /// Exclusive; must be `> start_beat`.
    pub end_beat: f64,
    /// Source frame heard at `start_beat`.
    #[serde(default)]
    pub source_offset: u64,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub gain_db: f32,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub fade_in_seconds: f32,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub fade_out_seconds: f32,
    /// Fade shapes, -1..1: 0 is linear, positive bows the curve up (a fast
    /// rise, a late drop), negative down ([`fade_shape`]).
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub fade_in_curve: f32,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub fade_out_curve: f32,
    /// The crossfade this region makes with the region ending exactly where
    /// it starts: seconds of the window before its start (this region's
    /// audio from before `source_offset` fades in under the other's tail)
    /// and after it (the other region's audio past its end fades out over
    /// this one's head). Inert while nothing abuts it; see
    /// [`crossfade_window`].
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub crossfade_pre_seconds: f32,
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub crossfade_post_seconds: f32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    /// Semitones; speed scales by `2^(transpose/12)`.
    #[serde(default, skip_serializing_if = "is_zero_f32")]
    pub transpose: f32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub loop_enabled: bool,
    /// The loop window in source frames, `[loop_start, loop_end)`; read only
    /// while `loop_enabled`.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub loop_start: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub loop_end: u64,
    /// Parameter values this region locks while it plays, like step p-locks
    /// (eseq-a921): the track's one fx/mixer state otherwise. At most one
    /// lock per target.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locks: Vec<RegionLock>,
    /// Optional per-clip display name; overrides `AudioSourceMeta::name` when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Non-destructive reverse playback across the region's active window.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reversed: bool,
    /// Non-destructive phase / polarity inversion (`-1` multiplier).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub polarity_invert: bool,
    /// Non-destructive stereo channel mode (`Stereo`, `Mono`, `Left`, `Right`, `Swap`).
    #[serde(default, skip_serializing_if = "ChannelMode::is_default")]
    pub channel_mode: ChannelMode,
    /// Non-destructive time-stretching (Warp: Beats / Re-Pitch).
    #[serde(default, skip_serializing_if = "RegionWarp::is_default")]
    pub warp: RegionWarp,
}

/// What a region lock sets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum RegionLockTarget {
    /// A parameter of the track's effect at `slot`. `effect` is that slot's
    /// effect id when the lock was made: a slot now holding another effect
    /// leaves the lock inert rather than writing into the wrong device.
    Effect { slot: u16, effect: String, param: u16 },
}

/// What the effect knobs show for region locks (eseq-a921): the regions
/// selected for locking, the locks of the first of them, and every effect
/// parameter some region of each audio track locks. Entries are validated
/// against the effect each slot holds now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioLockView {
    /// `(track, regions)`: an effect edit on `track` locks these regions.
    pub selection: Option<(usize, Vec<ClipId>)>,
    /// `(slot, param) -> value` of the first selected region's locks.
    pub shown: Vec<((usize, usize), f32)>,
    /// `(track, slot, param)` some region locks.
    pub locked: Vec<(usize, usize, usize)>,
}

impl AudioLockView {
    /// The regions an effect edit on `track` locks, if any are selected.
    pub fn regions_for(&self, track: usize) -> Option<&[ClipId]> {
        self.selection
            .as_ref()
            .filter(|(owner, regions)| *owner == track && !regions.is_empty())
            .map(|(_, regions)| regions.as_slice())
    }

    /// What a knob for `track`'s effect `slot`:`param` shows while regions
    /// are selected: `Some(Some(value))` locked, `Some(None)` unlocked (the
    /// track value), `None` when no region is selected there.
    pub fn shown(&self, track: usize, slot: usize, param: usize) -> Option<Option<f32>> {
        self.regions_for(track)?;
        Some(self.shown.iter().find(|(key, _)| *key == (slot, param)).map(|(_, value)| *value))
    }

    pub fn has_lock(&self, track: usize, slot: usize, param: usize) -> bool {
        self.locked.contains(&(track, slot, param))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RegionLock {
    pub target: RegionLockTarget,
    pub value: f32,
}

impl AudioRegion {
    pub fn lock(&self, target: &RegionLockTarget) -> Option<f32> {
        self.locks.iter().find(|lock| &lock.target == target).map(|lock| lock.value)
    }

    /// Set (`Some`) or clear (`None`) the lock on `target`.
    pub fn set_lock(&mut self, target: RegionLockTarget, value: Option<f32>) {
        let existing = self.locks.iter().position(|lock| lock.target == target);
        match (existing, value) {
            (Some(index), Some(value)) => self.locks[index].value = value,
            (Some(index), None) => {
                self.locks.remove(index);
            }
            (None, Some(value)) => self.locks.push(RegionLock { target, value }),
            (None, None) => {}
        }
    }
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

fn is_zero_f32(value: &f32) -> bool {
    *value == 0.0
}

impl LaneSpan for AudioRegion {
    fn id(&self) -> ClipId {
        self.id
    }
    fn set_id(&mut self, id: ClipId) {
        self.id = id;
    }
    fn start_beat(&self) -> f64 {
        self.start_beat
    }
    fn end_beat(&self) -> f64 {
        self.end_beat
    }
    fn set_end_beat(&mut self, end: f64) {
        self.end_beat = end;
    }
}

impl AudioRegion {
    pub fn new(id: ClipId, source: AudioSourceId, start_beat: f64, end_beat: f64) -> Self {
        Self {
            id,
            source,
            start_beat,
            end_beat,
            source_offset: 0,
            gain_db: 0.0,
            fade_in_seconds: 0.0,
            fade_out_seconds: 0.0,
            fade_in_curve: 0.0,
            fade_out_curve: 0.0,
            crossfade_pre_seconds: 0.0,
            crossfade_post_seconds: 0.0,
            muted: false,
            transpose: 0.0,
            loop_enabled: false,
            loop_start: 0,
            loop_end: 0,
            locks: Vec::new(),
            name: None,
            reversed: false,
            polarity_invert: false,
            channel_mode: ChannelMode::Stereo,
            warp: RegionWarp::default(),
        }
    }

    /// Source frames per second of playback: the pitch's speed factor.
    pub fn speed(&self) -> f64 {
        2f64.powf(self.transpose as f64 / 12.0)
    }

    /// Source frames traversed per musical beat of timeline playback.
    ///
    /// - Warp off: depends on project tempo (`seconds_per_beat`) and pitch (`speed()`).
    /// - Warp Beats: locked to `sample_bpm` (independent of project tempo and `transpose`).
    /// - Warp Re-Pitch: locked to `sample_bpm`, scaled by `speed()`.
    pub fn source_frames_per_beat(&self, seconds_per_beat: f64, source_rate: u32) -> f64 {
        let rate = source_rate.max(1) as f64;
        if self.warp.enabled {
            let project_bpm = 60.0 / seconds_per_beat.max(1e-6);
            let sample_bpm = self.warp.effective_sample_bpm(project_bpm);
            let base = (60.0 / sample_bpm) * rate;
            match self.warp.mode {
                WarpMode::Beats | WarpMode::Complex | WarpMode::ComplexPro => base,
                WarpMode::Repitch => base * self.speed(),
            }
        } else {
            seconds_per_beat * rate * self.speed()
        }
    }

    /// Source frames traversed per wall-clock timeline second at `seconds_per_beat`.
    pub fn source_frames_per_second(&self, seconds_per_beat: f64, source_rate: u32) -> f64 {
        self.source_frames_per_beat(seconds_per_beat, source_rate) / seconds_per_beat.max(1e-6)
    }

    /// Source frames traversed across `delta_beats` at `seconds_per_beat` and
    /// `source_rate`, accounting for warp and pitch speed. Shared by split
    /// (`head_at`/`tail_at`), left-edge resize, slip editing, clip views, and
    /// playback so every edit agrees with audio output.
    pub fn source_frame_delta(&self, delta_beats: f64, seconds_per_beat: f64, source_rate: u32) -> f64 {
        delta_beats * self.source_frames_per_beat(seconds_per_beat, source_rate)
    }

    /// The warp map, when its markers drive where it reads: warped, forward
    /// and with two or more of them (the player's `RegionWarpMap`).
    pub fn marker_map(&self, seconds_per_beat: f64, source_rate: u32) -> Option<WarpMap<'_>> {
        (self.warp.enabled && self.warp.markers.len() >= 2 && !self.reversed)
            .then(|| self.warp.map(60.0 / seconds_per_beat.max(1e-6), source_rate.max(1) as f64))
    }

    /// Map beats per timeline beat: Re-Pitch reads faster with its pitch.
    pub fn map_beats_per_beat(&self) -> f64 {
        if self.warp.mode == WarpMode::Repitch { self.speed() } else { 1.0 }
    }

    /// The source frame `delta_beats` of timeline after source frame `from`
    /// (straight on, not folded into the loop): through the warp markers
    /// when they drive it, else [`Self::source_frame_delta`] on.
    pub fn source_frame_after(&self, from: f64, delta_beats: f64, seconds_per_beat: f64, source_rate: u32) -> f64 {
        match self.marker_map(seconds_per_beat, source_rate) {
            Some(map) => map.frame_at(map.beat_at(from) + delta_beats * self.map_beats_per_beat()),
            None => from + self.source_frame_delta(delta_beats, seconds_per_beat, source_rate),
        }
    }

    /// Timeline beats it plays from source frame `from` to `to`.
    pub fn beats_between(&self, from: f64, to: f64, seconds_per_beat: f64, source_rate: u32) -> f64 {
        match self.marker_map(seconds_per_beat, source_rate) {
            Some(map) => (map.beat_at(to) - map.beat_at(from)) / self.map_beats_per_beat(),
            None => (to - from) / self.source_frames_per_beat(seconds_per_beat, source_rate).max(1e-9),
        }
    }

    /// The source frame a forward region plays `delta_beats` in, folded into
    /// its loop the way its player folds it (in map beats, with markers).
    pub fn played_frame(&self, delta_beats: f64, seconds_per_beat: f64, source_rate: u32) -> f64 {
        self.played_frame_from(self.source_offset as f64, delta_beats, seconds_per_beat, source_rate)
    }

    /// [`Self::played_frame`] from source frame `from`.
    pub fn played_frame_from(&self, from: f64, delta_beats: f64, seconds_per_beat: f64, source_rate: u32) -> f64 {
        self.loop_frame_from(from, delta_beats, seconds_per_beat, source_rate, fold_past_end)
    }

    /// `delta_beats` (either way) from source frame `from`, wrapped into the
    /// loop window from both sides (slip), in map beats with markers.
    pub fn wrapped_frame_from(&self, from: f64, delta_beats: f64, seconds_per_beat: f64, source_rate: u32) -> f64 {
        let wrap = |x: f64, window: Option<(f64, f64)>| match window {
            Some((start, end)) if end > start => start + (x - start).rem_euclid(end - start),
            _ => x,
        };
        self.loop_frame_from(from, delta_beats, seconds_per_beat, source_rate, wrap)
    }

    /// `delta_beats` from `from` folded into the loop by `fold`: in map beats
    /// when markers drive the region, else in frames.
    fn loop_frame_from(
        &self,
        from: f64,
        delta_beats: f64,
        seconds_per_beat: f64,
        source_rate: u32,
        fold: impl Fn(f64, Option<(f64, f64)>) -> f64,
    ) -> f64 {
        let Some(map) = self.marker_map(seconds_per_beat, source_rate) else {
            let to = from + self.source_frame_delta(delta_beats, seconds_per_beat, source_rate);
            return fold(to, self.loop_window());
        };
        let loop_beats = self.loop_window().map(|(start, end)| (map.beat_at(start), map.beat_at(end)));
        map.frame_at(fold(map.beat_at(from) + delta_beats * self.map_beats_per_beat(), loop_beats))
    }

    /// The loop window, when looping over a non-empty one.
    pub fn loop_window(&self) -> Option<(f64, f64)> {
        (self.loop_enabled && self.loop_end > self.loop_start)
            .then_some((self.loop_start as f64, self.loop_end as f64))
    }

    /// Where `position` source frames of straight playback land once the
    /// loop has folded them back into its window.
    pub fn fold_into_loop(&self, position: f64) -> f64 {
        fold_past_end(position, self.loop_window())
    }

    /// The part of this region up to `beat` (head of a split or right-trim):
    /// for a forward (or looping) region this only shortens `end_beat`; for a
    /// non-looping reversed region the head plays the UPPER sub-window, so its
    /// `source_offset` advances by the frames dropped from the tail.
    pub fn head_at(&self, beat: f64, seconds_per_beat: f64, source_rate: u32) -> Self {
        let mut head = self.clone();
        if self.reversed && self.loop_window().is_none() {
            let dropped = self.source_frame_delta((self.end_beat - beat).max(0.0), seconds_per_beat, source_rate);
            head.source_offset = (self.source_offset as f64 + dropped).round() as u64;
        }
        head.end_beat = beat;
        head
    }

    /// The part of this region from `beat` on: the same audio, so for a forward
    /// (or looping) region `source_offset` advances by the frames that played
    /// before `beat` (at its pitch, folded into its loop). For a non-looping
    /// reversed region the tail plays the LOWER sub-window, so `source_offset`
    /// stays anchored at the window bottom.
    pub fn tail_at(&self, beat: f64, seconds_per_beat: f64, source_rate: u32) -> Self {
        let source_offset = if self.reversed && self.loop_window().is_none() {
            self.source_offset
        } else {
            self.played_frame((beat - self.start_beat).max(0.0), seconds_per_beat, source_rate).round() as u64
        };
        // A cut has no fade-in or crossfade of its own: those belonged to
        // the region's start.
        Self {
            start_beat: beat,
            source_offset,
            fade_in_seconds: 0.0,
            fade_in_curve: 0.0,
            crossfade_pre_seconds: 0.0,
            crossfade_post_seconds: 0.0,
            ..self.clone()
        }
    }

    /// Keep the fades inside the region (in + out never longer than it),
    /// after a cut shortened it: a fade outlasting its region would start
    /// before it and darken the whole of it.
    pub fn clamp_fades(&mut self, seconds_per_beat: f64) {
        let length = self.length_seconds(seconds_per_beat) as f32;
        self.fade_in_seconds = self.fade_in_seconds.min(length).max(0.0);
        self.fade_out_seconds = self.fade_out_seconds.min(length - self.fade_in_seconds).max(0.0);
    }

    /// Timeline seconds the region spans.
    pub fn length_seconds(&self, seconds_per_beat: f64) -> f64 {
        (self.end_beat - self.start_beat).max(0.0) * seconds_per_beat
    }

    /// Timeline seconds of audio before the region's start that it could
    /// play (the material a crossfade into it pre-rolls). For a reversed
    /// non-looping region, playback reads downwards from the window's upper
    /// edge, so pre-roll material sits *after* that upper edge in the source.
    pub fn seconds_before_start(&self, meta: &AudioSourceMeta, seconds_per_beat: f64) -> f64 {
        let frames_per_sec = self.source_frames_per_second(seconds_per_beat, meta.sample_rate);
        if !(frames_per_sec > 0.0) {
            return 0.0;
        }
        if self.reversed {
            if self.loop_window().is_some() {
                return f64::INFINITY;
            }
            let end = self.source_offset as f64
                + self.source_frame_delta(
                    (self.end_beat - self.start_beat).max(0.0),
                    seconds_per_beat,
                    meta.sample_rate,
                );
            return ((meta.frames as f64 - end) / frames_per_sec).max(0.0);
        }
        self.source_offset as f64 / frames_per_sec
    }

    /// Timeline seconds of audio past the region's end that it could keep
    /// playing (the material a crossfade out of it runs on); a looping
    /// region never runs out. For a reversed non-looping region, post-roll
    /// material sits *before* `source_offset`.
    pub fn seconds_after_end(&self, meta: &AudioSourceMeta, seconds_per_beat: f64) -> f64 {
        if self.loop_window().is_some() {
            return f64::INFINITY;
        }
        let frames_per_sec = self.source_frames_per_second(seconds_per_beat, meta.sample_rate);
        if !(frames_per_sec > 0.0) {
            return 0.0;
        }
        if self.reversed {
            return self.source_offset as f64 / frames_per_sec;
        }
        let end = self.source_frame_after(
            self.source_offset as f64,
            (self.end_beat - self.start_beat).max(0.0),
            seconds_per_beat,
            meta.sample_rate,
        );
        ((meta.frames as f64 - end) / frames_per_sec).max(0.0)
    }
}

// The fade shapes, shared with the timeline that draws them.
pub use eseqlisp::audio::fade::{
    crossfade_gains, curve_for_midpoint as fade_curve_for_midpoint, curve_power as fade_curve_power,
    fade_level as fade_shape, FadeHandle,
};

/// Whether `next` starts exactly where `prev` ends.
pub fn regions_abut(prev: &AudioRegion, next: &AudioRegion) -> bool {
    (prev.end_beat - next.start_beat).abs() < 1e-6
}

/// The crossfade `next` makes with `prev`, in timeline seconds before and
/// after their shared edge: its stored window clamped to the audio each has
/// beyond that edge and to the regions' lengths. `None` unless they abut and
/// some window is left.
pub fn crossfade_window(
    prev: &AudioRegion,
    prev_meta: &AudioSourceMeta,
    next: &AudioRegion,
    next_meta: &AudioSourceMeta,
    seconds_per_beat: f64,
) -> Option<(f64, f64)> {
    if !regions_abut(prev, next) {
        return None;
    }
    let (pre_room, post_room) = crossfade_room(prev, prev_meta, next, next_meta, seconds_per_beat);
    let pre = (next.crossfade_pre_seconds.max(0.0) as f64).min(pre_room);
    let post = (next.crossfade_post_seconds.max(0.0) as f64).min(post_room);
    (pre + post > 1e-6).then_some((pre, post))
}

/// Seconds a crossfade between abutting `prev` and `next` can reach before
/// their shared edge (`next`'s audio before its start, within `prev`) and
/// after it (`prev`'s audio past its end, within `next`).
pub fn crossfade_room(
    prev: &AudioRegion,
    prev_meta: &AudioSourceMeta,
    next: &AudioRegion,
    next_meta: &AudioSourceMeta,
    seconds_per_beat: f64,
) -> (f64, f64) {
    let pre = next
        .seconds_before_start(next_meta, seconds_per_beat)
        .min(prev.length_seconds(seconds_per_beat));
    let post = prev.seconds_after_end(prev_meta, seconds_per_beat).min(next.length_seconds(seconds_per_beat));
    (pre, post)
}

/// Beats a source of `frames` at `sample_rate` lasts at `bpm`.
pub fn audio_frames_to_beats(frames: u64, sample_rate: u32, bpm: f64) -> f64 {
    frames as f64 / sample_rate.max(1) as f64 * bpm / 60.0
}

impl ProjectArrangement {
    /// Track `track`'s audio lane, empty when it has none.
    pub fn audio_lane(&self, track: usize) -> &[AudioRegion] {
        self.audio_lanes.get(track).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Track `track`'s audio lane, created (with any lanes before it) when
    /// missing. Audio lanes are sparse: a project without audio tracks
    /// carries none.
    pub fn audio_lane_mut(&mut self, track: usize) -> &mut Vec<AudioRegion> {
        if self.audio_lanes.len() <= track {
            self.audio_lanes.resize_with(track + 1, Vec::new);
        }
        &mut self.audio_lanes[track]
    }

    /// Find a region by id, returning its track alongside it.
    pub fn find_audio_region(&self, id: ClipId) -> Option<(usize, &AudioRegion)> {
        self.audio_lanes.iter().enumerate().find_map(|(track, lane)| {
            lane.iter().find(|region| region.id == id).map(|region| (track, region))
        })
    }

    /// [`Self::find_audio_region`], mutably.
    pub fn find_audio_region_mut(&mut self, id: ClipId) -> Option<(usize, &mut AudioRegion)> {
        self.audio_lanes.iter_mut().enumerate().find_map(|(track, lane)| {
            lane.iter_mut().find(|region| region.id == id).map(|region| (track, region))
        })
    }

    pub fn audio_source(&self, id: AudioSourceId) -> Option<&AudioSourceMeta> {
        self.audio_sources.get(&id.0)
    }

    /// Take `before`'s sources and source-id allocator. Sources are project
    /// assets, not content: an edit that rebuilds the arrangement keeps them
    /// so source ids are never reused.
    pub fn inherit_audio_sources(&mut self, before: &ProjectArrangement) {
        self.audio_sources = before.audio_sources.clone();
        self.next_audio_source_id = before.next_audio_source_id;
    }

    /// The source meta `region` plays, or an error when it is missing.
    pub fn region_source(&self, region: &AudioRegion) -> Result<&AudioSourceMeta, String> {
        self.audio_source(region.source)
            .ok_or_else(|| "Audio region's source is missing".to_string())
    }

    /// Register `meta` as a new source, or return the existing source that
    /// already holds the same file (the folder is content-addressed, so the
    /// same file name is the same audio).
    pub fn add_audio_source(&mut self, meta: AudioSourceMeta) -> Result<AudioSourceId, String> {
        if let Some((id, _)) = self.audio_sources.iter().find(|(_, existing)| existing.file == meta.file) {
            return Ok(AudioSourceId(*id));
        }
        let id = AudioSourceId(self.next_audio_source_id);
        self.next_audio_source_id = self
            .next_audio_source_id
            .checked_add(1)
            .ok_or_else(|| "audio source identity space exhausted".to_string())?;
        self.audio_sources.insert(id.0, meta);
        Ok(id)
    }

    /// Clear `[start, end)` on `track`'s audio lane so an incoming region can
    /// own it (the same cases as `occlude_span`). A left-trimmed or split
    /// tail keeps playing the audio it played, so its source offset advances.
    pub fn occlude_audio_span(
        &mut self,
        track: usize,
        start: f64,
        end: f64,
        seconds_per_beat: f64,
    ) -> Result<(), String> {
        let lane = std::mem::take(self.audio_lane_mut(track));
        // A region the span cuts in two: its fade-out belonged to its end,
        // which the tail keeps (as `audio_region_split` does).
        let straddling: Vec<ClipId> = lane
            .iter()
            .filter(|region| region.start_beat < start && region.end_beat > end)
            .map(|region| region.id)
            .collect();
        // Track original end_beats of non-looping reversed regions whose tails
        // are about to be trimmed so we can advance their `source_offset` to
        // keep playing the upper sub-window.
        let right_trimmed_reversed: Vec<(ClipId, f64, u32)> = lane
            .iter()
            .filter(|region| {
                region.reversed
                    && region.loop_window().is_none()
                    && region.start_beat < start
                    && region.end_beat > start
            })
            .filter_map(|region| {
                let rate = self.audio_sources.get(&region.source.0)?.sample_rate;
                Some((region.id, region.end_beat, rate))
            })
            .collect();
        let sources = &self.audio_sources;
        let mut next_clip_id = self.next_clip_id;
        let kept = occlude_lane(
            lane,
            start,
            end,
            |region, beat| {
                let rate = sources.get(&region.source.0).map(|meta| meta.sample_rate)?;
                Some(region.tail_at(beat, seconds_per_beat, rate))
            },
            || {
                let id = ClipId(next_clip_id);
                next_clip_id = next_clip_id
                    .checked_add(1)
                    .ok_or_else(|| "arrangement clip identity space exhausted".to_string())?;
                Ok(id)
            },
        );
        self.next_clip_id = next_clip_id;
        let mut kept = kept?;
        for region in &mut kept {
            if let Some(&(_, old_end, rate)) =
                right_trimmed_reversed.iter().find(|&&(id, _, _)| id == region.id)
            {
                let dropped = region.source_frame_delta((old_end - region.end_beat).max(0.0), seconds_per_beat, rate);
                region.source_offset = (region.source_offset as f64 + dropped).round() as u64;
            }
            if straddling.contains(&region.id) {
                region.fade_out_seconds = 0.0;
                region.fade_out_curve = 0.0;
            }
            region.clamp_fades(seconds_per_beat);
        }
        self.audio_lanes[track] = kept;
        Ok(())
    }

    /// Insert `region` keeping the lane sorted. The caller made room
    /// (`occlude_audio_span`).
    pub fn insert_audio_region_sorted(&mut self, track: usize, region: AudioRegion) {
        insert_sorted(self.audio_lane_mut(track), region);
    }

    /// Remove region `id`, returning it and its track.
    pub fn take_audio_region(&mut self, id: ClipId) -> Option<(usize, AudioRegion)> {
        let (track, index) = self.audio_lanes.iter().enumerate().find_map(|(track, lane)| {
            lane.iter().position(|region| region.id == id).map(|index| (track, index))
        })?;
        Some((track, self.audio_lanes[track].remove(index)))
    }

    /// Spec §9 rules for the audio lanes: spans as for every lane, each
    /// region's source registered, and its offset inside that source.
    pub(super) fn validate_audio_lanes(
        &self,
        track_count: usize,
        seen_ids: &mut HashSet<ClipId>,
    ) -> Result<(), String> {
        if self.audio_lanes.len() > track_count {
            return Err(format!(
                "Arrangement has {} audio lane(s) but the project has {} track(s)",
                self.audio_lanes.len(),
                track_count
            ));
        }
        for (track, lane) in self.audio_lanes.iter().enumerate() {
            self.validate_lane_spans(lane, &format!("Track {} audio", track + 1), seen_ids)?;
            for (idx, region) in lane.iter().enumerate() {
                let Some(source) = self.audio_source(region.source) else {
                    return Err(format!(
                        "Track {} audio region {} references audio source {} which the \
                         arrangement does not hold",
                        track + 1,
                        idx + 1,
                        region.source.0
                    ));
                };
                if region.source_offset >= source.frames {
                    return Err(format!(
                        "Track {} audio region {} starts at source frame {} but '{}' has {} \
                         frame(s)",
                        track + 1,
                        idx + 1,
                        region.source_offset,
                        source.name,
                        source.frames
                    ));
                }
                if region.loop_enabled
                    && !(region.loop_start < region.loop_end && region.loop_end <= source.frames)
                {
                    return Err(format!(
                        "Track {} audio region {} loops over [{}, {}) which is not inside '{}' ({} frame(s))",
                        track + 1,
                        idx + 1,
                        region.loop_start,
                        region.loop_end,
                        source.name,
                        source.frames
                    ));
                }
                for (what, value) in [
                    ("gain", region.gain_db),
                    ("transpose", region.transpose),
                    ("fade-in", region.fade_in_seconds),
                    ("fade-out", region.fade_out_seconds),
                    ("fade-in curve", region.fade_in_curve),
                    ("fade-out curve", region.fade_out_curve),
                    ("crossfade", region.crossfade_pre_seconds),
                    ("crossfade", region.crossfade_post_seconds),
                ] {
                    if !value.is_finite() {
                        return Err(format!(
                            "Track {} audio region {} {what} {value} must be finite",
                            track + 1,
                            idx + 1
                        ));
                    }
                }
            }
        }
        for (id, _) in &self.audio_sources {
            if *id >= self.next_audio_source_id {
                return Err(format!(
                    "Audio source id {id} is not below next_audio_source_id {}",
                    self.next_audio_source_id
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(frames: u64) -> AudioSourceMeta {
        AudioSourceMeta {
            file: format!("{frames}.wav"),
            name: "hit".to_string(),
            sample_rate: 48_000,
            channels: 2,
            frames,
        }
    }

    /// 120 bpm: half a second per beat, 24 000 source frames per beat.
    const SPB: f64 = 0.5;

    fn arrangement_with_region(start: f64, end: f64) -> (ProjectArrangement, ClipId) {
        let mut arr = ProjectArrangement::empty(2);
        let source = arr.add_audio_source(source(48_000 * 8)).unwrap();
        let id = arr.allocate_clip_id().unwrap();
        arr.insert_audio_region_sorted(1, AudioRegion::new(id, source, start, end));
        (arr, id)
    }

    #[test]
    fn same_file_registers_one_source() {
        let mut arr = ProjectArrangement::empty(1);
        let a = arr.add_audio_source(source(10)).unwrap();
        let b = arr.add_audio_source(source(10)).unwrap();
        let c = arr.add_audio_source(source(11)).unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(arr.audio_sources.len(), 2);
    }

    #[test]
    fn occluding_the_middle_splits_and_the_tail_keeps_its_audio() {
        let (mut arr, id) = arrangement_with_region(0.0, 8.0);
        arr.occlude_audio_span(1, 2.0, 3.0, SPB).unwrap();
        let lane = arr.audio_lane(1);
        assert_eq!(lane.len(), 2);
        assert_eq!((lane[0].id, lane[0].start_beat, lane[0].end_beat), (id, 0.0, 2.0));
        assert_eq!(lane[0].source_offset, 0);
        assert_ne!(lane[1].id, id, "a split tail gets a fresh id");
        assert_eq!((lane[1].start_beat, lane[1].end_beat), (3.0, 8.0));
        assert_eq!(lane[1].source_offset, 3 * 24_000, "the tail plays what it played");
        assert_eq!(arr.next_clip_id, lane[1].id.0 + 1);
    }

    #[test]
    fn occluding_the_head_trims_and_advances_the_offset() {
        let (mut arr, id) = arrangement_with_region(1.0, 5.0);
        arr.occlude_audio_span(1, 0.0, 2.0, SPB).unwrap();
        let lane = arr.audio_lane(1);
        assert_eq!(lane.len(), 1);
        assert_eq!((lane[0].id, lane[0].start_beat, lane[0].source_offset), (id, 2.0, 24_000));
    }

    #[test]
    fn audio_lanes_are_sparse_and_found_by_id() {
        let (arr, id) = arrangement_with_region(0.0, 1.0);
        assert!(arr.audio_lane(0).is_empty());
        assert!(arr.audio_lane(5).is_empty());
        assert_eq!(arr.find_audio_region(id).map(|(track, _)| track), Some(1));
    }

    #[test]
    fn validation_rejects_unknown_sources_and_offsets_past_the_end() {
        let (mut arr, _) = arrangement_with_region(0.0, 1.0);
        let mut seen = HashSet::new();
        arr.validate_audio_lanes(2, &mut seen).unwrap();

        arr.audio_lanes[1][0].source_offset = 48_000 * 8;
        let error = arr.validate_audio_lanes(2, &mut HashSet::new()).unwrap_err();
        assert!(error.contains("source frame"), "{error}");

        arr.audio_lanes[1][0].source_offset = 0;
        arr.audio_lanes[1][0].source = AudioSourceId(99);
        let error = arr.validate_audio_lanes(2, &mut HashSet::new()).unwrap_err();
        assert!(error.contains("audio source 99"), "{error}");
    }

    #[test]
    fn round_trips_through_json_and_old_files_have_no_audio() {
        let (arr, _) = arrangement_with_region(0.0, 1.0);
        let json = serde_json::to_string(&arr).unwrap();
        let back: ProjectArrangement = serde_json::from_str(&json).unwrap();
        assert_eq!(back, arr);

        let mut legacy = serde_json::to_value(ProjectArrangement::empty(1)).unwrap();
        legacy.as_object_mut().unwrap().remove("audio_lanes");
        let legacy: ProjectArrangement = serde_json::from_value(legacy).unwrap();
        assert!(legacy.audio_lanes.is_empty() && legacy.audio_sources.is_empty());
    }
}

#[cfg(test)]
mod loop_and_pitch_tests {
    use super::*;

    fn region() -> AudioRegion {
        AudioRegion::new(ClipId(0), AudioSourceId(0), 0.0, 8.0)
    }

    #[test]
    fn an_octave_up_plays_twice_as_fast() {
        let mut r = region();
        r.transpose = 12.0;
        // 120 bpm: one beat is half a second, 24 000 frames at 48 kHz; an
        // octave up covers twice that.
        assert_eq!(r.tail_at(1.0, 0.5, 48_000).source_offset, 48_000);
    }

    #[test]
    fn a_looping_tail_folds_back_into_the_loop() {
        let mut r = region();
        r.loop_enabled = true;
        r.loop_start = 12_000;
        r.loop_end = 36_000;
        // Two beats in: 48 000 frames of straight playback = 12 000 past the
        // loop end, which folds to 12 000 + 12 000.
        assert_eq!(r.tail_at(2.0, 0.5, 48_000).source_offset, 24_000);
        assert_eq!(r.fold_into_loop(30_000.0), 30_000.0, "inside the loop nothing folds");
    }

    #[test]
    fn warp_markers_move_where_edits_cut_the_audio() {
        let mut r = AudioRegion::new(ClipId(1), AudioSourceId(1), 0.0, 12.0);
        r.warp.enabled = true;
        r.warp.sample_bpm = Some(120.0);
        // Bar 2 stretched: 36 000 frames a beat between beats 4 and 8.
        r.warp.markers = vec![
            WarpMarker { frame: 0.0, beat: 0.0 },
            WarpMarker { frame: 96_000.0, beat: 4.0 },
            WarpMarker { frame: 240_000.0, beat: 8.0 },
        ];
        // A split at beat 6 starts the tail on the audio playing there.
        assert_eq!(r.tail_at(6.0, 0.5, 48_000).source_offset, 168_000);
        assert_eq!(r.source_frame_after(96_000.0, 2.0, 0.5, 48_000), 168_000.0);
        assert_eq!(r.beats_between(96_000.0, 168_000.0, 0.5, 48_000), 2.0);
        // Looping over bars 1-2, the cut folds in beats as playback does:
        // beat 10 is the loop's beat 2.
        r.loop_enabled = true;
        r.loop_end = 240_000;
        assert_eq!(r.tail_at(10.0, 0.5, 48_000).source_offset, 48_000);
        // Slip wraps both ways in map beats too: from frame 200 000 (beat
        // 6.89) three beats on is the loop's beat 1.89.
        let slipped = r.wrapped_frame_from(200_000.0, 3.0, 0.5, 48_000);
        assert!((slipped - 45_333.33).abs() < 0.01, "{slipped}");
        assert!((r.wrapped_frame_from(24_000.0, -2.0, 0.5, 48_000) - 204_000.0).abs() < 1e-6, "beat 1 back 2 is beat 7");
        // Re-Pitch an octave up reads two map beats per timeline beat.
        r.loop_enabled = false;
        r.warp.mode = WarpMode::Repitch;
        r.transpose = 12.0;
        assert_eq!(r.tail_at(3.0, 0.5, 48_000).source_offset, 168_000);
        // Without two markers, the uniform rate as before.
        r.warp.mode = WarpMode::Beats;
        r.transpose = 0.0;
        r.warp.markers.clear();
        assert_eq!(r.tail_at(6.0, 0.5, 48_000).source_offset, 144_000);
    }
}
