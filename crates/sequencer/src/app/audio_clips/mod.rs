//! Session audio clips on the control thread
//! (docs/audio-session-clips-spec.md): the clip store, saving and loading
//! it with the project, each track's latest launch, the background decode
//! of clip sources, and publishing both to the track's region player.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use crate::analysis::AnalysisEntry;
use crate::instruments::warp_map::markers_key;
use crate::audio_track::{
    AudioSessionPlayback, ClipIndexEntry, SessionLaunch, SessionLiveOverlay, SessionSource,
    SessionWarp, SourcePcm,
};
use crate::quantized_launch::LaunchQuantize;
use crate::sequencer::{
    AudioClip, AudioClipId, AudioClipStore, ClipFollowAction, ProjectAudioClip, RegionWarp, SceneId,
    SliceWarpMode, TrackId, WarpMode,
};

use super::App;

/// Decodes in flight across every App (the UI keeps drawing frames while
/// any runs, so the poll that lands them keeps coming).
static DECODES_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

/// Whether a clip source is still decoding, an offline bake is running, or
/// a background clip-sculpt evaluation is still in flight.
pub fn decoding() -> bool {
    DECODES_IN_FLIGHT.load(Ordering::Relaxed) > 0
        || bake::bakes_in_flight()
        || sculpt::evals_in_flight()
}

struct Decoded {
    /// The clip source string it was asked for.
    source: String,
    /// The PCM and its mono mixdown for analysis.
    result: Result<(SourcePcm, Vec<f32>), String>,
}

/// How a launch overrides its clip (spec §7): all optional.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClipLaunchOptions {
    /// The board token (0: the App takes one).
    pub token: u64,
    pub quantize: Option<LaunchQuantize>,
    pub legato: bool,
    /// Render-timeline beat the boundary counts from.
    pub issued_beat: Option<f64>,
    /// Optional `(play_serial, anchor_beat)` to join an active Play pass in
    /// exact phase lock with another playing clip.
    pub sync_anchor: Option<(u64, f64)>,
    pub start_frame: Option<f64>,
    /// `(start, end)` source frames; looping.
    pub loop_window: Option<(f64, f64)>,
    pub sample_bpm: Option<f64>,
    /// The beat grid's downbeat anchor, source frames.
    pub anchor_frame: Option<f64>,
}

impl ClipLaunchOptions {
    /// A launch at once, with no quantize wait.
    pub fn now() -> Self {
        Self { quantize: Some(LaunchQuantize::Off), ..Self::default() }
    }
}

/// A track's published session snapshot, by what it was built from.
#[derive(Clone, PartialEq)]
struct PublishedSession {
    launch: Option<SessionLaunch>,
    /// Each resident source's clip, onset count (onsets land later),
    /// warp markers ([`markers_key`]), edit revision, and live overlay revision.
    sources: Vec<(u64, usize, u64, u64, u64)>,
    /// Pre-resolved follow-target launch templates for this track.
    follow_clips: Vec<SessionLaunch>,
}

/// An immutable audio slice snapshot on the waveform sculpting clipboard
/// (`docs/audio-clip-sculpting-spec.md` §3.4).
#[derive(Clone)]
pub struct SliceClipboard {
    pub pcm: Arc<SourcePcm>,
    pub label: String,
    /// Content-addressed sample ref once persisted on first commit/extract.
    pub stored_ref: Option<String>,
    /// SampleBuffer registry key for the Wet-Stamp ghost silhouette overlay.
    pub waveform_key: String,
    /// Non-destructive stamp edits preserved when copying an active Wet Stamp.
    pub gain_db: f32,
    pub pan: f32,
    pub transpose: f32,
    pub reversed: bool,
    pub fade_in_ms: f32,
    pub fade_out_ms: f32,
    pub trim_start: f32,
    pub trim_end: f32,
    pub warp_mode: SliceWarpMode,
    pub slice_bpm: Option<f32>,
    pub onsets: Arc<[u32]>,
}

/// Cached rendered audio for a clip with active edits.
pub(crate) struct RenderedClip {
    pub(crate) eval_key: u64,
    pub(crate) stack_hash: u64,
    pub(crate) edit_rev: u64,
    pub(crate) pcm: Arc<SourcePcm>,
    pub(crate) waveform_key: String,
    pub(crate) onsets: Arc<[u32]>,
    pub(crate) analyzing_key: Option<String>,
}

/// Transient state while Wet-Stamp Paste-Mix / Lift Selection is active.
pub(crate) struct ActiveStampState {
    pub(crate) stamp: edits::StagedStamp,
    /// Pre-fold clip snapshot restored on `Cancel` (or saved as Undo on `Commit`).
    pub(crate) pre_fold_snapshot: Option<AudioClip>,
    pub(crate) waveform_key: String,
    /// True when `waveform_key` was registered exclusively for this staging
    /// session (e.g. Lift or browser drop) and should be unregistered on end.
    pub(crate) owns_waveform_key: bool,
    /// Cached prepared slice PCM `(key, samples, nominal_frames)` backing the
    /// O(1) live audio overlay (reused across Gain/Pan/Fade/Position tweaks).
    pub(crate) prepared: Option<(edits::PreparedSliceKey, Arc<[f32]>, usize)>,
    /// Live overlay published directly to `SessionSource::live_overlay`.
    pub(crate) live_overlay: Option<Arc<SessionLiveOverlay>>,
    /// Monotonic revision bumped whenever `live_overlay` is rebuilt.
    pub(crate) overlay_rev: u64,
    /// `(staged_rev, canvas_ptr, prepared_ptr)` when `live_overlay` was last built.
    pub(crate) overlay_built_key: Option<(u64, usize, usize)>,
}


/// What analysis found in a clip source: its onsets (sorted source frames),
/// the tempo a loop clip of it is seeded with, and whether it looks like a
/// short one-shot rather than a rhythmic loop.
#[derive(Clone, Default)]
struct ClipAnalysis {
    onsets: Arc<[u32]>,
    /// The source's rate, which `onsets` count frames of.
    sample_rate: u32,
    bpm: Option<f32>,
    is_one_shot: bool,
}

/// Whether a sample looks like a single hit / one-shot (kick, snare, stab,
/// 808 with tail) rather than a multi-hit rhythmic loop.
///
/// - Shorter than 1.2 s cannot even span one 4/4 bar at 200 BPM.
/// - Up to 6 s with at most 1 detected onset (e.g. a booming kick/cymbal tail)
///   has no rhythmic periodicity to warp against.
/// - Up to 6 s with at most 2 onsets and no in-range detected tempo is also a
///   one-shot rather than a loop.
pub(crate) fn looks_like_one_shot(seconds: f64, onset_count: usize, detected_bpm: f32) -> bool {
    if !(seconds.is_finite() && seconds > 0.0) {
        return false;
    }
    if seconds < 1.2 {
        return true;
    }
    if seconds <= 6.0 && onset_count <= 1 {
        return true;
    }
    if seconds <= 6.0 && onset_count <= 2 && !(60.0..=200.0).contains(&detected_bpm) {
        return true;
    }
    false
}

/// A session clip source's key in the audio tracks' analysis queue.
fn analysis_key(source: &str) -> String {
    format!("clip:{source}")
}

/// Ableton-style tempo for a clip `seconds` long: a loop (30 s or less) is
/// taken as a whole number of bars (1-16 of 4/4) at the tempo in 60..=200
/// BPM nearest the detected one (120 when there is none); longer audio
/// keeps the detection, halved or doubled into 70..=180.
fn clip_tempo_guess(seconds: f64, detected: f32) -> Option<f32> {
    let detected = f64::from(detected);
    if !(seconds.is_finite() && seconds > 0.0) {
        return None;
    }
    if seconds <= 30.0 {
        let target = if (60.0..=200.0).contains(&detected) { detected } else { 120.0 };
        return [1.0, 2.0, 4.0, 8.0, 16.0]
            .iter()
            .map(|bars| bars * 4.0 * 60.0 / seconds)
            .filter(|bpm| (60.0..=200.0).contains(bpm))
            .min_by(|a, b| (a - target).abs().total_cmp(&(b - target).abs()))
            .map(|bpm| bpm as f32);
    }
    if !(detected.is_finite() && detected > 0.0) {
        return None;
    }
    let mut bpm = detected;
    while bpm < 70.0 {
        bpm *= 2.0;
    }
    while bpm > 180.0 {
        bpm /= 2.0;
    }
    Some(bpm as f32)
}

/// Everything the App keeps for session audio clips.
pub struct AudioClipRuntime {
    pub(crate) store: AudioClipStore,
    /// Each track's latest launch (a stop included), kept across Stop: the
    /// next Play starts it.
    launches: HashMap<TrackId, SessionLaunch>,
    /// Decoded sources by source string (so the per-frame sync never
    /// resolves a path); kept while a clip names them (spec §8).
    pcm: HashMap<String, Arc<SourcePcm>>,
    decoding: HashSet<String>,
    failed: Vec<String>,
    tx: Sender<Decoded>,
    rx: Receiver<Decoded>,
    /// Region-player slot -> what it was last given.
    published: HashMap<usize, PublishedSession>,
    /// The one selected clip across the tracks, the Clip View's: the last
    /// launched or clicked (Ableton's selected clip; kept across stops).
    /// None: no clip is selected.
    selected: Option<(TrackId, AudioClipId)>,
    /// The overrides each track's latest clip launch was made with, so an
    /// edit to the playing clip relaunches it with the same ones.
    launch_options: HashMap<TrackId, ClipLaunchOptions>,
    /// Sources that failed to decode (not retried for the Clip View).
    failed_sources: HashSet<String>,
    /// Bumped whenever a decode lands or the selection moves: the Clip
    /// View's push key.
    view_revision: u64,
    /// Track indices whose status the board shows.
    boarded: Vec<usize>,
    /// (store revision, track generation) the board's index was built at.
    indexed: Option<(u64, u64)>,
    /// How many decodes have landed, and the count the board's source
    /// lengths were last published at.
    sources_landed: u64,
    source_infos_published: Option<u64>,
    /// (store revision, decodes landed) the decoded sources were last
    /// checked against the clips at ([`App::release_unreferenced_clip_audio`]).
    sources_swept: Option<(u64, u64)>,
    analyses_landed: u64,
    source_onsets_published: Option<u64>,
    /// Freshly decoded sources' mixdowns, to queue for analysis; then the
    /// sources queued, and what analysis found.
    to_analyze: Vec<(String, Arc<Vec<f32>>, u32)>,
    /// Queued sources with their rate and length in frames.
    analyzing: HashMap<String, (u32, usize)>,
    analyses: HashMap<String, ClipAnalysis>,
    /// Clips dropped in by the user, to take the analysis' tempo guess
    /// once it lands (unless their tempo is set by then).
    awaiting_tempo: HashSet<(TrackId, AudioClipId)>,
    /// The clip Copy took (its settings, not a reference: it pastes after
    /// the original is gone, into any audio track, across projects).
    clipboard: Option<AudioClip>,
    /// What the clips play while the arrangement records ([`capture`]).
    capture: Option<capture::ClipCapture>,
    /// Waveform selection Slice Clipboard (distinct from whole-clip `clipboard`).
    pub(crate) slice_clipboard: Option<SliceClipboard>,
    /// Per-clip prefix cache for synchronous [`edits::evaluate_clip_stack`].
    pub(crate) edit_cache: edits::ClipEditCache,
    /// Coalescing latest-wins background worker for clip sculpting & offline warps.
    pub(crate) eval_worker: sculpt::ClipEvalWorker,
    /// Evaluated post-edit PCM and waveform keys for clips with edits or active staging.
    pub(crate) rendered: HashMap<AudioClipId, RenderedClip>,
    /// Active Wet-Stamp Paste-Mix staging session, if any.
    pub(crate) active_stamp: Option<ActiveStampState>,
    /// Monotonic counter bumped on every staged-stamp tweak (drives cache & UI refresh).
    pub(crate) staged_rev: u64,
    /// Monotonic counter for unique `SampleBuffer` keys (`clip-edit:*`, `clip-slice:*`).
    pub(crate) buffer_seq: u64,
    /// Offline Bake Clip & Group Resample background jobs.
    pub(crate) bakes: bake::BakeRuntime,
}

impl Default for AudioClipRuntime {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            store: AudioClipStore::default(),
            launches: HashMap::new(),
            pcm: HashMap::new(),
            decoding: HashSet::new(),
            failed: Vec::new(),
            tx,
            rx,
            published: HashMap::new(),
            selected: None,
            launch_options: HashMap::new(),
            failed_sources: HashSet::new(),
            view_revision: 0,
            boarded: Vec::new(),
            indexed: None,
            sources_landed: 0,
            source_infos_published: None,
            sources_swept: None,
            analyses_landed: 0,
            source_onsets_published: None,
            clipboard: None,
            capture: None,
            to_analyze: Vec::new(),
            analyzing: HashMap::new(),
            analyses: HashMap::new(),
            awaiting_tempo: HashSet::new(),
            slice_clipboard: None,
            edit_cache: edits::ClipEditCache::default(),
            eval_worker: sculpt::ClipEvalWorker::default(),
            rendered: HashMap::new(),
            active_stamp: None,
            staged_rev: 0,
            buffer_seq: 0,
            bakes: bake::BakeRuntime::default(),
        }
    }
}

/// A sample hash (`[0-9a-f]{16,}`) names `samples/<hash>.wav` in the store
/// (which resolves to a FLAC entry too); anything else is a ref or path.
pub fn clip_source_path(source: &str) -> PathBuf {
    let source = source.trim();
    let is_hash = source.len() >= 16 && source.chars().all(|c| c.is_ascii_hexdigit());
    let reference = if is_hash { PathBuf::from(format!("samples/{source}.wav")) } else { PathBuf::from(source) };
    crate::app_paths::resolve_sample_ref(&reference)
}

/// The waveform registry key a clip of `source` draws with (the Clip View,
/// the mixer pads): its resolved path.
pub fn clip_waveform_key(source: &str) -> String {
    clip_source_path(source).display().to_string()
}

/// Frames per bucket of a clip waveform's finest level: a stem is minutes
/// long, and the Clip View shows it whole far more than at sample zoom.
const CLIP_WAVEFORM_FIRST_BUCKET: usize = 16;

/// Frames per bucket of the waveform a clip's Clip View draws (its channel
/// lanes, or a mono clip's mix): two, so zooming in draws the wave as a
/// line (Ableton), for clips up to `CLIP_FINE_FRAMES` long (loops: about 8
/// bytes a frame per channel, under 16 MiB for a stereo clip at the cap);
/// longer stems keep the coarse grain.
fn clip_channel_first_bucket(frames: usize) -> usize {
    const CLIP_FINE_FRAMES: usize = 1 << 20;
    if frames <= CLIP_FINE_FRAMES { 2 } else { CLIP_WAVEFORM_FIRST_BUCKET }
}

fn decode(path: &Path) -> Result<(SourcePcm, Vec<f32>), String> {
    // Untrimmed: analysis frames index the file as stored, and the stems of
    // one song stay sample-aligned.
    let decoded = crate::instruments::sample_core::decode_stereo(path)?;
    let sample_rate = decoded.sample_rate.max(1);
    // The waveform the Clip View and the pads draw, built here, off the UI
    // thread: a stereo source adds a waveform per channel, the Clip View's
    // two lanes (which carry its sample zoom); a mono one draws the mix,
    // so the mix carries it.
    let stereo = decoded.source_channels >= 2;
    // Drop what an earlier decode registered: a file replaced by a mono
    // one must not keep the old one's channel lanes.
    eseqlisp::audio::sample::SampleBuffer::unregister(&path.display().to_string());
    let fine = clip_channel_first_bucket(decoded.samples.len() / 2);
    if stereo {
        eseqlisp::audio::sample::SampleBuffer::register_stereo_coarse(
            path,
            sample_rate,
            &decoded.samples,
            CLIP_WAVEFORM_FIRST_BUCKET,
            fine,
        );
    } else {
        eseqlisp::audio::sample::SampleBuffer::register_coarse(
            path,
            sample_rate,
            2,
            &decoded.samples,
            fine,
        );
    }
    let mono = super::audio_tracks::stereo_to_mono(&decoded.samples);
    Ok((SourcePcm { samples: decoded.samples.into_boxed_slice(), sample_rate }, mono))
}

impl AudioClipRuntime {
    fn resident(&self, source: &str) -> Option<&Arc<SourcePcm>> {
        self.pcm.get(source)
    }

    /// Start decoding `source` unless it is resident or decoding.
    fn request_decode(&mut self, source: &str) {
        if self.pcm.contains_key(source) || !self.decoding.insert(source.to_string()) {
            return;
        }
        DECODES_IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
        let tx = self.tx.clone();
        let source = source.to_string();
        let spawned = std::thread::Builder::new().name("audio-clip-decode".into()).spawn(move || {
            let path = clip_source_path(&source);
            let result = decode(&path).map_err(|error| format!("cannot load {}: {error}", path.display()));
            let _ = tx.send(Decoded { source, result });
        });
        if spawned.is_err() {
            DECODES_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
        }
    }

    fn land(&mut self, decoded: Decoded) {
        DECODES_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
        self.decoding.remove(&decoded.source);
        self.view_revision += 1;
        match decoded.result {
            Ok((pcm, mono)) => {
                if !self.analyses.contains_key(&decoded.source) {
                    self.to_analyze.push((decoded.source.clone(), Arc::new(mono), pcm.sample_rate));
                }
                self.pcm.insert(decoded.source, Arc::new(pcm));
                self.sources_landed += 1;
            }
            Err(error) => {
                self.failed_sources.insert(decoded.source);
                self.failed.push(error);
            }
        }
    }

    /// Land finished decodes.
    fn drain_decodes(&mut self) {
        while let Ok(decoded) = self.rx.try_recv() {
            self.land(decoded);
        }
    }

    fn source_loading(&self, source: &str) -> bool {
        self.decoding.contains(source)
    }

    /// Block until no decode is in flight (tests).
    #[cfg(test)]
    pub(crate) fn wait_for_decodes(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !self.decoding.is_empty() && std::time::Instant::now() < deadline {
            if let Ok(decoded) = self.rx.recv_timeout(std::time::Duration::from_millis(50)) {
                self.land(decoded);
            }
        }
    }
}

impl Drop for AudioClipRuntime {
    fn drop(&mut self) {
        // Decodes still running will never be drained by this runtime.
        DECODES_IN_FLIGHT.fetch_sub(self.decoding.len().min(DECODES_IN_FLIGHT.load(Ordering::Relaxed)), Ordering::Relaxed);
    }
}

fn gain_from_db(db: f32) -> f32 {
    10f32.powf(db.clamp(-96.0, 24.0) / 20.0)
}

impl App {
    pub fn audio_clip_store(&self) -> &AudioClipStore {
        &self.audio_clips.store
    }

    /// `track`'s stable id, when it is an audio track.
    pub fn audio_clip_track_id(&self, track: usize) -> Option<TrackId> {
        self.is_audio_track(track).then(|| self.track_registry.id_at(track)).flatten()
    }

    fn require_clip_track(&self, track: usize) -> Result<TrackId, String> {
        self.audio_clip_track_id(track).ok_or_else(|| format!("track {track} is not an audio track"))
    }

    fn board(&self) -> &crate::audio_track::AudioClipBoard {
        &self.state.audio_player_slots().board
    }

    /// Add a clip of `source` to audio track `track` (with id `id` when a
    /// native already allocated it), returning its id.
    pub fn audio_clip_create(
        &mut self,
        track: usize,
        source: &str,
        name: &str,
        slot: Option<usize>,
        id: Option<u64>,
    ) -> Result<AudioClipId, String> {
        let track_id = self.require_clip_track(track)?;
        if source.trim().is_empty() {
            return Err("audio clip: empty source".into());
        }
        let id = AudioClipId(id.unwrap_or_else(|| self.board().next_clip_id()));
        let mut clip = AudioClip::new(id, source.trim());
        clip.name = name.to_string();
        clip.slot = slot;
        self.audio_clips.store.insert(track_id, clip);
        Ok(id)
    }

    /// Clip `id` of `track` plays `source` instead (a sample dropped on a
    /// clip that has one): it keeps its identity, slot, looping, warp mode,
    /// transpose and gain, and a launch of it keeps going, so a playing clip
    /// plays the new sample at once. Its window and tempo are the new
    /// source's (a tempo guess is queued).
    pub fn audio_clip_replace_source(
        &mut self,
        track: usize,
        id: AudioClipId,
        source: &str,
        name: &str,
    ) -> Result<(), String> {
        let track_id = self.require_clip_track(track)?;
        if source.trim().is_empty() {
            return Err("audio clip: empty source".into());
        }
        self.audio_clip_edit(track, id, |clip| {
            let fresh = AudioClip::new(id, source.trim());
            clip.source = fresh.source;
            clip.name = name.to_string();
            clip.start_frame = fresh.start_frame;
            clip.loop_start = fresh.loop_start;
            clip.loop_end = fresh.loop_end;
            clip.warp = RegionWarp { enabled: clip.warp.enabled, mode: clip.warp.mode, ..fresh.warp };
            clip.edits.clear();
            clip.next_edit_id = 1;
        })?;
        self.invalidate_clip_rendered(id);
        // The launch's window/tempo overrides were the old sample's (only
        // when the track's launch is this clip).
        if self.audio_clips.launches.get(&track_id).is_some_and(|launch| launch.clip == id.0) {
            if let Some(options) = self.audio_clips.launch_options.get_mut(&track_id) {
                *options = ClipLaunchOptions { quantize: options.quantize, ..ClipLaunchOptions::default() };
            }
        }
        self.audio_clip_guess_tempo(track, id)?;
        // A tempo the seed found already relaunched it.
        if self.audio_clips.store.get(track_id, id).is_some_and(|clip| clip.warp.sample_bpm.is_none()) {
            self.audio_clip_refresh_playing(track, id)?;
        }
        self.audio_clips.view_revision += 1;
        Ok(())
    }

    /// Edit clip `id` of `track`.
    pub fn audio_clip_edit<R>(
        &mut self,
        track: usize,
        id: AudioClipId,
        edit: impl FnOnce(&mut AudioClip) -> R,
    ) -> Result<R, String> {
        let track_id = self.require_clip_track(track)?;
        self.audio_clips.store.edit(track_id, id, edit).ok_or_else(|| format!("no audio clip {} on track {track}", id.0))
    }

    pub fn audio_clip_delete(&mut self, track: usize, id: AudioClipId) -> Result<(), String> {
        let track_id = self.require_clip_track(track)?;
        self.audio_clips.store.delete(track_id, id).ok_or_else(|| format!("no audio clip {} on track {track}", id.0))?;
        self.invalidate_clip_rendered(id);
        if self.audio_clips.active_stamp.as_ref().is_some_and(|s| s.stamp.clip == id) {
            self.audio_clips.active_stamp = None;
        }
        if self.audio_clips.selected == Some((track_id, id)) {
            self.audio_clip_set_selection(None);
        }
        // Deleting the playing clip stops it.
        if self.audio_clips.launches.get(&track_id).is_some_and(|launch| launch.clip == id.0) {
            self.audio_clip_launch(track, None, ClipLaunchOptions::default())?;
        }
        Ok(())
    }

    /// Duplicate clip `id` of `track` into the slot under it, moving every
    /// clip from that slot down one (Ableton's Duplicate); an unplaced
    /// clip's copy is unplaced too. Selects the copy and returns its id.
    pub fn audio_clip_duplicate(&mut self, track: usize, id: AudioClipId) -> Result<AudioClipId, String> {
        let track_id = self.require_clip_track(track)?;
        let original = self.clip_on(track_id, track, id)?.clone();
        let below = original.slot.map(|slot| slot + 1);
        if let Some(below) = below {
            let shifted: Vec<AudioClipId> = self
                .audio_clips
                .store
                .clips(track_id)
                .iter()
                .filter(|clip| clip.slot.is_some_and(|slot| slot >= below))
                .map(|clip| clip.id)
                .collect();
            for other in shifted {
                self.audio_clips.store.edit(track_id, other, |clip| clip.slot = clip.slot.map(|slot| slot + 1));
            }
        }
        self.insert_clip_copy(track_id, original, below)
    }

    /// Copy clip `id` of `track` to the clip clipboard.
    pub fn audio_clip_copy(&mut self, track: usize, id: AudioClipId) -> Result<(), String> {
        let track_id = self.require_clip_track(track)?;
        self.audio_clips.clipboard = Some(self.clip_on(track_id, track, id)?.clone());
        Ok(())
    }

    /// Paste the copied clip into slot `slot` of audio track `track`
    /// (`None`: unplaced), replacing the clip there. Selects the pasted
    /// clip and returns its id.
    pub fn audio_clip_paste(&mut self, track: usize, slot: Option<usize>) -> Result<AudioClipId, String> {
        let track_id = self.require_clip_track(track)?;
        let clip = self.audio_clips.clipboard.clone().ok_or("nothing copied")?;
        if let Some(slot) = slot {
            for other in self.audio_clips.store.ids_in_slot(track_id, slot) {
                self.audio_clip_delete(track, other)?;
            }
        }
        self.insert_clip_copy(track_id, clip, slot)
    }

    /// Clip `id` of `track` (index `track`, for the error).
    fn clip_on(&self, track_id: TrackId, track: usize, id: AudioClipId) -> Result<&AudioClip, String> {
        self.audio_clips.store.get(track_id, id).ok_or_else(|| format!("no audio clip {} on track {track}", id.0))
    }

    /// Copy every clip of `from` onto `to` in the same slot rows and tied
    /// to the same scenes (fresh ids): a duplicated audio track's clips.
    pub(crate) fn audio_clips_copy_track(&mut self, from: usize, to: usize) -> Result<(), String> {
        let from_id = self.require_clip_track(from)?;
        let to_id = self.require_clip_track(to)?;
        let selection = self.audio_clips.selected;
        let mut id_map: HashMap<AudioClipId, AudioClipId> = HashMap::new();
        for clip in self.audio_clips.store.clips(from_id).to_vec() {
            let old_id = clip.id;
            let (slot, scenes) = (clip.slot, clip.scenes.clone());
            let id = self.insert_clip_copy(to_id, clip, slot)?;
            id_map.insert(old_id, id);
            for scene in scenes {
                self.audio_clips.store.tie_to_scene(to_id, id, scene);
            }
        }
        for &new_id in id_map.values() {
            self.audio_clips.store.edit(to_id, new_id, |clip| {
                if let ClipFollowAction::Clip(target) = clip.follow {
                    if let Some(&mapped) = id_map.get(&target) {
                        clip.follow = ClipFollowAction::Clip(mapped);
                    }
                }
            });
        }
        self.audio_clips.selected = selection;
        Ok(())
    }

    /// `clip`'s settings as a new clip of `track_id` in `slot`, selected.
    fn insert_clip_copy(&mut self, track_id: TrackId, clip: AudioClip, slot: Option<usize>) -> Result<AudioClipId, String> {
        let id = AudioClipId(self.board().next_clip_id());
        self.audio_clips.store.insert(track_id, AudioClip { id, slot, scenes: Vec::new(), ..clip });
        self.audio_clip_set_selection(Some((track_id, id)));
        self.audio_clips.view_revision += 1;
        Ok(id)
    }

    /// Resolve `found` on `track_id` into a concrete [`SessionLaunch`].
    fn resolve_clip_launch(
        store: &AudioClipStore,
        track_id: TrackId,
        found: &AudioClip,
        options: ClipLaunchOptions,
        token: u64,
        project_bpm: f64,
    ) -> SessionLaunch {
        let quantize = options.quantize.unwrap_or(LaunchQuantize::Bar);
        let (loop_window, looping) = match options.loop_window {
            Some((start, end)) => ((start.max(0.0), end.max(0.0)), true),
            None => ((found.loop_start as f64, found.loop_end as f64), found.looping),
        };
        let follow_clip = store.resolve_follow(track_id, found).map_or(0, |id| id.0);
        SessionLaunch {
            token,
            clip: found.id.0,
            quantize,
            legato: options.legato,
            issued_beat: options.issued_beat,
            sync_anchor: options.sync_anchor,
            start_frame: options.start_frame.unwrap_or(found.start_frame as f64).max(0.0),
            loop_window,
            looping,
            follow_clip,
            sample_bpm: options
                .sample_bpm
                .filter(|bpm| bpm.is_finite() && *bpm > 0.0)
                .unwrap_or_else(|| found.warp.effective_sample_bpm(project_bpm))
                .clamp(20.0, 400.0),
            anchor_frame: options.anchor_frame.unwrap_or(found.warp.anchor_frame as f64).max(0.0),
            warp: match (found.warp.enabled, found.warp.mode) {
                (false, _) => SessionWarp::Off,
                (true, WarpMode::Beats) => SessionWarp::Beats,
                (true, WarpMode::Complex) => SessionWarp::Complex,
                (true, WarpMode::ComplexPro) => SessionWarp::ComplexPro,
                (true, WarpMode::Repitch) => SessionWarp::Repitch,
            },
            preserve: found.warp.preserve,
            fill: found.warp.fill,
            decay: found.warp.decay,
            transpose: found.transpose,
            gain: gain_from_db(found.gain_db),
        }
    }

    /// Ensure the source audio of every clip reachable via follow actions from
    /// `start` is requested for decode, so follow transitions never stall.
    fn request_follow_chain_decodes(&mut self, track_id: TrackId, start: AudioClipId) {
        let mut visited = HashSet::new();
        let mut sources = Vec::new();
        let mut cursor = Some(start);
        while let Some(id) = cursor {
            if !visited.insert(id) {
                break;
            }
            let Some(clip) = self.audio_clips.store.get(track_id, id) else {
                break;
            };
            sources.push(clip.source.clone());
            for slice in clip.slice_sources() {
                sources.push(slice.to_string());
            }
            cursor = self.audio_clips.store.resolve_follow(track_id, clip);
        }
        for source in sources {
            if !self.audio_clips.failed_sources.contains(&source) {
                self.audio_clips.request_decode(&source);
            }
        }
    }

    /// Launch clip `clip` on `track` (`None`: stop the track) at its
    /// quantize boundary. The launch resolves the clip now, so later clip
    /// edits leave it alone; its source starts decoding if it is not
    /// resident. Returns the launch token.
    pub fn audio_clip_launch(
        &mut self,
        track: usize,
        clip: Option<AudioClipId>,
        options: ClipLaunchOptions,
    ) -> Result<u64, String> {
        let token = if options.token != 0 { options.token } else { self.board().next_token() };
        self.board().note_requested(track, token);
        let track_id = match self.require_clip_track(track) {
            Ok(id) => id,
            Err(error) => {
                // Settled: nobody waits on a launch that cannot sound.
                self.board().mark_dropped(track, token);
                return Err(error);
            }
        };
        if clip.is_some() {
            // The clip claims the track, as a pattern launch does.
            self.clear_arrangement_hold(track);
        }
        let quantize = options.quantize.unwrap_or(LaunchQuantize::Bar);
        let mut launch = SessionLaunch {
            token,
            clip: 0,
            quantize,
            legato: options.legato,
            issued_beat: options.issued_beat,
            sync_anchor: options.sync_anchor,
            ..SessionLaunch::default()
        };
        if let Some(id) = clip {
            let Some(found) = self.audio_clips.store.get(track_id, id).cloned() else {
                self.board().mark_dropped(track, token);
                return Err(format!("no audio clip {} on track {track}", id.0));
            };
            let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
            launch = Self::resolve_clip_launch(&self.audio_clips.store, track_id, &found, options, token, project_bpm);
            self.request_follow_chain_decodes(track_id, id);
            // Launching a clip selects it (Ableton: the Clip View follows).
            self.audio_clips.selected = Some((track_id, id));
            self.audio_clips.launch_options.insert(track_id, options);
            self.audio_clips.view_revision += 1;
        }
        self.audio_clips.launches.insert(track_id, launch);
        self.publish_audio_session_overrides();
        Ok(token)
    }

    /// The audio tracks a launched session clip overrides: the clip plays
    /// in place of the track's arrangement regions (it re-arms on Play)
    /// until the track is stopped or handed back.
    pub fn audio_session_override_tracks(&self) -> Vec<usize> {
        self.audio_clip_tracks()
            .into_iter()
            .filter(|(_, id)| self.audio_clips.launches.get(id).is_some_and(|launch| launch.clip != 0))
            .map(|(track, _)| track)
            .collect()
    }

    /// Publish `audio_session_override_tracks` for the UI (`track.latched`,
    /// `song.manual-latch`), beside the MIDI latch mask.
    pub(crate) fn publish_audio_session_overrides(&self) {
        // Every frame: fold the bits without collecting the tracks.
        let mask = (0..self.tracks.len().min(64))
            .filter(|&track| {
                self.audio_clip_track_id(track)
                    .and_then(|id| self.audio_clips.launches.get(&id))
                    .is_some_and(|launch| launch.clip != 0)
            })
            .fold(0u64, |mask, track| mask | 1 << track);
        self.state.set_audio_session_override_mask(mask);
    }

    /// Back to Arrangement for audio tracks: stop the session clips on
    /// `tracks` at once, so their arrangement regions play again. The
    /// performer's stop, so a recording captures it.
    pub(crate) fn release_audio_session_overrides(&mut self, tracks: &[usize]) -> Vec<String> {
        // Each launch republishes the override mask.
        tracks
            .iter()
            .filter_map(|&track| self.audio_clip_launch(track, None, ClipLaunchOptions::now()).err())
            .collect()
    }

    /// Move clip `id` of `track` to slot row `slot` (`None`: no row) of
    /// audio track `to` (Ableton's clip drag). The clips already in that
    /// row of `to` take the moved clip's old place, so nothing is lost. A
    /// clip leaving a track it plays on stops there at once; the moved clip
    /// becomes the one `to`'s Clip View shows.
    pub fn audio_clip_move(
        &mut self,
        track: usize,
        id: AudioClipId,
        to: usize,
        slot: Option<usize>,
    ) -> Result<(), String> {
        let from_id = self.require_clip_track(track)?;
        let to_id = self.require_clip_track(to)?;
        let old_slot = self.clip_on(from_id, track, id)?.slot;
        if from_id == to_id && slot == old_slot {
            // Dropped where it was: only selected.
            self.audio_clip_set_selection(Some((to_id, id)));
            return Ok(());
        }
        let mut occupants = slot.map_or_else(Vec::new, |slot| self.audio_clips.store.ids_in_slot(to_id, slot));
        occupants.retain(|other| *other != id);
        // The store work cannot fail past this point: both tracks and the
        // clip were checked above.
        let playing = |app: &Self, track_id: TrackId| app.audio_clips.launches.get(&track_id).map(|launch| launch.clip);
        let mut stop = Vec::new();
        if from_id == to_id {
            for other in occupants {
                self.audio_clips.store.edit(from_id, other, |clip| clip.slot = old_slot);
            }
            self.audio_clips.store.edit(from_id, id, |clip| clip.slot = slot);
        } else {
            if playing(self, from_id) == Some(id.0) {
                stop.push(track);
            }
            if occupants.iter().any(|other| playing(self, to_id) == Some(other.0)) {
                stop.push(to);
            }
            for other in occupants {
                // A clip changing track leaves its scene ties behind.
                if let Some(mut clip) = self.audio_clips.store.delete(to_id, other) {
                    clip.slot = old_slot;
                    clip.scenes.clear();
                    self.audio_clips.store.insert(from_id, clip);
                }
            }
            if let Some(mut moved) = self.audio_clips.store.delete(from_id, id) {
                moved.slot = slot;
                moved.scenes.clear();
                self.audio_clips.store.insert(to_id, moved);
            }
        }
        for track in stop {
            let now = ClipLaunchOptions::now();
            self.audio_clip_launch(track, None, now)?;
        }
        self.audio_clips.selected = Some((to_id, id));
        self.audio_clips.view_revision += 1;
        Ok(())
    }

    /// Show clip `id` in `track`'s Clip View without launching it.
    pub fn audio_clip_select(&mut self, track: usize, id: AudioClipId) -> Result<(), String> {
        let track_id = self.require_clip_track(track)?;
        if self.audio_clips.store.get(track_id, id).is_none() {
            return Err(format!("no audio clip {} on track {track}", id.0));
        }
        self.audio_clip_set_selection(Some((track_id, id)));
        Ok(())
    }

    /// The selected clip (its track's stable id and its id), if any.
    pub fn audio_clip_selection(&self) -> Option<(TrackId, AudioClipId)> {
        self.audio_clips.selected
    }

    /// Select a clip (None: none), as `audio_clip_selection` returned it.
    pub fn audio_clip_set_selection(&mut self, selection: Option<(TrackId, AudioClipId)>) {
        if self.audio_clips.selected != selection {
            self.audio_clips.selected = selection;
            self.audio_clips.view_revision += 1;
        }
    }

    /// The clip `track`'s Clip View shows: the selected clip when it is
    /// this track's, else none.
    pub fn audio_clip_shown(&self, track: usize) -> Option<AudioClipId> {
        let track_id = self.audio_clip_track_id(track)?;
        let (selected_track, id) = self.audio_clips.selected?;
        (selected_track == track_id && self.audio_clips.store.get(track_id, id).is_some()).then_some(id)
    }

    /// Committed canvas PCM for `clip` (post-committed-edits when edited, else
    /// raw resident source PCM). O(1) `Arc::clone`, never composites a live
    /// staged overlay.
    pub(crate) fn audio_clip_canvas_pcm(&self, clip: &AudioClip) -> Option<Arc<SourcePcm>> {
        if let Some(rendered) = self.audio_clips.rendered.get(&clip.id) {
            return Some(Arc::clone(&rendered.pcm));
        }
        self.audio_clips.resident(&clip.source).cloned()
    }

    /// Effective PCM for `clip`: evaluated post-edit PCM when edited/staged,
    /// else raw resident source PCM. When a live staged overlay is active on
    /// `clip`, flattens the overlay on demand so exports, bakes, captures, and
    /// tests see the exact audible signal without cloning during live drags.
    pub fn audio_clip_effective_pcm(&self, clip: &AudioClip) -> Option<Arc<SourcePcm>> {
        let canvas = self.audio_clip_canvas_pcm(clip)?;
        if let Some(overlay) = self
            .audio_clips
            .active_stamp
            .as_ref()
            .filter(|s| s.stamp.clip == clip.id)
            .and_then(|s| s.live_overlay.as_deref())
        {
            return Some(Arc::new(overlay.apply_to_pcm(&canvas)));
        }
        Some(canvas)
    }

    /// Effective rate and length in frames for `clip` (post-edit when edited).
    /// Reads canvas metadata in O(1) without compositing a live overlay.
    pub fn audio_clip_effective_info(&self, clip: &AudioClip) -> Option<(u32, usize)> {
        self.audio_clip_canvas_pcm(clip).map(|pcm| (pcm.sample_rate, pcm.frames()))
    }

    /// Effective `SampleBuffer` registry key for `clip` (post-edit when edited).
    pub fn audio_clip_effective_waveform_key(&self, clip: &AudioClip) -> String {
        if let Some(rendered) = self.audio_clips.rendered.get(&clip.id) {
            return rendered.waveform_key.clone();
        }
        clip_waveform_key(&clip.source)
    }

    /// Effective onsets for `clip` (re-analysed post-edit onsets when edited,
    /// falling back to raw source onsets).
    pub fn audio_clip_effective_onsets(&self, clip: &AudioClip) -> Option<(&[u32], u32)> {
        if let Some(rendered) = self.audio_clips.rendered.get(&clip.id) {
            if !rendered.onsets.is_empty() {
                return Some((&rendered.onsets, rendered.pcm.sample_rate));
            }
        }
        self.audio_clip_onsets(&clip.source)
    }

    /// A clip source's decoded rate and length in frames, once resident.
    pub fn audio_clip_source_info(&self, source: &str) -> Option<(u32, usize)> {
        self.audio_clips.resident(source).map(|pcm| (pcm.sample_rate, pcm.frames()))
    }

    /// Whether `source` is decoding.
    pub fn audio_clip_source_loading(&self, source: &str) -> bool {
        self.audio_clips.source_loading(source)
    }

    /// What the Clip View's push depends on beyond the store and the
    /// playing clips: decodes landed and selections moved.
    pub fn audio_clip_view_revision(&self) -> u64 {
        self.audio_clips.view_revision
    }

    /// After an edit of clip `id`: when it is what `track` plays, relaunch
    /// it at once, legato, with the overrides its launch was made with, so
    /// the playing voice takes the edit (a launch is resolved to numbers,
    /// so the voice never sees clip edits otherwise); when it is the
    /// track's current launch while stopped, re-resolve that launch, so
    /// Play starts the edited clip. Returns whether it relaunched.
    pub fn audio_clip_refresh_playing(&mut self, track: usize, id: AudioClipId) -> Result<bool, String> {
        let track_id = self.require_clip_track(track)?;
        let current = self.audio_clips.launches.get(&track_id).is_some_and(|launch| launch.clip == id.0);
        let transport = self.state.is_playing();
        let status = self.board().status(track);
        let sounding = transport && status.playing_clip == id.0;
        let armed = transport && status.armed != 0 && self.audio_clips.launches.get(&track_id).is_some_and(|l| l.token == status.armed && l.clip == id.0);
        // Stopped, the current launch is what Play starts: re-resolve it.
        // Playing, relaunch a sounding clip in place (legato, immediate) —
        // including one reached via a follow action — or re-resolve an armed
        // launch of this clip keeping its quantize boundary.
        if !(sounding || (current && (!transport || armed))) {
            return Ok(false);
        }
        let stored = self.audio_clips.launch_options.get(&track_id).copied().unwrap_or_default();
        let options = if armed {
            ClipLaunchOptions { token: 0, sync_anchor: None, ..stored }
        } else {
            ClipLaunchOptions {
                token: 0,
                quantize: Some(LaunchQuantize::Off),
                legato: sounding,
                issued_beat: None,
                sync_anchor: None,
                ..stored
            }
        };
        // An edit relaunches the clip in place: it is no new launch, and
        // selects nothing (editing another track's clip keeps the Clip View).
        let selection = self.audio_clips.selected;
        self.audio_clip_launch(track, Some(id), options)?;
        self.audio_clips.selected = selection;
        // The stored overrides stay the original launch's.
        self.audio_clips.launch_options.insert(track_id, stored);
        Ok(true)
    }

    /// Decode `source` in the background so a launch of it is instant.
    pub fn audio_clip_preload(&mut self, source: &str) {
        self.audio_clips.request_decode(source);
    }

    /// Make every audio track clip playable and publish it, waiting for
    /// what the frame loop would otherwise land later (the export worker
    /// has none): each clip's source and slice sources decoded and its edit
    /// stack rendered, so a sequencer's slices sound from the first block
    /// and an edited clip sounds edited (docs/audio-slice-events-spec.md).
    /// A source that cannot be read is left to the clip-error report; edits
    /// that do not finish rendering are an error, never silently dropped.
    pub(crate) fn load_audio_clip_sources(&mut self) -> Result<(), String> {
        let clips: Vec<AudioClip> = (0..self.graph.track_node_ids.len())
            .filter_map(|track| self.audio_clip_track_id(track))
            .flat_map(|track_id| self.audio_clips.store.clips(track_id))
            .cloned()
            .collect();
        if clips.is_empty() {
            return Ok(());
        }
        for clip in &clips {
            for source in std::iter::once(clip.source.as_str()).chain(clip.slice_sources()) {
                self.audio_clips.request_decode(source);
            }
        }
        self.wait_for_audio_clip_decodes();
        for clip in &clips {
            self.ensure_audio_clip_ready_for_dry_render(clip)
                .map_err(|error| format!("audio clip {:?}: {error}", clip.name))?;
        }
        self.sync_audio_clips();
        Ok(())
    }

    /// Let go of decoded audio no clip names any more (spec §8: a source
    /// is kept while a clip names it). Deleting a clip used to leave its
    /// source decoded until the next project load, so a session that kept
    /// swapping stems in and out only ever grew. Runs when the clips or the
    /// decoded set changed; a decode that lands after its last clip went is
    /// caught the same way. A source the whole-clip clipboard, the slice
    /// clipboard or the staged stamp still names is kept. The region
    /// players hold their own references and drop them when the track is
    /// republished without the clip. Returns how many sources were freed.
    pub(crate) fn release_unreferenced_clip_audio(&mut self) -> usize {
        let key = (self.audio_clips.store.revision(), self.audio_clips.sources_landed);
        if self.audio_clips.sources_swept == Some(key) {
            return 0;
        }
        self.audio_clips.sources_swept = Some(key);
        let runtime = &self.audio_clips;
        let stamp = runtime.active_stamp.as_ref();
        let named: HashSet<String> = runtime
            .store
            .all()
            .chain(runtime.clipboard.as_ref())
            .chain(stamp.and_then(|stamp| stamp.pre_fold_snapshot.as_ref()))
            .flat_map(|clip| std::iter::once(clip.source.as_str()).chain(clip.slice_sources()))
            .chain(stamp.and_then(|stamp| stamp.stamp.slice_source.as_deref()))
            .chain(runtime.slice_clipboard.as_ref().and_then(|slice| slice.stored_ref.as_deref()))
            .map(str::to_string)
            .collect();
        let before = self.audio_clips.pcm.len();
        self.audio_clips.pcm.retain(|source, _| named.contains(source));
        let freed = before - self.audio_clips.pcm.len();
        let analyses = self.audio_clips.analyses.len();
        self.audio_clips.analyses.retain(|source, _| named.contains(source));
        self.audio_clips.analyzing.retain(|source, _| named.contains(source));
        self.audio_clips.to_analyze.retain(|(source, ..)| named.contains(source));
        self.audio_clips.failed_sources.retain(|source| named.contains(source));
        if freed > 0 {
            // `audio-clips` reports lengths from the decoded set.
            self.audio_clips.source_infos_published = None;
        }
        if self.audio_clips.analyses.len() != analyses {
            self.audio_clips.analyses_landed += 1;
        }
        freed
    }

    /// The decoded sources held and their size in bytes (diagnostics and
    /// the memory tests).
    pub fn audio_clip_resident_audio(&self) -> (usize, usize) {
        let bytes = self.audio_clips.pcm.values().map(|pcm| pcm.samples.len() * std::mem::size_of::<f32>()).sum();
        (self.audio_clips.pcm.len(), bytes)
    }

    /// `track`'s latest launch.
    pub fn audio_clip_current_launch(&self, track: usize) -> Option<SessionLaunch> {
        self.audio_clip_track_id(track).and_then(|id| self.audio_clips.launches.get(&id).copied())
    }

    /// Clip load failures since the last call.
    pub fn take_audio_clip_errors(&mut self) -> Vec<String> {
        std::mem::take(&mut self.audio_clips.failed)
    }

    /// Land decodes, publish each audio track's launch and resident
    /// sources to its region player, and copy the players' status and the
    /// clip index to the natives' board. Every frame; cheap when idle.
    pub fn sync_audio_clips(&mut self) {
        // Track reorders and deletes move the bits; republish each frame.
        self.publish_audio_session_overrides();
        self.audio_clips.drain_decodes();
        self.release_unreferenced_clip_audio();
        // A snapshot retired by the last publish is otherwise only freed by
        // the next one, and would hold its clips' audio until then.
        self.audio_players.reclaim();
        self.poll_clip_bakes();
        self.sync_clip_analyses();
        let players: Vec<(usize, usize, TrackId)> = self
            .graph
            .track_node_ids
            .iter()
            .enumerate()
            .filter_map(|(track, nodes)| {
                let slot = nodes.audio_player?.slot;
                Some((track, slot, self.track_registry.id_at(track)?))
            })
            .collect();
        self.audio_clips.published.retain(|slot, _| players.iter().any(|&(_, live, _)| live == *slot));
        // Where the audio callback sends each track's slices, and the
        // sources slices asked for before they were resident
        // (docs/audio-slice-events-spec.md).
        self.state.audio_player_slots().set_track_slots(players.iter().map(|&(track, slot, _)| (track, slot)));
        for &(_, slot, track_id) in &players {
            let missing = self.audio_players.slice_report(slot).and_then(|report| report.take_missing());
            // A pool voice plays other tracks' clips
            // (docs/voice-pool-spec.md): the clip it missed is its owner's.
            let source = missing
                .and_then(|clip| {
                    std::iter::once(track_id)
                        .chain(players.iter().map(|&(_, _, other)| other))
                        .find_map(|owner| self.audio_clips.store.get(owner, AudioClipId(clip)))
                })
                .map(|clip| clip.source.clone());
            if let Some(source) = source.filter(|source| !self.audio_clips.failed_sources.contains(source)) {
                self.audio_clips.request_decode(&source);
            }
        }
        // The selected clip decodes (along with any slice snapshots its edits
        // reference), so the Clip View draws its post-edit waveform.
        let shown_sources: Vec<String> = self
            .audio_clips
            .selected
            .filter(|(track_id, _)| players.iter().any(|&(_, _, live)| live == *track_id))
            .and_then(|(track_id, id)| self.audio_clips.store.get(track_id, id))
            .map(|clip| {
                let mut srcs = vec![clip.source.clone()];
                srcs.extend(clip.slice_sources().map(str::to_string));
                srcs
            })
            .unwrap_or_default();
        for source in shown_sources {
            if !self.audio_clips.failed_sources.contains(&source) {
                self.audio_clips.request_decode(&source);
            }
        }
        // Also decode slice sources of any clip whose base source is already resident.
        let slice_decodes: Vec<String> = players
            .iter()
            .flat_map(|&(_, _, track_id)| self.audio_clips.store.clips(track_id))
            .filter(|clip| self.audio_clips.resident(&clip.source).is_some())
            .flat_map(|clip| clip.slice_sources().map(str::to_string))
            .collect();
        for source in slice_decodes {
            if !self.audio_clips.failed_sources.contains(&source) {
                self.audio_clips.request_decode(&source);
            }
        }
        self.sync_rendered_clip_edits(&players);
        self.sync_live_stamp_overlay(&players);
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
        let transport_playing = self.state.is_playing();
        // If the audio thread advanced to a follow target under the active
        // launch token, mirror that clip back into `launches` with the same
        // token (so the audio thread does not re-fire) so Mixer, edits,
        // arrangement capture, and Stop->Play all follow it.
        if transport_playing {
            for &(_, slot, track_id) in &players {
                let status = self.audio_players.session_status(slot);
                if status.playing_clip == 0 || status.armed != 0 {
                    continue;
                }
                let followed = self
                    .audio_clips
                    .launches
                    .get(&track_id)
                    .copied()
                    .filter(|l| l.token == status.applied && l.clip != status.playing_clip);
                if let Some(prev) = followed {
                    let next_id = AudioClipId(status.playing_clip);
                    if let Some(clip) = self.audio_clips.store.get(track_id, next_id).cloned() {
                        let mirrored = Self::resolve_clip_launch(
                            &self.audio_clips.store,
                            track_id,
                            &clip,
                            ClipLaunchOptions { quantize: Some(prev.quantize), ..ClipLaunchOptions::default() },
                            prev.token,
                            project_bpm,
                        );
                        self.audio_clips.launches.insert(track_id, mirrored);
                        if let Some(opts) = self.audio_clips.launch_options.get_mut(&track_id) {
                            *opts = ClipLaunchOptions { quantize: opts.quantize, ..ClipLaunchOptions::default() };
                        }
                        self.request_follow_chain_decodes(track_id, next_id);
                    }
                }
            }
        }
        let board = &self.state.audio_player_slots().board;
        for &(track, slot, track_id) in &players {
            let status = self.audio_players.session_status(slot);
            let runtime = &self.audio_clips;
            let launch = runtime.launches.get(&track_id).copied();
            let follow_clips: Vec<SessionLaunch> = runtime
                .store
                .clips(track_id)
                .iter()
                .map(|clip| {
                    Self::resolve_clip_launch(
                        &runtime.store,
                        track_id,
                        clip,
                        ClipLaunchOptions::default(),
                        0,
                        project_bpm,
                    )
                })
                .collect();
            let resident = || {
                runtime.store.clips(track_id).iter().filter(|clip| {
                    runtime.rendered.contains_key(&clip.id) || runtime.resident(&clip.source).is_some()
                })
            };
            let edit_rev = |clip: &AudioClip| runtime.rendered.get(&clip.id).map_or(0, |r| r.edit_rev);
            let overlay_rev = |clip: &AudioClip| {
                runtime
                    .active_stamp
                    .as_ref()
                    .filter(|s| s.stamp.clip == clip.id && s.live_overlay.is_some())
                    .map_or(0, |s| s.overlay_rev)
            };
            let onsets = |clip: &AudioClip| -> Option<&Arc<[u32]>> {
                if let Some(r) = runtime.rendered.get(&clip.id) {
                    if !r.onsets.is_empty() {
                        return Some(&r.onsets);
                    }
                }
                runtime.analyses.get(&clip.source).map(|analysis| &analysis.onsets)
            };
            let key = PublishedSession {
                launch,
                sources: resident()
                    .map(|clip| {
                        (
                            clip.id.0,
                            onsets(clip).map_or(0, |onsets| onsets.len()),
                            markers_key(&clip.warp.markers),
                            edit_rev(clip),
                            overlay_rev(clip),
                        )
                    })
                    .collect(),
                follow_clips: follow_clips.clone(),
            };
            if runtime.published.get(&slot) != Some(&key) {
                let sources = resident()
                    .filter_map(|clip| {
                        let pcm = runtime
                            .rendered
                            .get(&clip.id)
                            .map(|r| Arc::clone(&r.pcm))
                            .or_else(|| runtime.resident(&clip.source).cloned())?;
                        let live_overlay = runtime
                            .active_stamp
                            .as_ref()
                            .filter(|s| s.stamp.clip == clip.id)
                            .and_then(|s| s.live_overlay.as_ref().map(Arc::clone));
                        Some(SessionSource {
                            clip: clip.id.0,
                            pcm,
                            onsets: onsets(clip).map_or_else(|| Arc::from([]), Arc::clone),
                            markers: Arc::from(clip.warp.markers.as_slice()),
                            markers_key: markers_key(&clip.warp.markers),
                            edit_rev: edit_rev(clip),
                            live_overlay,
                        })
                    })
                    .collect();
                self.audio_players
                    .publish_session(slot, AudioSessionPlayback { launch, sources, follow_clips });
                self.audio_clips.published.insert(slot, key);
            }
            self.audio_players.set_session_pitch(slot, board.pitch(track));
            let launch_clip = |token: u64| launch.filter(|launch| launch.token == token).map_or(0, |launch| launch.clip);
            let loading = launch
                .filter(|launch| launch.clip != 0 && launch.token > status.applied)
                .and_then(|launch| self.audio_clips.store.get(track_id, AudioClipId(launch.clip)))
                .is_some_and(|clip| self.audio_clips.source_loading(&clip.source));
            board.publish(track, &status, launch_clip(status.armed), loading);
            if let Some(report) = self.audio_players.slice_report(slot) {
                let (heads, count) = report.active_heads();
                board.publish_slice_heads(track, &heads[..count]);
            } else {
                board.publish_slice_heads(track, &[]);
            }
        }
        let live: Vec<usize> = players.iter().map(|&(track, ..)| track).collect();
        for track in std::mem::take(&mut self.audio_clips.boarded) {
            if !live.contains(&track) {
                board.reset_track(track);
            }
        }
        self.audio_clips.boarded = live;
        let index_key = (self.audio_clips.store.revision(), self.track_registry.generation());
        if self.audio_clips.indexed != Some(index_key) {
            self.audio_clips.indexed = Some(index_key);
            let entries = (0..self.tracks.len())
                .filter_map(|track| Some((track, self.audio_clip_track_id(track)?)))
                .flat_map(|(track, id)| {
                    self.audio_clips.store.clips(id).iter().map(move |clip| ClipIndexEntry {
                        track,
                        id: clip.id.0,
                        source: clip.source.clone(),
                        name: clip.name.clone(),
                        pending: false,
                        clip: clip.clone(),
                    })
                })
                .collect();
            board.replace_index(entries);
        }
        // What `audio-clips` reports as each clip's :frames: its source's
        // length, once decoded.
        if self.audio_clips.source_infos_published != Some(self.audio_clips.sources_landed) {
            self.audio_clips.source_infos_published = Some(self.audio_clips.sources_landed);
            board.replace_source_infos(
                self.audio_clips.pcm.iter().map(|(source, pcm)| (source.clone(), (pcm.sample_rate, pcm.frames()))).collect(),
            );
        }
        if self.audio_clips.source_onsets_published != Some(self.audio_clips.analyses_landed) {
            self.audio_clips.source_onsets_published = Some(self.audio_clips.analyses_landed);
            board.replace_source_onsets(
                self.audio_clips
                    .analyses
                    .iter()
                    .map(|(source, analysis)| (source.clone(), Arc::clone(&analysis.onsets)))
                    .collect(),
            );
        }
        self.observe_clip_capture();
    }

    /// Whether a clip source's analysis is still running.
    pub fn audio_clip_analyses_pending(&self) -> bool {
        !self.audio_clips.analyzing.is_empty()
    }

    /// `source`'s onsets (sorted source frames) and the rate they count,
    /// once analysed.
    pub fn audio_clip_onsets(&self, source: &str) -> Option<(&[u32], u32)> {
        self.audio_clips.analyses.get(source).map(|analysis| (&*analysis.onsets, analysis.sample_rate))
    }

    /// Give clip `id` of `track` the tempo analysis guesses for its source
    /// (Ableton's warp-on-drop), unless its tempo is set first. Only a clip
    /// the user drops in asks: a project's or a package's tempo of `nil`
    /// means "follow the project", and Spores sets its own.
    pub fn audio_clip_guess_tempo(&mut self, track: usize, id: AudioClipId) -> Result<(), String> {
        let track_id = self.require_clip_track(track)?;
        self.audio_clips.awaiting_tempo.insert((track_id, id));
        self.seed_clip_tempos();
        Ok(())
    }

    /// Seed each awaiting clip whose source is analysed, relaunching it in
    /// place when it plays, so what it sounds like follows its new tempo.
    /// One-shots (short hits with no rhythmic loop) default to unwarped and
    /// unlooped instead of being stretched into a 1-bar loop.
    fn seed_clip_tempos(&mut self) {
        let awaiting: Vec<(TrackId, AudioClipId)> = self.audio_clips.awaiting_tempo.iter().copied().collect();
        for (track_id, id) in awaiting {
            let Some(clip) = self.audio_clips.store.get(track_id, id) else {
                self.audio_clips.awaiting_tempo.remove(&(track_id, id));
                continue;
            };
            if clip.warp.sample_bpm.is_some() || !clip.edits.is_empty() {
                self.audio_clips.awaiting_tempo.remove(&(track_id, id));
                continue;
            }
            let Some(analysis) = self.audio_clips.analyses.get(&clip.source).cloned() else {
                continue;
            };
            self.audio_clips.awaiting_tempo.remove(&(track_id, id));
            if analysis.is_one_shot {
                self.audio_clips.store.edit(track_id, id, |clip| {
                    clip.warp.enabled = false;
                    clip.warp.sample_bpm = None;
                    clip.looping = false;
                });
                if let Some(track) = self.track_registry.index_of(track_id) {
                    let _ = self.audio_clip_refresh_playing(track, id);
                }
                self.audio_clips.view_revision += 1;
                continue;
            }
            let Some(bpm) = analysis.bpm else {
                continue;
            };
            self.audio_clips.store.edit(track_id, id, |clip| clip.warp.sample_bpm = Some(bpm));
            if let Some(track) = self.track_registry.index_of(track_id) {
                let _ = self.audio_clip_refresh_playing(track, id);
            }
            self.audio_clips.view_revision += 1;
        }
    }

    /// Queue each newly resident clip source for onset/tempo analysis, and
    /// take in what finished: its onsets (the Clip View's transients and
    /// Beats warp's Transients cuts) and a tempo guess for clips that asked.
    fn sync_clip_analyses(&mut self) {
        for (source, mono, sample_rate) in std::mem::take(&mut self.audio_clips.to_analyze) {
            let frames = mono.len();
            self.submit_audio_source_mono(&analysis_key(&source), mono, sample_rate);
            self.audio_clips.analyzing.insert(source, (sample_rate, frames));
        }
        if self.audio_clips.analyzing.is_empty() {
            return;
        }
        let pending: Vec<(String, (u32, usize))> =
            self.audio_clips.analyzing.iter().map(|(source, &shape)| (source.clone(), shape)).collect();
        for (source, (sample_rate, frames)) in pending {
            let entry = self.audio_source_analysis_entry(&analysis_key(&source));
            let analysis = match entry.as_deref() {
                Some(AnalysisEntry::Pending) => continue,
                Some(AnalysisEntry::Ready(result)) => {
                    let seconds = frames as f64 / f64::from(sample_rate.max(1));
                    let onsets = self.audio_source_onsets(&analysis_key(&source));
                    let is_one_shot = looks_like_one_shot(seconds, onsets.len(), result.bpm);
                    ClipAnalysis {
                        // The audio tracks' onset cache: one Arc for both.
                        onsets,
                        sample_rate,
                        bpm: clip_tempo_guess(seconds, result.bpm),
                        is_one_shot,
                    }
                }
                Some(AnalysisEntry::Failed(_)) | None => ClipAnalysis { sample_rate, ..ClipAnalysis::default() },
            };
            self.audio_clips.analyzing.remove(&source);
            self.audio_clips.analyses.insert(source, analysis);
            self.audio_clips.analyses_landed += 1;
            self.audio_clips.view_revision += 1;
        }
        if !self.audio_clips.awaiting_tempo.is_empty() {
            self.seed_clip_tempos();
        }
    }

    /// The clips of the tracks that exist, for the project file; scene ties
    /// as scene rows.
    pub(crate) fn saved_audio_clips(&self) -> Vec<ProjectAudioClip> {
        let live: Vec<TrackId> = (0..self.tracks.len()).filter_map(|t| self.audio_clip_track_id(t)).collect();
        let mut store = self.audio_clips.store.clone();
        store.retain_tracks(|track| live.contains(&track));
        let mut saved = store.to_project();
        self.state.with_project_scenes(|all| {
            for clip in &mut saved {
                let Some(stored) = store.get(clip.track, clip.id) else {
                    continue;
                };
                clip.tied_scenes = stored.scenes.iter().filter_map(|scene| all.scene_index(*scene)).collect();
            }
        });
        saved
    }

    /// Launching clip `id` (`None`: stopping the track) by hand ties the
    /// scene playing now to it, so that scene plays it (or nothing) when
    /// launched again (docs/audio-session-clips-spec.md). Not while an
    /// arrangement pass records: jamming over a performance leaves the
    /// scenes as they were set up.
    pub fn audio_clip_tie_to_current_scene(&mut self, track: usize, id: Option<AudioClipId>) -> Result<(), String> {
        let track_id = self.require_clip_track(track)?;
        if self.audio_clips.capture.is_some() {
            return Ok(());
        }
        let Some(scene) = self.state.current_scene_id() else {
            return Ok(());
        };
        self.audio_clip_tie(track_id, scene, id);
        Ok(())
    }

    /// Launch what scene `scene` ties on every audio track (Ableton's scene
    /// launch): its clip, or a stop where the scene ties none. A track no
    /// scene is tied to on (no clips, or clips only Lisp launches, as
    /// Spores' rig) is not the scenes' to stop. A scene launch selects
    /// nothing: the clip selected stays. Returns each track's error.
    pub fn audio_clips_launch_scene(&mut self, scene: SceneId, options: impl Fn() -> ClipLaunchOptions) -> Vec<String> {
        self.audio_clips_launch_scene_except(scene, &Default::default(), options)
    }

    /// [`Self::audio_clips_launch_scene`], leaving the `skip` tracks alone.
    pub(crate) fn audio_clips_launch_scene_except(
        &mut self,
        scene: SceneId,
        skip: &std::collections::HashSet<TrackId>,
        options: impl Fn() -> ClipLaunchOptions,
    ) -> Vec<String> {
        let selection = self.audio_clip_selection();
        let mut errors = Vec::new();
        for track in 0..self.tracks.len() {
            let Some(stable) = self.audio_clip_track_id(track) else {
                continue;
            };
            if skip.contains(&stable) {
                continue;
            }
            if self.audio_clips.store.clips(stable).iter().all(|clip| clip.scenes.is_empty()) {
                continue;
            }
            let clip = self.audio_clips.store.clip_for_scene(stable, scene);
            if let Err(error) = self.audio_clip_launch(track, clip, options()) {
                errors.push(error);
            }
        }
        self.audio_clip_set_selection(selection);
        errors
    }

    /// Scene `scene` plays `id` (`None`: nothing) on `track`.
    pub fn audio_clip_tie(&mut self, track_id: TrackId, scene: SceneId, id: Option<AudioClipId>) {
        let changed = match id {
            Some(id) => self.audio_clips.store.tie_to_scene(track_id, id, scene),
            None => self.audio_clips.store.untie_scene(track_id, scene),
        };
        if changed {
            self.audio_clips.view_revision += 1;
        }
    }

    /// Replace the clips with a loaded project's (none: a new project's).
    /// Launches of the old project are forgotten.
    pub(crate) fn load_audio_clips(&mut self, saved: Vec<ProjectAudioClip>) {
        let ties: Vec<(TrackId, AudioClipId, Vec<usize>)> = saved
            .iter()
            .filter(|clip| !clip.tied_scenes.is_empty())
            .map(|clip| (clip.track, clip.id, clip.tied_scenes.clone()))
            .collect();
        let mut store = AudioClipStore::from_project(saved);
        for (track, id, rows) in ties {
            let scenes: Vec<_> =
                self.state.with_project_scenes(|all| rows.into_iter().filter_map(|row| all.scene_id(row)).collect());
            store.edit(track, id, |clip| clip.scenes = scenes);
        }
        if let Some(max) = store.max_id() {
            self.board().reserve_clip_ids_through(max.0);
        }
        // Decoded audio no loaded clip (or edit slice) names is let go.
        let named: HashSet<&str> = (0..self.tracks.len())
            .filter_map(|track| self.track_registry.id_at(track))
            .flat_map(|id| {
                store.clips(id).iter().flat_map(|clip| {
                    std::iter::once(clip.source.as_str()).chain(clip.slice_sources())
                })
            })
            .collect();
        self.audio_clips.pcm.retain(|source, _| named.contains(source.as_str()));
        self.audio_clips.analyses.retain(|source, _| named.contains(source.as_str()));
        self.audio_clips.analyses_landed += 1;
        self.audio_clips.analyzing.retain(|source, _| named.contains(source.as_str()));
        self.audio_clips.to_analyze.retain(|(source, ..)| named.contains(source.as_str()));
        self.audio_clips.awaiting_tempo.clear();
        for rendered in self.audio_clips.rendered.values() {
            eseqlisp::audio::sample::SampleBuffer::unregister(&rendered.waveform_key);
        }
        self.audio_clips.rendered.clear();
        self.audio_clips.edit_cache.clear();
        self.audio_clips.active_stamp = None;
        // Each track's launch is gone: a fresh request per track tells
        // whoever remembers a launch (Spores' memo) that it no longer plays.
        let board = &self.state.audio_player_slots().board;
        for track in 0..self.tracks.len() {
            let token = board.next_token();
            board.note_requested(track, token);
            board.mark_dropped(track, token);
        }
        self.audio_clips.store = store;
        self.audio_clips.launches.clear();
        self.publish_audio_session_overrides();
        self.audio_clips.selected = None;
        self.audio_clips.launch_options.clear();
        self.audio_clips.failed_sources.clear();
        self.audio_clips.view_revision += 1;
        self.audio_clips.indexed = None;
    }
}

mod bake;
pub use bake::{bakes_in_flight, run_clip_bake_worker, PendingBakeSlot};
mod capture;
pub mod edits;
mod sculpt;
pub use sculpt::{StampToTrackResult, StampUpdate, StampViewInfo};
#[cfg(test)]
mod tests;
