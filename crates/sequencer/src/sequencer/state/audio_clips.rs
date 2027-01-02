//! Audio clips in session scenes (docs/audio-session-clips-spec.md §4).
//!
//! An audio clip names a sample, where a launch plays it from, the region
//! it loops and how it warps, and the slot row it sits in (row N is the one
//! scene N launches; a row needs no scene to exist). Clips belong to
//! an audio track by its stable [`TrackId`], so track deletes and moves
//! need no remapping; the App owns the [`AudioClipStore`] (it is not part
//! of the scene pools, whose patterns carry step lanes and sound entities
//! an audio track never uses).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::{RegionWarp, SceneId, TrackId, WarpMode};

/// A clip's identity, unique in the project and never reused.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AudioClipId(pub u64);

/// A coordinate in a clip's timeline at the point a [`ClipEdit`] runs:
/// - `Frames` when unwarped (or anchored directly in buffer frames).
/// - `Beats` when warped, so BPM re-evaluations keep beat-anchored ops locked
///   to musical positions without stretching pasted one-shots.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "unit", rename_all = "snake_case")]
pub enum EditPos {
    Frames { frame: f64 },
    Beats { beat: f64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditRange {
    pub start: EditPos,
    pub end: EditPos,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeMode {
    /// Short equal-power crossfade (default 3 ms) at edit boundaries.
    #[default]
    MicroFade,
    /// Snap boundaries to nearest zero-crossing within ±5 ms.
    ZeroCross,
    /// Sample-exact hard cut (for intentional clicks/glitches).
    HardCut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FadeDirection {
    In,
    Out,
}

/// Independent per-slice warp mode on an imported / pasted audio slice
/// (`ClipEditOp::PasteMix` / `PasteOverwrite`), separate from the host clip's
/// own `clip.warp` settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SliceWarpMode {
    /// Natural 1:1 playback speed (untouched by tempo).
    #[default]
    Off,
    /// Pitch-independent transient/beat time-stretch from `slice_bpm` to canvas tempo.
    Beats,
    /// Pitch-independent harmonic/polyphonic phase-vocoder time-stretch from `slice_bpm` to canvas tempo.
    Complex,
    /// Pitch-independent formant-preserving time-stretch (`Complex Pro`).
    ComplexPro,
    /// Varispeed tempo fit from `slice_bpm` to canvas tempo (pitch follows tempo).
    Repitch,
}

impl SliceWarpMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Beats => "beats",
            Self::Complex => "complex",
            Self::ComplexPro => "complex-pro",
            Self::Repitch => "repitch",
        }
    }

    pub fn from_name(raw: &str) -> Option<Self> {
        match raw.trim().trim_start_matches(':').to_ascii_lowercase().as_str() {
            "off" | "none" => Some(Self::Off),
            "beats" => Some(Self::Beats),
            "complex" => Some(Self::Complex),
            "complex-pro" | "complex_pro" | "complex pro" | "pro" => Some(Self::ComplexPro),
            "repitch" | "re-pitch" => Some(Self::Repitch),
            _ => None,
        }
    }

    pub fn is_off(self) -> bool {
        matches!(self, Self::Off)
    }
}

fn is_slice_warp_off(mode: &SliceWarpMode) -> bool {
    mode.is_off()
}

fn default_xfade_ms() -> f32 {
    3.0
}

fn default_fade_curve() -> f32 {
    1.0
}

fn default_trim_end() -> f32 {
    1.0
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_u64_edit(value: &u64) -> bool {
    *value == 0
}

/// One non-destructive waveform sculpting operation on an [`AudioClip`]
/// (`docs/audio-clip-sculpting-spec.md` §4).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipEdit {
    pub id: u64,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bypassed: bool,
    pub op: ClipEditOp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClipEditOp {
    /// Folded prior Warp stage rendered into a uniform-tempo canvas.
    Warp {
        warp: RegionWarp,
        /// Target BPM the warped canvas was materialized at (project BPM at fold).
        render_bpm: f64,
        /// Source length in frames before folding (for deterministic remap).
        source_frames: u64,
        /// Starting source frame when a very long stem was windowed on fold.
        #[serde(default, skip_serializing_if = "is_zero_u64_edit")]
        crop_start_frame: u64,
        /// Ending source frame (exclusive; 0 means full `source_frames`).
        #[serde(default, skip_serializing_if = "is_zero_u64_edit")]
        crop_end_frame: u64,
    },
    Reverse {
        range: EditRange,
        #[serde(default)]
        edge: EdgeMode,
        #[serde(default = "default_xfade_ms")]
        xfade_ms: f32,
    },
    Silence {
        range: EditRange,
        #[serde(default)]
        edge: EdgeMode,
        #[serde(default = "default_xfade_ms")]
        xfade_ms: f32,
    },
    Gain {
        range: EditRange,
        gain_db: f32,
        #[serde(default = "default_xfade_ms")]
        xfade_ms: f32,
    },
    Fade {
        range: EditRange,
        direction: FadeDirection,
        #[serde(default = "default_fade_curve")]
        curve: f32,
    },
    /// Stamp an immutable audio snapshot additively onto the canvas at `at`.
    /// When `cut_range` is `Some`, silences that original range first (an atomic
    /// "Lift / Move / Pitch Selection" edit).
    PasteMix {
        at: EditPos,
        /// Content-addressed sample ref (`samples/<hash>.wav`).
        slice_source: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        label: String,
        #[serde(default)]
        gain_db: f32,
        #[serde(default)]
        pan: f32,
        #[serde(default)]
        transpose: f32,
        #[serde(default, skip_serializing_if = "is_false")]
        reversed: bool,
        #[serde(default = "default_xfade_ms")]
        fade_in_ms: f32,
        #[serde(default = "default_xfade_ms")]
        fade_out_ms: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cut_range: Option<EditRange>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cut_edge: Option<EdgeMode>,
        /// Normalized trim window `[trim_start, trim_end)` in `0.0..=1.0` along
        /// the playback direction (after `reversed`).
        #[serde(default)]
        trim_start: f32,
        #[serde(default = "default_trim_end")]
        trim_end: f32,
        /// Per-slice warp mode, independent of the host clip's warp.
        #[serde(default, skip_serializing_if = "is_slice_warp_off")]
        warp_mode: SliceWarpMode,
        /// Native BPM of this slice when `warp_mode != Off` (stretched to canvas tempo).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slice_bpm: Option<f32>,
    },
    /// Replace `[at, at + slice_len)` with the snapshot (with edge crossfade).
    PasteOverwrite {
        at: EditPos,
        slice_source: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        label: String,
        #[serde(default)]
        gain_db: f32,
        #[serde(default)]
        pan: f32,
        #[serde(default)]
        transpose: f32,
        #[serde(default, skip_serializing_if = "is_false")]
        reversed: bool,
        #[serde(default)]
        edge: EdgeMode,
        #[serde(default = "default_xfade_ms")]
        xfade_ms: f32,
        #[serde(default)]
        trim_start: f32,
        #[serde(default = "default_trim_end")]
        trim_end: f32,
        #[serde(default, skip_serializing_if = "is_slice_warp_off")]
        warp_mode: SliceWarpMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slice_bpm: Option<f32>,
    },
    /// Insert a copy of `[range.start, range.end)` immediately after `range.end`,
    /// growing the clip by that span (for doubling a loop or duplicating a beat).
    Duplicate {
        range: EditRange,
        #[serde(default)]
        edge: EdgeMode,
        #[serde(default = "default_xfade_ms")]
        xfade_ms: f32,
    },
}

impl ClipEditOp {
    /// Sample reference read by a paste op, if any.
    pub fn slice_source(&self) -> Option<&str> {
        match self {
            Self::PasteMix { slice_source, .. } | Self::PasteOverwrite { slice_source, .. } => {
                Some(slice_source.as_str())
            }
            _ => None,
        }
    }

    /// Concise human-readable summary for the Clip View `Edits` drawer.
    pub fn summary(&self) -> String {
        match self {
            Self::Warp { warp, .. } => {
                if warp.mode == WarpMode::Beats && warp.decay > 0.005 {
                    format!("Warp · Beats {}%", (warp.decay * 100.0).round() as i32)
                } else {
                    format!("Warp · {}", warp.mode.name())
                }
            }
            Self::Reverse { .. } => "Reverse".into(),
            Self::Silence { .. } => "Silence".into(),
            Self::Gain { gain_db, .. } => format!("Gain {gain_db:+.1} dB"),
            Self::Fade { direction: FadeDirection::In, .. } => "Fade In".into(),
            Self::Fade { direction: FadeDirection::Out, .. } => "Fade Out".into(),
            Self::PasteMix { label, cut_range, pan, transpose, reversed, warp_mode, slice_bpm, .. } => {
                let prefix = if cut_range.is_some() { "Edit" } else { "Mix" };
                let mut text = if label.is_empty() {
                    if cut_range.is_some() { "Edit Selection".into() } else { "Paste Mix".into() }
                } else {
                    format!("{prefix} · {label}")
                };
                if !warp_mode.is_off() {
                    if let Some(bpm) = slice_bpm {
                        text.push_str(&format!(" {} {:.0}", warp_mode.name(), bpm));
                    } else {
                        text.push_str(&format!(" {}", warp_mode.name()));
                    }
                }
                if transpose.abs() > 0.05 {
                    text.push_str(&format!(" {:+.0}st", transpose));
                }
                if pan.abs() > 0.01 {
                    let pct = (pan.abs() * 100.0).round() as i32;
                    text.push_str(&format!(" {}{pct}", if *pan < 0.0 { "L" } else { "R" }));
                }
                if *reversed {
                    text.push_str(" Rev");
                }
                text
            }
            Self::PasteOverwrite { label, .. } => {
                if label.is_empty() { "Paste Over".into() } else { format!("Over · {label}") }
            }
            Self::Duplicate { .. } => "Duplicate".into(),
        }
    }
}

/// What happens automatically when a non-looping session clip reaches its
/// end (Ableton-style follow action). Ignored while `looping` is true.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipFollowAction {
    /// Play once and stop (default).
    #[default]
    None,
    /// Advance to the next occupied slot on the same track (wrapping to the first).
    Next,
    /// Step to the previous occupied slot on the same track (wrapping to the last).
    Previous,
    /// Jump to the first occupied slot on the same track.
    First,
    /// Jump to the last occupied slot on the same track.
    Last,
    /// Jump directly to a specific clip id on the same track.
    Clip(AudioClipId),
}

impl ClipFollowAction {
    pub fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioClip {
    pub id: AudioClipId,
    pub name: String,
    /// A sample reference: `samples/<hash>.wav` in the sample store (which
    /// resolves to a FLAC entry too) or a path.
    pub source: String,
    /// The slot row the clip sits in (a scene launch of scene N plays row
    /// N; rows past the last scene are slots too); `None`: unplaced.
    pub slot: Option<usize>,
    /// Scenes that play this clip on its track though it sits in another
    /// row: launching a clip ties it to the scene playing then. A scene
    /// appears on at most one clip of a track.
    pub scenes: Vec<SceneId>,
    /// Source frame a launch plays from.
    pub start_frame: u64,
    /// The loop region `[loop_start, loop_end)` in source frames; a
    /// `loop_end` of 0 is the source's end.
    pub loop_start: u64,
    pub loop_end: u64,
    pub looping: bool,
    /// Follow action executed automatically when a non-looping clip reaches
    /// its end. Ignored while `looping` is true.
    pub follow: ClipFollowAction,
    /// Warp: `enabled` false plays at the source's own rate.
    pub warp: RegionWarp,
    pub transpose: f32,
    pub gain_db: f32,
    /// Ordered non-destructive waveform sculpting stack
    /// (`docs/audio-clip-sculpting-spec.md`).
    pub edits: Vec<ClipEdit>,
    /// Next unique edit id within this clip.
    pub next_edit_id: u64,
}

impl AudioClip {
    /// A looping, Beats-warped clip of `source` (the session defaults).
    pub fn new(id: AudioClipId, source: impl Into<String>) -> Self {
        Self {
            id,
            name: String::new(),
            source: source.into(),
            slot: None,
            scenes: Vec::new(),
            start_frame: 0,
            loop_start: 0,
            loop_end: 0,
            looping: true,
            follow: ClipFollowAction::None,
            warp: RegionWarp { enabled: true, mode: WarpMode::Beats, ..RegionWarp::default() },
            transpose: 0.0,
            gain_db: 0.0,
            edits: Vec::new(),
            next_edit_id: 1,
        }
    }

    pub fn allocate_edit_id(&mut self) -> u64 {
        let max_existing = self.edits.iter().map(|e| e.id).max().unwrap_or(0);
        let id = self.next_edit_id.max(max_existing + 1).max(1);
        self.next_edit_id = id + 1;
        id
    }

    pub fn push_edit(&mut self, op: ClipEditOp) -> u64 {
        let id = self.allocate_edit_id();
        self.edits.push(ClipEdit { id, bypassed: false, op });
        id
    }

    pub fn has_active_edits(&self) -> bool {
        self.edits.iter().any(|edit| !edit.bypassed)
    }

    pub fn slice_sources(&self) -> impl Iterator<Item = &str> {
        self.edits.iter().filter_map(|edit| edit.op.slice_source())
    }
}

/// A clip as the project file stores it: its track by stable id and its
/// slot row as `scene` (the key older files wrote the scene row's index
/// under, which is the same row).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectAudioClip {
    pub track: TrackId,
    pub id: AudioClipId,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<usize>,
    /// [`AudioClip::scenes`] as scene rows (scene ids are not saved).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tied_scenes: Vec<usize>,
    #[serde(default)]
    pub start_frame: u64,
    #[serde(default)]
    pub loop_start: u64,
    #[serde(default)]
    pub loop_end: u64,
    #[serde(default = "default_true")]
    pub looping: bool,
    #[serde(default, skip_serializing_if = "ClipFollowAction::is_none")]
    pub follow: ClipFollowAction,
    #[serde(default)]
    pub warp: RegionWarp,
    #[serde(default)]
    pub transpose: f32,
    #[serde(default)]
    pub gain_db: f32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edits: Vec<ClipEdit>,
}

fn default_true() -> bool {
    true
}

/// Every audio clip of the project, per audio track.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioClipStore {
    clips: BTreeMap<TrackId, Vec<AudioClip>>,
    next_id: u64,
    /// Bumped by every change (the mixer's cell sync keys on it).
    revision: u64,
}

impl AudioClipStore {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// `track`'s clips in creation order.
    pub fn clips(&self, track: TrackId) -> &[AudioClip] {
        self.clips.get(&track).map_or(&[], Vec::as_slice)
    }

    pub fn get(&self, track: TrackId, id: AudioClipId) -> Option<&AudioClip> {
        self.clips(track).iter().find(|clip| clip.id == id)
    }

    /// Edit clip `id` of `track` in place; `None` when it does not exist.
    pub fn edit<R>(&mut self, track: TrackId, id: AudioClipId, f: impl FnOnce(&mut AudioClip) -> R) -> Option<R> {
        let clip = self.clips.get_mut(&track)?.iter_mut().find(|clip| clip.id == id)?;
        let result = f(clip);
        self.revision += 1;
        Some(result)
    }

    /// The first clip of `track` playing `source`.
    pub fn find_by_source(&self, track: TrackId, source: &str) -> Option<&AudioClip> {
        self.clips(track).iter().find(|clip| clip.source == source)
    }

    /// The clip scene `scene` plays on `track`: the one tied to it. A
    /// clip's slot row is only where it shows; it never ties it to a scene.
    pub fn clip_for_scene(&self, track: TrackId, scene: SceneId) -> Option<AudioClipId> {
        self.clips(track)
            .iter()
            .find(|clip| clip.scenes.contains(&scene))
            .map(|clip| clip.id)
    }

    /// Scene `scene` plays nothing on `track` from now on. False when it
    /// already played nothing.
    pub fn untie_scene(&mut self, track: TrackId, scene: SceneId) -> bool {
        let Some(lane) = self.clips.get_mut(&track) else {
            return false;
        };
        let mut changed = false;
        for clip in lane.iter_mut().filter(|clip| clip.scenes.contains(&scene)) {
            clip.scenes.retain(|s| *s != scene);
            changed = true;
        }
        if changed {
            self.revision += 1;
        }
        changed
    }

    /// Scene `scene` plays clip `id` on `track` from now on, wherever the
    /// clip sits (its own row's clip included, so the tie survives the
    /// scene moving): any other clip of the track lets go of it. False when
    /// nothing changed.
    pub fn tie_to_scene(&mut self, track: TrackId, id: AudioClipId, scene: SceneId) -> bool {
        let Some(lane) = self.clips.get_mut(&track) else {
            return false;
        };
        if !lane.iter().any(|clip| clip.id == id) {
            return false;
        }
        let mut changed = false;
        for clip in lane.iter_mut() {
            let tied = clip.scenes.contains(&scene);
            let wanted = clip.id == id;
            if tied != wanted {
                if wanted {
                    clip.scenes.push(scene);
                } else {
                    clip.scenes.retain(|s| *s != scene);
                }
                changed = true;
            }
        }
        if changed {
            self.revision += 1;
        }
        changed
    }

    /// The ids of `track`'s clips in slot row `slot`.
    pub fn ids_in_slot(&self, track: TrackId, slot: usize) -> Vec<AudioClipId> {
        self.clips(track).iter().filter(|clip| clip.slot == Some(slot)).map(|clip| clip.id).collect()
    }

    /// Resolve `clip`'s [`ClipFollowAction`] to a concrete target clip id on
    /// `track`, or `None` when the clip does not follow or its target is missing.
    pub fn resolve_follow(&self, track: TrackId, clip: &AudioClip) -> Option<AudioClipId> {
        match clip.follow {
            ClipFollowAction::None => None,
            ClipFollowAction::Clip(target) => self.get(track, target).map(|c| c.id),
            ClipFollowAction::Next
            | ClipFollowAction::Previous
            | ClipFollowAction::First
            | ClipFollowAction::Last => {
                let mut slotted: Vec<(usize, AudioClipId)> = self
                    .clips(track)
                    .iter()
                    .filter_map(|c| Some((c.slot?, c.id)))
                    .collect();
                slotted.sort_by_key(|&(slot, id)| (slot, id.0));
                if slotted.is_empty() {
                    return None;
                }
                match clip.follow {
                    ClipFollowAction::First => Some(slotted[0].1),
                    ClipFollowAction::Last => Some(slotted[slotted.len() - 1].1),
                    ClipFollowAction::Next => {
                        let pos = slotted.iter().position(|&(_, id)| id == clip.id)?;
                        Some(slotted[(pos + 1) % slotted.len()].1)
                    }
                    ClipFollowAction::Previous => {
                        let pos = slotted.iter().position(|&(_, id)| id == clip.id)?;
                        Some(slotted[(pos + slotted.len() - 1) % slotted.len()].1)
                    }
                    _ => unreachable!(),
                }
            }
        }
    }

    /// Add a clip to `track` built by `make` from a fresh id.
    pub fn create(&mut self, track: TrackId, make: impl FnOnce(AudioClipId) -> AudioClip) -> AudioClipId {
        self.next_id = self.next_id.max(1);
        let id = AudioClipId(self.next_id);
        self.next_id += 1;
        let mut clip = make(id);
        clip.id = id;
        self.clips.entry(track).or_default().push(clip);
        self.revision += 1;
        id
    }

    /// Add `clip` to `track` under the id it carries (allocated elsewhere:
    /// the natives' board); ids from `create` stay above it.
    pub fn insert(&mut self, track: TrackId, clip: AudioClip) {
        self.next_id = self.next_id.max(clip.id.0 + 1);
        self.clips.entry(track).or_default().push(clip);
        self.revision += 1;
    }

    /// The highest clip id in the store.
    pub fn max_id(&self) -> Option<AudioClipId> {
        self.clips.values().flatten().map(|clip| clip.id).max()
    }

    pub fn delete(&mut self, track: TrackId, id: AudioClipId) -> Option<AudioClip> {
        let lane = self.clips.get_mut(&track)?;
        let index = lane.iter().position(|clip| clip.id == id)?;
        let clip = lane.remove(index);
        if lane.is_empty() {
            self.clips.remove(&track);
        }
        self.revision += 1;
        Some(clip)
    }

    /// Every clip of every track.
    pub fn all(&self) -> impl Iterator<Item = &AudioClip> {
        self.clips.values().flatten()
    }

    /// Drop the clips of tracks that no longer exist.
    pub fn retain_tracks(&mut self, mut live: impl FnMut(TrackId) -> bool) {
        let before = self.clips.len();
        self.clips.retain(|track, _| live(*track));
        if self.clips.len() != before {
            self.revision += 1;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.clips.is_empty()
    }

    /// For the project file: every clip.
    pub fn to_project(&self) -> Vec<ProjectAudioClip> {
        self.clips
            .iter()
            .flat_map(|(track, clips)| clips.iter().map(move |clip| (*track, clip)))
            .map(|(track, clip)| ProjectAudioClip {
                track,
                id: clip.id,
                name: clip.name.clone(),
                source: clip.source.clone(),
                scene: clip.slot,
                tied_scenes: Vec::new(),
                start_frame: clip.start_frame,
                loop_start: clip.loop_start,
                loop_end: clip.loop_end,
                looping: clip.looping,
                follow: clip.follow,
                warp: clip.warp.clone(),
                transpose: clip.transpose,
                gain_db: clip.gain_db,
                edits: clip.edits.clone(),
            })
            .collect()
    }

    /// From the project file.
    pub fn from_project(saved: Vec<ProjectAudioClip>) -> Self {
        let mut store = Self::default();
        for saved in saved {
            store.next_id = store.next_id.max(saved.id.0 + 1);
            let next_edit_id = saved.edits.iter().map(|edit| edit.id).max().unwrap_or(0) + 1;
            store.clips.entry(saved.track).or_default().push(AudioClip {
                id: saved.id,
                name: saved.name,
                source: saved.source,
                slot: saved.scene,
                scenes: Vec::new(),
                start_frame: saved.start_frame,
                loop_start: saved.loop_start,
                loop_end: saved.loop_end,
                looping: saved.looping,
                follow: saved.follow,
                warp: saved.warp,
                transpose: saved.transpose,
                gain_db: saved.gain_db,
                edits: saved.edits,
                next_edit_id,
            });
        }
        store.revision = 1;
        store
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_clip_store_creates_finds_edits_and_deletes_per_track() {
        let mut store = AudioClipStore::default();
        let (a, b) = (TrackId(3), TrackId(9));
        let one = store.create(a, |id| AudioClip::new(id, "samples/one.wav"));
        let two = store.create(b, |id| AudioClip::new(id, "samples/two.wav"));
        assert_ne!(one, two);
        assert_eq!(store.find_by_source(a, "samples/one.wav").map(|c| c.id), Some(one));
        assert!(store.find_by_source(a, "samples/two.wav").is_none());
        let rev = store.revision();
        store.edit(a, one, |clip| clip.loop_end = 44_100).unwrap();
        assert!(store.revision() > rev);
        assert_eq!(store.get(a, one).unwrap().loop_end, 44_100);
        assert!(store.delete(a, one).is_some());
        assert!(store.clips(a).is_empty());
        store.retain_tracks(|track| track != b);
        assert!(store.is_empty());
    }

    #[test]
    fn audio_clips_round_trip_through_the_project_file_with_slot_rows() {
        let mut store = AudioClipStore::default();
        let track = TrackId(4);
        let placed = store.create(track, |id| AudioClip {
            name: "Drums".into(),
            slot: Some(12),
            start_frame: 1000,
            loop_start: 1000,
            loop_end: 9000,
            transpose: -2.0,
            gain_db: -3.0,
            warp: RegionWarp {
                enabled: true,
                sample_bpm: Some(94.0),
                anchor_frame: 900,
                preserve: 4,
                markers: vec![
                    crate::instruments::warp_map::WarpMarker { frame: 900.0, beat: 0.0 },
                    crate::instruments::warp_map::WarpMarker { frame: 31_500.5, beat: 1.0 },
                ],
                ..RegionWarp::default()
            },
            ..AudioClip::new(id, "samples/abc.wav")
        });
        let loose = store.create(track, |id| AudioClip::new(id, "/tmp/loop.wav"));
        let saved = store.to_project();
        let json = serde_json::to_string(&saved).unwrap();
        assert!(!json.contains("\"name\":\"\""), "empty names are skipped: {json}");
        assert!(json.contains("\"scene\":12"), "the row is saved under `scene`: {json}");
        assert!(json.contains("\"markers\":[{\"frame\":900.0,\"beat\":0.0}"), "warp markers are saved: {json}");
        assert_eq!(json.matches("\"markers\"").count(), 1, "an empty list is skipped: {json}");
        // Saved markers load normalized: out of order sorts, a fold drops.
        let warp: RegionWarp = serde_json::from_str(
            r#"{"markers":[{"frame":500.0,"beat":2.0},{"frame":100.0,"beat":0.0},{"frame":50.0,"beat":3.0}]}"#,
        )
        .unwrap();
        assert_eq!(warp.markers.iter().map(|marker| marker.beat).collect::<Vec<_>>(), vec![0.0, 2.0]);
        let back: Vec<ProjectAudioClip> = serde_json::from_str(&json).unwrap();
        let restored = AudioClipStore::from_project(back);
        assert_eq!(restored.get(track, loose).unwrap().slot, None);
        assert_eq!(restored.get(track, placed), store.get(track, placed));
        // Ids keep counting past the saved ones.
        let mut restored = restored;
        let next = restored.create(track, |id| AudioClip::new(id, "x"));
        assert!(next.0 > loose.0);
        // A minimal entry loads with the session defaults.
        let minimal: ProjectAudioClip =
            serde_json::from_str(r#"{"track":1,"id":5,"source":"samples/s.wav"}"#).unwrap();
        assert!(minimal.looping && minimal.scene.is_none());
        assert_eq!(minimal.follow, ClipFollowAction::None);
        assert!(minimal.edits.is_empty());
    }

    #[test]
    fn clip_follow_actions_resolve_slots_explicit_ids_and_round_trip() {
        let mut store = AudioClipStore::default();
        let track = TrackId(7);
        let a = store.create(track, |id| AudioClip {
            slot: Some(0),
            looping: false,
            follow: ClipFollowAction::Next,
            ..AudioClip::new(id, "samples/a.wav")
        });
        let b = store.create(track, |id| AudioClip {
            slot: Some(1),
            looping: false,
            follow: ClipFollowAction::Previous,
            ..AudioClip::new(id, "samples/b.wav")
        });
        let c = store.create(track, |id| AudioClip {
            slot: Some(2),
            looping: false,
            follow: ClipFollowAction::Next,
            ..AudioClip::new(id, "samples/c.wav")
        });
        store.edit(track, b, |clip| clip.follow = ClipFollowAction::Clip(c)).unwrap();
        assert_eq!(store.resolve_follow(track, store.get(track, a).unwrap()), Some(b));
        assert_eq!(store.resolve_follow(track, store.get(track, b).unwrap()), Some(c));
        assert_eq!(store.resolve_follow(track, store.get(track, c).unwrap()), Some(a), "Next wraps last slot to first");

        store.edit(track, a, |clip| clip.follow = ClipFollowAction::Previous).unwrap();
        assert_eq!(store.resolve_follow(track, store.get(track, a).unwrap()), Some(c), "Previous wraps first slot to last");
        store.edit(track, a, |clip| clip.follow = ClipFollowAction::Last).unwrap();
        assert_eq!(store.resolve_follow(track, store.get(track, a).unwrap()), Some(c));
        store.edit(track, c, |clip| clip.follow = ClipFollowAction::First).unwrap();
        assert_eq!(store.resolve_follow(track, store.get(track, c).unwrap()), Some(a));

        // Serialization round-trip preserves every follow action variant.
        let saved = store.to_project();
        let json = serde_json::to_string(&saved).unwrap();
        let back: Vec<ProjectAudioClip> = serde_json::from_str(&json).unwrap();
        let restored = AudioClipStore::from_project(back);
        assert_eq!(restored.get(track, a).unwrap().follow, ClipFollowAction::Last);
        assert_eq!(restored.get(track, b).unwrap().follow, ClipFollowAction::Clip(c));
        assert_eq!(restored.get(track, c).unwrap().follow, ClipFollowAction::First);

        // Deleting a target clip causes explicit follow to resolve cleanly to None.
        store.delete(track, c).unwrap();
        assert_eq!(store.resolve_follow(track, store.get(track, b).unwrap()), None);
    }

    #[test]
    fn audio_clip_edits_round_trip_through_project_serialization() {
        let mut store = AudioClipStore::default();
        let track = TrackId(2);
        let id = store.create(track, |id| {
            let mut clip = AudioClip::new(id, "samples/vocal.wav");
            clip.push_edit(ClipEditOp::Reverse {
                range: EditRange { start: EditPos::Beats { beat: 0.5 }, end: EditPos::Beats { beat: 1.5 } },
                edge: EdgeMode::MicroFade,
                xfade_ms: 4.0,
            });
            clip.push_edit(ClipEditOp::PasteMix {
                at: EditPos::Beats { beat: 1.0 },
                slice_source: "samples/kick.wav".into(),
                label: "kick".into(),
                gain_db: -2.5,
                pan: -0.5,
                transpose: -3.0,
                reversed: true,
                fade_in_ms: 3.0,
                fade_out_ms: 5.0,
                cut_range: Some(EditRange { start: EditPos::Beats { beat: 0.5 }, end: EditPos::Beats { beat: 1.0 } }),
                cut_edge: Some(EdgeMode::MicroFade),
                trim_start: 0.1,
                trim_end: 0.75,
                warp_mode: SliceWarpMode::Beats,
                slice_bpm: Some(138.0),
            });
            clip
        });
        let saved = store.to_project();
        let json = serde_json::to_string(&saved).unwrap();
        let back: Vec<ProjectAudioClip> = serde_json::from_str(&json).unwrap();
        let restored = AudioClipStore::from_project(back);
        assert_eq!(restored.get(track, id), store.get(track, id));
        assert_eq!(restored.get(track, id).unwrap().next_edit_id, 3);
    }
}
