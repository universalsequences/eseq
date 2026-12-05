//! Session audio clips on the control thread
//! (docs/audio-session-clips-spec.md): the clip store, saving and loading
//! it with the project.

use crate::sequencer::{AudioClipStore, ProjectAudioClip, TrackId};

use super::App;

/// Everything the App keeps for session audio clips.
#[derive(Default)]
pub struct AudioClipRuntime {
    pub(crate) store: AudioClipStore,
}

impl App {
    pub fn audio_clip_store(&self) -> &AudioClipStore {
        &self.audio_clips.store
    }

    /// `track`'s stable id, when it is an audio track.
    pub(crate) fn audio_clip_track_id(&self, track: usize) -> Option<TrackId> {
        self.is_audio_track(track).then(|| self.track_registry.id_at(track)).flatten()
    }

    /// The clips of the tracks that exist, for the project file.
    pub(crate) fn saved_audio_clips(&self) -> Vec<ProjectAudioClip> {
        let live: Vec<TrackId> = (0..self.tracks.len()).filter_map(|t| self.audio_clip_track_id(t)).collect();
        let mut store = self.audio_clips.store.clone();
        store.retain_tracks(|track| live.contains(&track));
        self.state.with_project_scenes(|scenes| {
            store.to_project(|id| scenes.scenes.iter().position(|scene| scene.id == id))
        })
    }

    /// Replace the clips with a loaded project's (after its scenes exist).
    pub(crate) fn load_audio_clips(&mut self, saved: Vec<ProjectAudioClip>) {
        let store = self.state.with_project_scenes(|scenes| {
            AudioClipStore::from_project(saved, |index| scenes.scenes.get(index).map(|scene| scene.id))
        });
        self.audio_clips.store = store;
    }
}

#[cfg(test)]
mod tests;
