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
    /// Warp: `enabled` false plays at the source's own rate.
    pub warp: RegionWarp,
    pub transpose: f32,
    pub gain_db: f32,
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
            warp: RegionWarp { enabled: true, mode: WarpMode::Beats, ..RegionWarp::default() },
            transpose: 0.0,
            gain_db: 0.0,
        }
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
    /// Always written; `None` marks a file from before ties were the only
    /// way a scene plays a clip, when scene N played row N's clip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tied_scenes: Option<Vec<usize>>,
    #[serde(default)]
    pub start_frame: u64,
    #[serde(default)]
    pub loop_start: u64,
    #[serde(default)]
    pub loop_end: u64,
    #[serde(default = "default_true")]
    pub looping: bool,
    #[serde(default)]
    pub warp: RegionWarp,
    #[serde(default)]
    pub transpose: f32,
    #[serde(default)]
    pub gain_db: f32,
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
                tied_scenes: Some(Vec::new()),
                start_frame: clip.start_frame,
                loop_start: clip.loop_start,
                loop_end: clip.loop_end,
                looping: clip.looping,
                warp: clip.warp.clone(),
                transpose: clip.transpose,
                gain_db: clip.gain_db,
            })
            .collect()
    }

    /// From the project file.
    pub fn from_project(saved: Vec<ProjectAudioClip>) -> Self {
        let mut store = Self::default();
        for saved in saved {
            store.next_id = store.next_id.max(saved.id.0 + 1);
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
                warp: saved.warp,
                transpose: saved.transpose,
                gain_db: saved.gain_db,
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
    }
}
