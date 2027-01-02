//! What Lisp natives read and write about session clips without the App
//! (docs/audio-session-clips-spec.md §5, §7): token and clip-id allocation,
//! each track's launch status (copied from its slot by the App every
//! frame, `requested` written by the launching native at call time), its
//! live pitch, and an index of the clips by track so `audio-clip-ensure`
//! can answer synchronously. Lives in the `AudioSlotRegistry`.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use super::SessionStatus;
use crate::sequencer::{AudioClip, AudioClipId, MAX_TRACKS};

#[derive(Default)]
struct TrackBoard {
    requested: AtomicU64,
    applied: AtomicU64,
    armed: AtomicU64,
    armed_clip: AtomicU64,
    playing_clip: AtomicU64,
    boundary_bits: AtomicU64,
    fires: AtomicU64,
    anchor_bits: AtomicU64,
    position_bits: AtomicU64,
    source_rate: AtomicU32,
    cycles_bits: AtomicU64,
    cycle_beats_bits: AtomicU64,
    clip_looping: AtomicBool,
    loading: AtomicBool,
    pitch_bits: AtomicU32,
    slice_heads: crate::audio_track::SliceHeadsCell,
}

/// One clip as the natives see it.
#[derive(Clone, Debug, PartialEq)]
pub struct ClipIndexEntry {
    /// Track index.
    pub track: usize,
    pub id: u64,
    pub source: String,
    pub name: String,
    /// True from the native that made it until the App holds the clip.
    pub pending: bool,
    /// The clip's stored settings (warp, start, loop, pitch, gain): the
    /// App's copy, with `audio-clip-set!` edits applied at call time so
    /// `audio-clips` reads them back before the App applies them.
    pub clip: AudioClip,
}

/// A track's launch status as `audio-clip-status` reports it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BoardStatus {
    pub requested: u64,
    pub applied: u64,
    pub armed: u64,
    pub armed_clip: u64,
    pub playing_clip: u64,
    /// Launches fired on the track's voice (`SessionStatus::fires`).
    pub fires: u64,
    pub boundary_beat: f64,
    pub anchor_beat: f64,
    pub position_frame: f64,
    pub source_rate: u32,
    /// How far the playing clip has got (default: none plays).
    pub progress: super::ClipProgress,
    pub loading: bool,
}

impl BoardStatus {
    /// Asked for but not yet sounded (or dropped).
    pub fn pending(&self) -> bool {
        self.requested != 0 && self.requested > self.applied
    }
}

pub struct AudioClipBoard {
    next_token: AtomicU64,
    next_clip: AtomicU64,
    tracks: Box<[TrackBoard]>,
    index: Mutex<Vec<ClipIndexEntry>>,
    /// Each decoded source's (sample rate, frames), by source.
    source_infos: Mutex<std::collections::HashMap<String, (u32, usize)>>,
    /// Each analysed source's sorted onset frames, by source.
    source_onsets: Mutex<std::collections::HashMap<String, Arc<[u32]>>>,
}

impl Default for AudioClipBoard {
    fn default() -> Self {
        Self {
            next_token: AtomicU64::new(1),
            next_clip: AtomicU64::new(1),
            tracks: (0..MAX_TRACKS).map(|_| TrackBoard::default()).collect(),
            index: Mutex::new(Vec::new()),
            source_infos: Mutex::new(std::collections::HashMap::new()),
            source_onsets: Mutex::new(std::collections::HashMap::new()),
        }
    }
}

impl AudioClipBoard {
    /// A launch token, unique for the process and increasing.
    pub fn next_token(&self) -> u64 {
        self.next_token.fetch_add(1, Ordering::Relaxed)
    }

    /// A clip id for a clip a native is about to create.
    pub fn next_clip_id(&self) -> u64 {
        self.next_clip.fetch_add(1, Ordering::Relaxed)
    }

    /// Clip ids from here on are above `id` (a loaded project's).
    pub fn reserve_clip_ids_through(&self, id: u64) {
        self.next_clip.fetch_max(id + 1, Ordering::Relaxed);
    }

    /// `token` is on its way for `track` (pending from now).
    pub fn note_requested(&self, track: usize, token: u64) {
        if let Some(board) = self.tracks.get(track) {
            board.requested.fetch_max(token, Ordering::Relaxed);
        }
    }

    /// A requested launch that will never sound (bad clip, not an audio
    /// track): settled, so nobody waits on it.
    pub fn mark_dropped(&self, track: usize, token: u64) {
        if let Some(board) = self.tracks.get(track) {
            board.applied.fetch_max(token, Ordering::Relaxed);
        }
    }

    /// The App's per-frame copy of `track`'s slot status.
    pub fn publish(&self, track: usize, status: &SessionStatus, armed_clip: u64, loading: bool) {
        let Some(board) = self.tracks.get(track) else {
            return;
        };
        board.applied.fetch_max(status.applied, Ordering::Relaxed);
        board.armed.store(status.armed, Ordering::Relaxed);
        board.armed_clip.store(armed_clip, Ordering::Relaxed);
        board.playing_clip.store(status.playing_clip, Ordering::Relaxed);
        board.boundary_bits.store(status.boundary_beat.to_bits(), Ordering::Relaxed);
        board.fires.store(status.fires, Ordering::Relaxed);
        board.anchor_bits.store(status.anchor_beat.to_bits(), Ordering::Relaxed);
        board.position_bits.store(status.position_frame.to_bits(), Ordering::Relaxed);
        board.source_rate.store(status.source_rate, Ordering::Relaxed);
        board.cycles_bits.store(status.progress.cycles.to_bits(), Ordering::Relaxed);
        board.cycle_beats_bits.store(status.progress.cycle_beats.to_bits(), Ordering::Relaxed);
        board.clip_looping.store(status.progress.looping, Ordering::Relaxed);
        board.loading.store(loading, Ordering::Relaxed);
    }

    /// The App's per-frame copy of `track`'s currently sounding slice voices.
    pub fn publish_slice_heads(&self, track: usize, heads: &[crate::audio_track::ActiveSliceHead]) {
        if let Some(board) = self.tracks.get(track) {
            board.slice_heads.write(heads);
        }
    }

    /// Currently sounding slice voices on `track` (newest first).
    pub fn slice_heads(
        &self,
        track: usize,
    ) -> ([crate::audio_track::ActiveSliceHead; crate::audio_track::MAX_REPORTED_SLICE_HEADS], usize) {
        self.tracks
            .get(track)
            .map(|board| board.slice_heads.read())
            .unwrap_or_default()
    }

    /// Forget `track`'s status and pitch (its slot changed: a track
    /// deleted, a project loaded).
    pub fn reset_track(&self, track: usize) {
        if let Some(board) = self.tracks.get(track) {
            let requested = board.requested.load(Ordering::Relaxed);
            board.applied.fetch_max(requested, Ordering::Relaxed);
            board.pitch_bits.store(0, Ordering::Relaxed);
            board.slice_heads.write(&[]);
            self.publish(track, &SessionStatus::default(), 0, false);
        }
    }

    pub fn status(&self, track: usize) -> BoardStatus {
        let Some(board) = self.tracks.get(track) else {
            return BoardStatus::default();
        };
        BoardStatus {
            requested: board.requested.load(Ordering::Relaxed),
            applied: board.applied.load(Ordering::Relaxed),
            armed: board.armed.load(Ordering::Relaxed),
            armed_clip: board.armed_clip.load(Ordering::Relaxed),
            playing_clip: board.playing_clip.load(Ordering::Relaxed),
            fires: board.fires.load(Ordering::Relaxed),
            boundary_beat: f64::from_bits(board.boundary_bits.load(Ordering::Relaxed)),
            anchor_beat: f64::from_bits(board.anchor_bits.load(Ordering::Relaxed)),
            position_frame: f64::from_bits(board.position_bits.load(Ordering::Relaxed)),
            source_rate: board.source_rate.load(Ordering::Relaxed),
            progress: super::ClipProgress {
                cycles: f64::from_bits(board.cycles_bits.load(Ordering::Relaxed)),
                cycle_beats: f64::from_bits(board.cycle_beats_bits.load(Ordering::Relaxed)),
                looping: board.clip_looping.load(Ordering::Relaxed),
            },
            loading: board.loading.load(Ordering::Relaxed),
        }
    }

    /// `track`'s live pitch offset, semitones.
    pub fn pitch(&self, track: usize) -> f32 {
        self.tracks.get(track).map_or(0.0, |board| f32::from_bits(board.pitch_bits.load(Ordering::Relaxed)))
    }

    pub fn set_pitch(&self, track: usize, semitones: f32) {
        if let Some(board) = self.tracks.get(track) {
            board.pitch_bits.store(semitones.to_bits(), Ordering::Relaxed);
        }
    }

    /// `track`'s clips as the index knows them.
    pub fn clips(&self, track: usize) -> Vec<ClipIndexEntry> {
        self.index.lock().unwrap().iter().filter(|entry| entry.track == track).cloned().collect()
    }

    /// The first clip of `track` playing `source`.
    pub fn find(&self, track: usize, source: &str) -> Option<u64> {
        self.index
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.track == track && entry.source == source)
            .map(|entry| entry.id)
    }

    /// Read every clip of every track under the index lock.
    pub fn with_index<R>(&self, read: impl FnOnce(&[ClipIndexEntry]) -> R) -> R {
        read(&self.index.lock().unwrap())
    }

    /// Read clip `id` of `track` under the index lock, without cloning it
    /// (the scheduler resolves every slice it schedules this way).
    pub fn with_clip<R>(&self, track: usize, id: u64, read: impl FnOnce(&AudioClip) -> R) -> Option<R> {
        self.index
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.track == track && entry.id == id)
            .map(|entry| read(&entry.clip))
    }

    /// The App's decoded sources, as (sample rate, frames) by source.
    pub fn replace_source_infos(&self, infos: std::collections::HashMap<String, (u32, usize)>) {
        *self.source_infos.lock().unwrap() = infos;
    }

    /// `source`'s sample rate and length in frames, once it is decoded.
    pub fn source_info(&self, source: &str) -> Option<(u32, usize)> {
        self.source_infos.lock().unwrap().get(source).copied()
    }

    /// Replace the analysed sources' sorted onset tables.
    pub fn replace_source_onsets(&self, onsets: std::collections::HashMap<String, Arc<[u32]>>) {
        *self.source_onsets.lock().unwrap() = onsets;
    }

    /// `source`'s detected onset frames, once analysed.
    pub fn source_onsets(&self, source: &str) -> Option<Arc<[u32]>> {
        self.source_onsets.lock().unwrap().get(source).cloned()
    }

    /// A native made clip `id`: index it at once (pending).
    pub fn add_pending(&self, track: usize, id: u64, source: &str, name: &str, slot: Option<usize>) {
        let mut clip = AudioClip::new(AudioClipId(id), source);
        clip.name = name.to_string();
        clip.slot = slot;
        self.index.lock().unwrap().push(ClipIndexEntry {
            track,
            id,
            source: source.to_string(),
            name: name.to_string(),
            pending: true,
            clip,
        });
    }

    /// Apply an edit to clip `id`'s indexed settings now (the App applies
    /// the same edit to its store on its next frame). False when unknown.
    pub fn edit(&self, id: u64, edit: impl FnOnce(&mut AudioClip)) -> bool {
        let mut index = self.index.lock().unwrap();
        let Some(entry) = index.iter_mut().find(|entry| entry.id == id) else {
            return false;
        };
        edit(&mut entry.clip);
        entry.name.clone_from(&entry.clip.name);
        true
    }

    pub fn remove(&self, id: u64) {
        self.index.lock().unwrap().retain(|entry| entry.id != id);
    }

    /// Replace the index with the App's clips, keeping natives' pending
    /// clips the App has not made yet.
    pub fn replace_index(&self, entries: Vec<ClipIndexEntry>) {
        let mut index = self.index.lock().unwrap();
        let pending: Vec<ClipIndexEntry> = index
            .drain(..)
            .filter(|entry| entry.pending && !entries.iter().any(|e| e.id == entry.id))
            .collect();
        index.extend(entries);
        index.extend(pending);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_board_indexes_pending_clips_until_the_app_holds_them() {
        let board = AudioClipBoard::default();
        let id = board.next_clip_id();
        board.add_pending(2, id, "samples/a.wav", "A", Some(3));
        assert_eq!(board.find(2, "samples/a.wav"), Some(id));
        assert_eq!(board.clips(2)[0].clip.slot, Some(3));
        assert_eq!(board.find(3, "samples/a.wav"), None);
        // An App rebuild that does not hold it yet keeps it.
        board.replace_index(Vec::new());
        assert_eq!(board.find(2, "samples/a.wav"), Some(id));
        let mut clip = AudioClip::new(AudioClipId(id), "samples/a.wav");
        clip.name = "A".into();
        let held = ClipIndexEntry { track: 2, id, source: "samples/a.wav".into(), name: "A".into(), pending: false, clip };
        board.replace_index(vec![held.clone()]);
        assert_eq!(board.clips(2), vec![held]);
        board.reserve_clip_ids_through(40);
        assert!(board.next_clip_id() > 40);
    }

    #[test]
    fn a_launch_is_pending_from_the_request_until_its_status_applies_it() {
        let board = AudioClipBoard::default();
        let token = board.next_token();
        board.note_requested(1, token);
        assert!(board.status(1).pending());
        board.publish(1, &SessionStatus { applied: token, playing_clip: 7, ..SessionStatus::default() }, 0, false);
        let status = board.status(1);
        assert!(!status.pending());
        assert_eq!(status.playing_clip, 7);
        let dropped = board.next_token();
        board.note_requested(1, dropped);
        board.mark_dropped(1, dropped);
        assert!(!board.status(1).pending());
    }
}
