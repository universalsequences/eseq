//! Audio tracks, App side (docs/audio-tracks-spec.md): importing audio into
//! the content-addressed audio store, the decoded-source cache, the region
//! editing operations, and publishing each track's regions to its region
//! player.
//!
//! Regions live in the committed arrangement, so every edit here goes
//! through `edit_arrangement` and is one undo step like any clip edit.
//! [`App::sync_audio_track_playback`] runs every frame and republishes a
//! track's snapshot whenever what it would play changed — whatever caused
//! it (an edit, undo, a project load, a tempo change).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;


use crate::analysis::{AnalysisEntry, AnalysisJob, AnalysisResult};
use crate::instruments::warp_map::{markers_key, normalize_markers, WarpMarker};
use crate::audio_track::{AudioTrackPlayback, BeatsWarpConfig, ComplexWarpConfig, LockParam, PlaybackRegion, RegionWarpMap, SourcePcm};
use crate::instruments::beats_warp::{
    one_pole_coeff, BeatsBlock, BeatsFrame, BeatsWarp, FILL_PINGPONG, RATIO_SMOOTH_SECONDS,
};
use crate::instruments::complex_warp::{ComplexBlock, ComplexWarp};
use crate::instruments::{sample_core, warp_grid};
pub use crate::sequencer::FadeHandle;
use crate::app::audio_clips::edits as clip_edits;
use crate::sequencer::{
    audio_frames_to_beats, crossfade_room, crossfade_window, fade_curve_for_midpoint, fade_curve_power,
    regions_abut, AudioClipId, AudioRegion, AudioSourceMeta, ChannelMode, ClipEdit, ClipEditOp, ClipId, EdgeMode,
    EditPos, EditRange, FadeDirection, InstrumentType, ProjectArrangement,
    RegionLockTarget, WarpMode,
};

use super::App;

pub mod recording;
pub use recording::{AudioInputRuntime, AudioInputView, AudioRecordingView};

/// One region as the arrangement and clip editor draw it.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioRegionView {
    pub id: u64,
    pub start_beat: f64,
    pub end_beat: f64,
    pub name: String,
    /// The waveform registry key of the region's source.
    pub waveform_key: String,
    /// Source seconds at the region's start.
    pub offset_seconds: f64,
    /// Source seconds the region spans at the current tempo.
    pub span_seconds: f64,
    pub source_seconds: f64,
    pub sample_rate: u32,
    pub gain_db: f32,
    pub fade_in_seconds: f32,
    pub fade_out_seconds: f32,
    /// The fades in beats as the timeline draws them, and their shapes.
    pub fade_in_beats: f64,
    pub fade_out_beats: f64,
    pub fade_in_curve: f32,
    pub fade_out_curve: f32,
    /// The crossfade with the region before, in beats before and after this
    /// region's start, when one sounds.
    pub crossfade: Option<(f64, f64)>,
    /// Beats before this region's end where the next region's crossfade
    /// begins, when it has one.
    pub crossfade_next_pre: Option<f64>,
    pub muted: bool,
    /// False while the source file is offline (drawn, silent).
    pub loaded: bool,
    /// Semitones.
    pub transpose: f32,
    /// The loop window in source seconds, when the region loops.
    pub loop_seconds: Option<(f64, f64)>,
    pub reversed: bool,
    pub polarity_invert: bool,
    pub channel_mode: ChannelMode,
    pub warp_enabled: bool,
    pub warp_mode: WarpMode,
    /// Effective sample BPM (region's override, else detected analysis BPM, else project BPM).
    pub sample_bpm: f32,
    pub warp_anchor_seconds: f64,
    /// Warp markers as `(source seconds, beat)`.
    pub warp_markers_seconds: Vec<(f64, f64)>,
    pub warp_preserve: i32,
    pub warp_fill: i32,
    pub warp_decay: f32,
}

/// Whether [`App::audio_region_place`] moves the region or places a copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Move,
    Copy,
}

/// The region fields [`App::audio_region_update`] sets; `None` leaves one
/// as it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioRegionPatch {
    pub gain_db: Option<f32>,
    pub fade_in_seconds: Option<f32>,
    pub fade_out_seconds: Option<f32>,
    pub muted: Option<bool>,
    /// Semitones.
    pub transpose: Option<f32>,
    /// Custom clip name; an empty/whitespace string clears the override back to
    /// the source's display name.
    pub name: Option<String>,
    pub reversed: Option<bool>,
    pub polarity_invert: Option<bool>,
    pub channel_mode: Option<ChannelMode>,
    pub warp_enabled: Option<bool>,
    pub warp_mode: Option<WarpMode>,
    pub sample_bpm: Option<f32>,
    /// Multiplicative scale applied to `sample_bpm` (e.g. `0.5` for ÷2, `2.0` for ×2).
    pub warp_scale: Option<f32>,
    pub warp_preserve: Option<i32>,
    pub warp_fill: Option<i32>,
    pub warp_decay: Option<f32>,
    pub warp_anchor_frame: Option<u64>,
    /// Replace the warp markers (normalized on the way in); the region keeps
    /// its beats, so its audio moves under them.
    pub warp_markers: Option<Vec<WarpMarker>>,
    /// Source frame heard at the region's start (its place and length on
    /// the timeline stay).
    pub source_offset: Option<u64>,
    /// A looping region's loop window `[start, end)` in source frames, an
    /// end of 0 meaning the source's end. Ignored while it does not loop.
    pub loop_frames: Option<(u64, u64)>,
}

/// What [`App::audio_region_edit_range`] does to a stretch of a region's
/// source.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RangeEdit {
    Reverse,
    Silence,
    Fade(FadeDirection),
    /// Raise (or lower) the stretch's peak to -0.5 dBFS.
    Normalize,
}

/// Decoded sources and the last snapshot inputs each player was given.
#[derive(Default)]
pub struct AudioTrackRuntime {
    /// Decoded audio by store file name (`<sha256>.wav`).
    pcm: HashMap<String, Arc<SourcePcm>>,
    /// Negative `AnalysisService` buffer ids allocated per store file name.
    analysis_ids: HashMap<String, i32>,
    /// Cached sorted onset frames per store file name once analysis completes.
    onsets: HashMap<String, Arc<[u32]>>,
    /// Per player slot: the regions and tempo its current snapshot was built
    /// from, so unchanged tracks are not republished.
    published: HashMap<usize, PublishedKey>,
    /// What the last sync saw; an unchanged gate skips the per-track
    /// comparison entirely (the sync runs every frame).
    sync_gate: Option<SyncGate>,
    /// Overrides the user-data audio store (tests).
    store_dir: Option<PathBuf>,
    /// Per player slot: every lock target its published snapshot carries
    /// (the regions' locks plus any earlier ones, so a removed lock still
    /// reverts its parameter to the track value).
    lock_targets: HashMap<usize, Vec<RegionLockTarget>>,
    /// The region the clip editor shows (its source's onsets are published).
    edited_region: Option<ClipId>,
    /// In-flight background consolidation jobs (`Cmd+J`), drained on the UI tick.
    pending_consolidates: Vec<std::sync::mpsc::Receiver<Result<ConsolidatedAudio, String>>>,
}

/// Snapshot passed to a background worker for offline audio consolidation.
pub struct ConsolidateSpec {
    pub track: usize,
    pub start_beat: f64,
    pub end_beat: f64,
    pub bpm: f64,
    pub host_rate: u32,
    pub store_dir: PathBuf,
    pub name: String,
    pub had_locks: bool,
    pub playback: AudioTrackPlayback,
}

/// Target and placement metadata for bouncing a track or group bus to a new
/// audio track (docs/audio-tracks-daw-parity-spec.md §5).
#[derive(Clone, Debug, PartialEq)]
pub struct BounceToAudioSpec {
    pub target: crate::bounce::BounceTarget,
    /// Display name for the created audio track and region source.
    pub name: String,
    /// Arrangement beat where the bounced clip starts.
    pub start_beat: f64,
    /// Group to place the new audio track INSIDE (`Some` when bouncing a track
    /// inside a group; `None` when bouncing a top-level group so group FX are
    /// never double-processed).
    pub parent_group_id: Option<u64>,
    /// When true, mute the bounced source track or group bus after committing.
    pub mute_source: bool,
}

/// Completed offline consolidation ready to commit onto the arrangement.
pub struct ConsolidatedAudio {
    pub track: usize,
    pub start_beat: f64,
    pub end_beat: f64,
    pub meta: AudioSourceMeta,
    pub stereo: Vec<f32>,
    pub had_locks: bool,
}

/// Render `spec` offline through the exact production audio-track renderer and
/// store the resulting stereo 32-bit float WAV in the content-addressed store.
pub fn render_and_store_consolidate(spec: ConsolidateSpec) -> Result<ConsolidatedAudio, String> {
    let stereo = spec
        .playback
        .render_offline(spec.start_beat, spec.end_beat, spec.bpm, spec.host_rate);
    let frames = (stereo.len() / 2) as u64;
    if frames == 0 {
        return Err("Nothing to consolidate in the selected range".to_string());
    }
    let bytes = encode_float_wav_bytes(spec.host_rate, 2, &stereo)?;
    let file = crate::audio_input::store_audio_bytes(&spec.store_dir, &bytes)?;
    let meta = AudioSourceMeta {
        file,
        name: spec.name,
        sample_rate: spec.host_rate,
        channels: 2,
        frames,
    };
    Ok(ConsolidatedAudio {
        track: spec.track,
        start_beat: spec.start_beat,
        end_beat: spec.end_beat,
        meta,
        stereo,
        had_locks: spec.had_locks,
    })
}

#[derive(Clone, PartialEq)]
struct PublishedKey {
    regions: Vec<AudioRegion>,
    lock_params: Vec<LockParam>,
    bpm: u32,
    host_rate: u32,
    loaded: usize,
    analysis_gen: u64,
}

#[derive(Clone, PartialEq)]
struct SyncGate {
    /// [`App::audio_view_key`]: song revision, tempo, decoded-source count, analysis generation.
    view: (u64, u32, usize, u64),
    host_rate: u32,
    /// `(track, player slot)` per audio track.
    players: Vec<(usize, usize)>,
    /// The resolved lock parameters per slot that locks anything: a track
    /// value edit (the value a lock reverts to) or an effect rebuild
    /// republishes the snapshot.
    locks: Vec<(usize, Vec<LockParam>)>,
}

impl AudioTrackRuntime {
    /// Where sources live: an explicit override, else `ESEQ_AUDIO_STORE_DIR`
    /// (tests and tools; every App in the process, a bounce's included,
    /// agrees on it), else the user-data audio store.
    pub fn store_dir(&self) -> PathBuf {
        self.store_dir
            .clone()
            .or_else(|| std::env::var_os("ESEQ_AUDIO_STORE_DIR").map(PathBuf::from))
            .unwrap_or_else(|| crate::app_paths::app_paths().audio_dir())
    }

    pub fn set_store_dir(&mut self, dir: PathBuf) {
        self.store_dir = Some(dir);
    }

    pub fn has_store_dir_override(&self) -> bool {
        self.store_dir.is_some() || std::env::var_os("ESEQ_AUDIO_STORE_DIR").is_some()
    }

    /// The waveform registry key the timeline and clip editor draw a source
    /// with (`eseqlisp::audio::sample` registry).
    pub fn waveform_key(&self, meta: &AudioSourceMeta) -> String {
        self.store_dir().join(&meta.file).display().to_string()
    }

    fn insert_pcm(&mut self, meta: &AudioSourceMeta, stereo: Vec<f32>, sample_rate: u32) {
        let path = self.store_dir().join(&meta.file);
        eseqlisp::audio::sample::SampleBuffer::register_stereo(&path, sample_rate, meta.channels, stereo.clone());
        self.pcm.insert(
            meta.file.clone(),
            Arc::new(SourcePcm { samples: stereo.into_boxed_slice(), sample_rate }),
        );
    }
}

/// A sample path's display name: the library title when it has one, else
/// the file stem.
fn source_display_name(path: &Path) -> String {
    crate::sample_db::display_title_for_sample_path(path)
        .or_else(|| path.file_stem().and_then(|stem| stem.to_str()).map(str::to_string))
        .unwrap_or_else(|| "Audio".to_string())
}

impl App {
    pub(crate) fn seconds_per_beat(&self) -> f64 {
        60.0 / self.bpm() as f64
    }

    fn bpm(&self) -> u32 {
        self.state.transport.bpm.load(std::sync::atomic::Ordering::Relaxed).max(1)
    }

    pub fn is_audio_track(&self, track: usize) -> bool {
        self.graph.track_instrument_types.get(track) == Some(&InstrumentType::Audio)
    }

    fn require_audio_track(&self, track: usize) -> Result<(), String> {
        if self.is_audio_track(track) {
            Ok(())
        } else {
            Err(format!("Track {} is not an audio track", track + 1))
        }
    }

    /// Add an audio track at the end of the track list. Like every track it
    /// keeps (empty) scene patterns, which play nothing on an audio track;
    /// its content is its arrangement regions, and its clip lane starts
    /// empty.
    pub fn add_audio_track(&mut self) -> Result<usize, String> {
        let track = self.graph_controller().add_audio_track()?;
        self.state.reconcile_committed_arrangement_track_lanes()?;
        if let Some(mut arrangement) = self.state.committed_arrangement() {
            if arrangement.track_lanes.get(track).is_some_and(|lane| !lane.is_empty()) {
                arrangement.track_lanes[track].clear();
                self.state.set_committed_arrangement(Some(arrangement))?;
            }
        }
        Ok(track)
    }

    /// Copy (or transcode non-WAV formats via `symphonia`) `path` into the
    /// audio store (content-addressed, so importing the same audio twice stores
    /// it once), decode it, and describe it. The returned meta is not yet
    /// registered with the arrangement.
    pub fn import_audio_file(&mut self, path: &Path) -> Result<AudioSourceMeta, String> {
        let path = crate::app_paths::resolve_sample_ref(path);
        let is_wav = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"));
        let (bytes, sample_rate, channels, frames, raw_samples) = if is_wav {
            let bytes = std::fs::read(&path)
                .map_err(|error| format!("Failed to read {}: {error}", path.display()))?;
            let decoded = eseqlisp::audio::sample::decode_wav_bytes(&bytes)
                .map_err(|error| format!("Failed to decode {}: {error}", path.display()))?;
            (bytes, decoded.sample_rate, decoded.channels, decoded.frames as u64, decoded.samples)
        } else {
            let decoded = crate::sample_import::decode_audio_file(&path)
                .map_err(|error| format!("Failed to decode {}: {error}", path.display()))?;
            let ch = decoded.channels.max(1);
            let frames = (decoded.samples.len() / ch as usize) as u64;
            let bytes = encode_float_wav_bytes(decoded.sample_rate, ch, &decoded.samples)?;
            (bytes, decoded.sample_rate, ch, frames, decoded.samples)
        };
        let file = crate::audio_input::store_audio_bytes(&self.audio_tracks.store_dir(), &bytes)?;
        let meta = AudioSourceMeta {
            file,
            name: source_display_name(&path),
            sample_rate,
            channels,
            frames,
        };
        if !self.audio_tracks.pcm.contains_key(&meta.file) {
            let stereo = sample_core::fold_to_stereo(&raw_samples, channels as usize);
            self.submit_audio_source_analysis(&meta.file, &stereo, sample_rate);
            self.audio_tracks.insert_pcm(&meta, stereo, sample_rate);
        }
        Ok(meta)
    }

    /// Persist interleaved stereo f32 PCM into the content-addressed audio
    /// store, cache it for playback/waveforms, and return its `AudioSourceMeta`
    /// (not yet registered with the arrangement). Used when transferring an
    /// edited session clip's post-edit audio into the arrangement.
    pub fn import_audio_pcm(
        &mut self,
        name: String,
        stereo: Vec<f32>,
        sample_rate: u32,
    ) -> Result<AudioSourceMeta, String> {
        let sample_rate = sample_rate.max(1);
        let frames = (stereo.len() / 2) as u64;
        if frames == 0 {
            return Err("Audio PCM has no frames".to_string());
        }
        let bytes = encode_float_wav_bytes(sample_rate, 2, &stereo)?;
        let file = crate::audio_input::store_audio_bytes(&self.audio_tracks.store_dir(), &bytes)?;
        let meta = AudioSourceMeta {
            file,
            name,
            sample_rate,
            channels: 2,
            frames,
        };
        if !self.audio_tracks.pcm.contains_key(&meta.file) {
            self.submit_audio_source_analysis(&meta.file, &stereo, sample_rate);
            self.audio_tracks.insert_pcm(&meta, stereo, sample_rate);
        }
        Ok(meta)
    }

    /// Queue `file`'s onset/tempo analysis (once per key).
    fn submit_audio_source_analysis(&mut self, file: &str, stereo: &[f32], sample_rate: u32) {
        if self.audio_tracks.analysis_ids.contains_key(file) || stereo.is_empty() {
            return;
        }
        self.submit_audio_source_mono(file, Arc::new(stereo_to_mono(stereo)), sample_rate);
    }

    /// [`Self::submit_audio_source_analysis`] with the mixdown already made
    /// (session clips make theirs on the decode thread).
    pub(crate) fn submit_audio_source_mono(&mut self, file: &str, mono: Arc<Vec<f32>>, sample_rate: u32) {
        if self.audio_tracks.analysis_ids.contains_key(file) || mono.is_empty() || sample_rate == 0 {
            return;
        }
        // Clear of -1, which `track_buffer_ids` holds for "no sample", so a
        // sampler without one never reads an audio source's analysis.
        let id = AUDIO_SOURCE_ANALYSIS_ID_BASE - self.audio_tracks.analysis_ids.len() as i32;
        self.audio_tracks.analysis_ids.insert(file.to_string(), id);
        self.sample_analysis.submit(AnalysisJob::new(id, mono, sample_rate));
    }

    /// `file`'s analysis entry: `None` before it was queued.
    pub(crate) fn audio_source_analysis_entry(&self, file: &str) -> Option<Arc<AnalysisEntry>> {
        let &id = self.audio_tracks.analysis_ids.get(file)?;
        self.sample_analysis.cache().get(id)
    }

    fn audio_source_analysis(&self, file: &str) -> Option<AnalysisResult> {
        match self.audio_source_analysis_entry(file)?.as_ref() {
            AnalysisEntry::Ready(result) => Some(result.clone()),
            _ => None,
        }
    }

    pub(crate) fn audio_source_onsets(&mut self, file: &str) -> Arc<[u32]> {
        if let Some(cached) = self.audio_tracks.onsets.get(file) {
            return Arc::clone(cached);
        }
        if let Some(result) = self.audio_source_analysis(file) {
            let arc: Arc<[u32]> = Arc::from(result.onsets_frames.into_boxed_slice());
            self.audio_tracks.onsets.insert(file.to_string(), Arc::clone(&arc));
            return arc;
        }
        Arc::from([])
    }

    /// Decode every source the committed arrangement references that is not
    /// cached yet (project load). A missing file is reported, and its
    /// regions stay drawn and silent.
    pub fn load_audio_sources(&mut self) -> Vec<String> {
        let sources: Vec<AudioSourceMeta> = self
            .state
            .with_committed_arrangement(|arrangement| {
                arrangement
                    .map(|arrangement| arrangement.audio_sources.values().cloned().collect())
                    .unwrap_or_default()
            });
        let mut errors = Vec::new();
        for meta in sources {
            if self.audio_tracks.pcm.contains_key(&meta.file) {
                continue;
            }
            let path = self.audio_tracks.store_dir().join(&meta.file);
            match sample_core::decode_stereo(&path) {
                Ok(decoded) => {
                    let rate = decoded.sample_rate;
                    self.submit_audio_source_analysis(&meta.file, &decoded.samples, rate);
                    self.audio_tracks.insert_pcm(&meta, decoded.samples, rate);
                }
                Err(error) => errors.push(format!("Audio '{}' is offline: {error}", meta.name)),
            }
        }
        errors
    }

    /// Drop samples onto audio track `track` at `beat` (spec §7): each file
    /// becomes a region spanning its whole audio, laid end to end in order.
    /// One undo step; existing regions under the drop are truncated, as a
    /// clip landing on clips is.
    pub fn audio_regions_drop(
        &mut self,
        track: usize,
        beat: f64,
        paths: &[PathBuf],
    ) -> Result<Vec<ClipId>, String> {
        self.require_audio_track(track)?;
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        if !beat.is_finite() || beat < 0.0 {
            return Err(format!("Drop beat must be finite and non-negative (got {beat})"));
        }
        let metas = paths
            .iter()
            .map(|path| self.import_audio_file(path))
            .collect::<Result<Vec<_>, _>>()?;
        let bpm = self.bpm() as f64;
        let spb = self.seconds_per_beat();
        let mut ids = Vec::new();
        self.edit_arrangement("Add audio", |arrangement, _scenes| {
            let mut start = beat;
            for meta in metas {
                let length = audio_frames_to_beats(meta.frames, meta.sample_rate, bpm);
                if !(length > 0.0) {
                    continue;
                }
                let source = arrangement.add_audio_source(meta)?;
                let id = arrangement.allocate_clip_id()?;
                let end = start + length;
                arrangement.occlude_audio_span(track, start, end, spb)?;
                arrangement.insert_audio_region_sorted(track, AudioRegion::new(id, source, start, end));
                arrangement.end_beat = arrangement.end_beat.max(end);
                ids.push(id);
                start = end;
            }
            Ok(())
        })?;
        Ok(ids)
    }

    fn locate_audio_region(
        arrangement: &ProjectArrangement,
        id: ClipId,
    ) -> Result<(usize, AudioRegion), String> {
        arrangement
            .find_audio_region(id)
            .map(|(track, region)| (track, region.clone()))
            .ok_or_else(|| format!("Audio region {} does not exist", id.0))
    }

    /// Move (or copy) a region rigidly to `start_beat`, optionally onto
    /// another audio track. It plays the same audio there and truncates what
    /// it lands on. Returns the placed region's id.
    pub fn audio_region_place(
        &mut self,
        id: ClipId,
        start_beat: f64,
        to_track: Option<usize>,
        mode: Place,
    ) -> Result<ClipId, String> {
        if let Some(track) = to_track {
            self.require_audio_track(track)?;
        }
        let spb = self.seconds_per_beat();
        let label = match mode {
            Place::Move => "Move audio",
            Place::Copy => "Copy audio",
        };
        let mut placed = id;
        self.edit_arrangement(label, |arrangement, _scenes| {
            placed = place_region_in(arrangement, id, start_beat, to_track, spb, mode)?;
            Ok(())
        })?;
        Ok(placed)
    }

    /// Move (or copy) every region in `ids` by `delta_beats`, optionally onto
    /// audio track `to_track` (else each region's own track), as one undo step:
    /// a multi-selection dragged together keeps its spacing and truncates only
    /// what it lands on, never itself. Returns the placed region ids.
    pub fn audio_regions_move(
        &mut self,
        ids: &[ClipId],
        delta_beats: f64,
        to_track: Option<usize>,
        copy: bool,
    ) -> Result<Vec<ClipId>, String> {
        if !delta_beats.is_finite() {
            return Err(format!("Move distance {delta_beats} must be finite"));
        }
        if let Some(track) = to_track {
            self.require_audio_track(track)?;
        }
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        if !copy && delta_beats == 0.0 && to_track.is_none() {
            return Ok(ids.to_vec());
        }
        let spb = self.seconds_per_beat();
        let ids = ids.to_vec();
        let label = if copy { "Copy audio" } else { "Move audio" };
        let mut placed_ids = Vec::with_capacity(ids.len());
        self.edit_arrangement(label, |arrangement, _scenes| {
            let mut moving = Vec::with_capacity(ids.len());
            let mut clearing = Vec::new();
            for id in &ids {
                let (from_track, mut region) = if copy {
                    Self::locate_audio_region(arrangement, *id)?
                } else {
                    arrangement
                        .take_audio_region(*id)
                        .ok_or_else(|| format!("Audio region {} does not exist", id.0))?
                };
                region.start_beat += delta_beats;
                region.end_beat += delta_beats;
                if region.start_beat < -1e-9 {
                    return Err("Regions cannot move before the song start".to_string());
                }
                region.start_beat = region.start_beat.max(0.0);
                if copy {
                    region.id = arrangement.allocate_clip_id()?;
                }
                let track = to_track.unwrap_or(from_track);
                placed_ids.push(region.id);
                // Automation names a device of its own track: it stays
                // behind when the region changes tracks.
                let start = region.start_beat - delta_beats;
                let end = region.end_beat - delta_beats;
                let automation = (track == from_track)
                    .then(|| arrangement.track_automation_in(track, start, end));
                if !copy && automation.is_some() {
                    clearing.push((track, start, end));
                }
                moving.push((track, region, automation));
            }
            for (track, start, end) in clearing {
                arrangement.occlude_track_automation(track, start, end)?;
            }
            for (track, region, automation) in moving {
                if let Some(lanes) = automation {
                    let len = region.end_beat - region.start_beat;
                    arrangement.paste_track_automation(track, &lanes, region.start_beat, len)?;
                }
                arrangement.occlude_audio_span(track, region.start_beat, region.end_beat, spb)?;
                arrangement.end_beat = arrangement.end_beat.max(region.end_beat);
                arrangement.insert_audio_region_sorted(track, region);
            }
            Ok(())
        })?;
        Ok(placed_ids)
    }

    /// Paste copies of `ids` so the earliest lands at `at_beat`, keeping
    /// their spacing, onto audio track `to_track` (else each one's own
    /// track). One undo step.
    pub fn audio_regions_paste(
        &mut self,
        ids: &[ClipId],
        at_beat: f64,
        to_track: Option<usize>,
    ) -> Result<Vec<ClipId>, String> {
        if let Some(track) = to_track {
            self.require_audio_track(track)?;
        }
        if !at_beat.is_finite() || at_beat < 0.0 {
            return Err(format!("Paste beat must be finite and non-negative (got {at_beat})"));
        }
        let spb = self.seconds_per_beat();
        let ids = ids.to_vec();
        let mut pasted = Vec::new();
        self.edit_arrangement("Paste audio", |arrangement, _scenes| {
            let mut sources = ids
                .iter()
                .map(|id| Self::locate_audio_region(arrangement, *id).map(|(_, region)| region))
                .collect::<Result<Vec<_>, _>>()?;
            sources.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
            let Some(anchor) = sources.first().map(|region| region.start_beat) else {
                return Ok(());
            };
            for region in sources {
                let start = at_beat + (region.start_beat - anchor);
                pasted.push(place_region_in(arrangement, region.id, start, to_track, spb, Place::Copy)?);
            }
            Ok(())
        })?;
        Ok(pasted)
    }

    /// Copy `[start_seconds, end_seconds)` of region `id`'s SOURCE, as the
    /// clip editor's range selection does, into an arrangement clipboard of
    /// one audio region on its track. The range need not lie inside the part
    /// the region plays: any stretch of the source copies, at the region's
    /// gain and pitch, not looping. Paste lands it exactly at the cursor.
    pub fn audio_source_range_copy(
        &self,
        id: ClipId,
        start_seconds: f64,
        end_seconds: f64,
    ) -> Result<crate::app::song_region::ArrangementClipboard, String> {
        let arrangement = self.require_arrangement()?;
        let (track, region) = Self::locate_audio_region(&arrangement, id)?;
        let meta = arrangement.region_source(&region)?;
        let rate = meta.sample_rate as f64;
        let source_seconds = meta.duration_seconds();
        let start = start_seconds.max(0.0);
        let end = end_seconds.min(source_seconds);
        if !start.is_finite() || !end.is_finite() || end <= start {
            return Err("The selected audio range has no length".to_string());
        }
        let len_beats = region.beats_between(start * rate, end * rate, self.seconds_per_beat(), meta.sample_rate);
        let slice = AudioRegion {
            start_beat: 0.0,
            end_beat: len_beats,
            source_offset: (start * rate).round() as u64,
            loop_enabled: false,
            loop_start: 0,
            loop_end: 0,
            ..region
        };
        Ok(crate::app::song_region::ArrangementClipboard {
            len_beats,
            audio: vec![(track, vec![slice])],
            ..Default::default()
        })
    }

    /// Duplicate a region right after itself.
    pub fn audio_region_duplicate(&mut self, id: ClipId) -> Result<ClipId, String> {
        let region = self
            .require_arrangement()
            .and_then(|arrangement| Self::locate_audio_region(&arrangement, id).map(|(_, r)| r))?;
        self.audio_region_place(id, region.end_beat, None, Place::Copy)
    }

    /// Resize a region to `[start_beat, end_beat)`. The left edge trims into
    /// the source (the audio under the remaining span does not move); the
    /// right edge only changes where it stops. Growing over a neighbour
    /// truncates it.
    pub fn audio_region_resize(
        &mut self,
        id: ClipId,
        start_beat: f64,
        end_beat: f64,
    ) -> Result<(), String> {
        if !start_beat.is_finite() || start_beat < 0.0 || !(end_beat > start_beat) {
            return Err(format!(
                "An audio region needs a positive span (got [{start_beat}, {end_beat}))"
            ));
        }
        let spb = self.seconds_per_beat();
        self.edit_arrangement("Resize audio", move |arrangement, _scenes| {
            let (track, region) = Self::locate_audio_region(arrangement, id)?;
            let meta = arrangement.region_source(&region)?;
            let delta_beats = if region.reversed && region.loop_window().is_none() {
                region.end_beat - end_beat
            } else {
                start_beat - region.start_beat
            };
            let from = region.source_offset as f64;
            if region.source_frame_after(from, delta_beats, spb, meta.sample_rate) < 0.0 {
                return Err("The region already starts at the beginning of its audio".to_string());
            }
            let offset = region.played_frame_from(from, delta_beats, spb, meta.sample_rate).round() as u64;
            if offset >= meta.frames {
                return Err("The region start is past the end of its audio".to_string());
            }
            let mut resized = region;
            resized.start_beat = start_beat;
            resized.end_beat = end_beat;
            resized.source_offset = offset;
            resized.clamp_fades(spb);
            arrangement.take_audio_region(id);
            arrangement.occlude_audio_span(track, start_beat, end_beat, spb)?;
            arrangement.insert_audio_region_sorted(track, resized);
            arrangement.end_beat = arrangement.end_beat.max(end_beat);
            Ok(())
        })
    }

    /// Time-stretch a warped region by dragging its right edge (`Shift+drag`)
    /// to `end_beat`: keeps the exact same source audio span and scales
    /// `warp.sample_bpm` proportionally to fit the new beat length.
    /// If the region is not warped or loops, falls back to normal right-edge
    /// resize.
    pub fn audio_region_stretch(&mut self, id: ClipId, end_beat: f64, live: bool) -> Result<(), String> {
        if !end_beat.is_finite() {
            return Err(format!("Stretch end beat {end_beat} must be finite"));
        }
        let project_bpm = self.bpm() as f64;
        let spb = self.seconds_per_beat();
        let merge_key = live.then(|| crate::app::history::MergeKey::new(format!("audio-stretch-{}", id.0)));
        self.edit_arrangement_keyed("Stretch audio", merge_key, move |arrangement, _scenes| {
            let (track, region) = Self::locate_audio_region(arrangement, id)?;
            if !(end_beat > region.start_beat) {
                return Err(format!(
                    "An audio region needs a positive span (got [{}, {end_beat}))",
                    region.start_beat
                ));
            }
            let old_len = region.end_beat - region.start_beat;
            let new_len = (end_beat - region.start_beat).max(1.0 / 64.0);
            let rate = arrangement.region_source(&region)?.sample_rate;
            let mut stretched = region;
            let pivot = stretched.marker_map(spb, rate).map(|map| map.beat_at(stretched.source_offset as f64));
            if let (Some(pivot), false, true) = (pivot, stretched.loop_enabled, old_len > 1e-6) {
                // Markers: the same audio over more (or fewer) beats, so
                // every marker's beat scales about the one playing at the
                // start, and the tempo past the markers with them.
                let scale = new_len / old_len;
                for marker in &mut stretched.warp.markers {
                    marker.beat = pivot + (marker.beat - pivot) * scale;
                }
                let bpm = stretched.warp.effective_sample_bpm(project_bpm) * scale;
                stretched.warp.sample_bpm = Some(bpm.clamp(20.0, 400.0) as f32);
                stretched.end_beat = stretched.start_beat + new_len;
            } else if stretched.warp.enabled && !stretched.loop_enabled && old_len > 1e-6 {
                let old_bpm = stretched.warp.effective_sample_bpm(project_bpm);
                let new_bpm = (old_bpm * (new_len / old_len)).clamp(20.0, 400.0);
                let actual_end = stretched.start_beat + old_len * (new_bpm / old_bpm);
                stretched.warp.sample_bpm = Some(new_bpm as f32);
                stretched.end_beat = actual_end;
            } else {
                stretched.end_beat = end_beat;
            }
            stretched.clamp_fades(spb);
            let final_end = stretched.end_beat;
            arrangement.take_audio_region(id);
            arrangement.occlude_audio_span(track, stretched.start_beat, final_end, spb)?;
            arrangement.insert_audio_region_sorted(track, stretched);
            arrangement.end_beat = arrangement.end_beat.max(final_end);
            Ok(())
        })
    }

    /// Slip-edit a region: shift the audio content inside fixed timeline edges
    /// by `delta_beats` (positive moves the waveform right, pulling earlier-in-
    /// playback source frames in from the left). Clamped to `[0, source_frames - 1]`,
    /// or folded inside the loop window when looping. With `live`, a drag
    /// coalesces into one undo step.
    pub fn audio_region_slip(&mut self, id: ClipId, delta_beats: f64, live: bool) -> Result<(), String> {
        if !delta_beats.is_finite() {
            return Err(format!("Slip delta {delta_beats} must be finite"));
        }
        if delta_beats == 0.0 {
            return Ok(());
        }
        let spb = self.seconds_per_beat();
        let merge_key = live.then(|| crate::app::history::MergeKey::new(format!("audio-slip-{}", id.0)));
        self.edit_arrangement_keyed("Slip audio", merge_key, move |arrangement, _scenes| {
            let (_, region) = Self::locate_audio_region(arrangement, id)?;
            let meta = arrangement.region_source(&region)?;
            // Forward (or looping): moving waveform right (+delta_beats) shifts
            // `source_offset` earlier (through the warp markers, if any).
            // Reversed non-looping: moving waveform right pulls higher source
            // frames in.
            let from = region.source_offset as f64;
            let raw_offset = if region.reversed && region.loop_window().is_none() {
                from + region.source_frame_delta(delta_beats, spb, meta.sample_rate)
            } else {
                region.source_frame_after(from, -delta_beats, spb, meta.sample_rate)
            };
            let next_offset = if region.loop_window().is_some() {
                region.wrapped_frame_from(from, -delta_beats, spb, meta.sample_rate).round() as u64
            } else {
                raw_offset.round().clamp(0.0, meta.frames.saturating_sub(1) as f64) as u64
            };
            region_mut(arrangement, id)?.source_offset = next_offset.min(meta.frames.saturating_sub(1));
            Ok(())
        })
    }

    /// Split a region at `beat`; both parts keep playing the exact same audio.
    pub fn audio_region_split(&mut self, id: ClipId, beat: f64) -> Result<ClipId, String> {
        let spb = self.seconds_per_beat();
        let mut tail_id = None;
        self.edit_arrangement("Split audio", |arrangement, _scenes| {
            let (track, region) = Self::locate_audio_region(arrangement, id)?;
            if !(beat > region.start_beat && beat < region.end_beat) {
                return Err(format!("Beat {beat} is not inside the region"));
            }
            let rate = arrangement.region_source(&region)?.sample_rate;
            let mut tail = region.tail_at(beat, spb, rate);
            tail.id = arrangement.allocate_clip_id()?;
            tail_id = Some(tail.id);
            let mut head = region.head_at(beat, spb, rate);
            arrangement.take_audio_region(id);
            // The fade-out belonged to the region's end, which the tail has.
            head.fade_out_seconds = 0.0;
            head.fade_out_curve = 0.0;
            head.clamp_fades(spb);
            tail.clamp_fades(spb);
            arrangement.insert_audio_region_sorted(track, head);
            arrangement.insert_audio_region_sorted(track, tail);
            Ok(())
        })?;
        tail_id.ok_or_else(|| "Split produced no region".to_string())
    }

    pub fn audio_regions_delete(&mut self, ids: &[ClipId]) -> Result<(), String> {
        let ids = ids.to_vec();
        self.edit_arrangement("Delete audio", move |arrangement, _scenes| {
            for id in &ids {
                let (track, region) = arrangement
                    .take_audio_region(*id)
                    .ok_or_else(|| format!("Audio region {} does not exist", id.0))?;
                arrangement.occlude_track_automation(track, region.start_beat, region.end_beat)?;
            }
            Ok(())
        })
    }

    /// Set the source window a region plays, as the clip editor's start and
    /// end markers do (Ableton clip view): the region keeps its timeline
    /// start and plays `length_seconds` of its source from `offset_seconds`,
    /// so its end moves with the length. What it grows over is truncated.
    /// With `live`, a field drag is one undo step.
    pub fn audio_region_set_window(
        &mut self,
        id: ClipId,
        offset_seconds: f64,
        length_seconds: f64,
        live: bool,
    ) -> Result<(), String> {
        if !offset_seconds.is_finite() || offset_seconds < 0.0 || !(length_seconds > 0.0) {
            return Err(format!(
                "A clip window needs a start at or after 0 and a positive length (got {offset_seconds}, {length_seconds})"
            ));
        }
        let spb = self.seconds_per_beat();
        let merge_key =
            live.then(|| crate::app::history::MergeKey::new(format!("audio-window-{}", id.0)));
        self.edit_arrangement_keyed("Audio clip window", merge_key, move |arrangement, _scenes| {
            let (track, region) = Self::locate_audio_region(arrangement, id)?;
            let meta = arrangement.region_source(&region)?;
            let offset = (offset_seconds * meta.sample_rate as f64).round() as u64;
            if offset >= meta.frames {
                return Err("The clip start is past the end of its audio".to_string());
            }
            let mut windowed = region.clone();
            windowed.source_offset = offset;
            if region.loop_enabled {
                // A looping region's window is its loop; its length on the
                // timeline is separate (extending it repeats the loop).
                let end = ((offset_seconds + length_seconds) * meta.sample_rate as f64).round() as u64;
                windowed.loop_start = offset;
                windowed.loop_end = end.min(meta.frames).max(offset + 1);
                arrangement.take_audio_region(id);
                arrangement.insert_audio_region_sorted(track, windowed);
                return Ok(());
            }
            let from = windowed.source_offset as f64;
            let length_frames = length_seconds * meta.sample_rate as f64;
            windowed.end_beat = region.start_beat + windowed.beats_between(from, from + length_frames, spb, meta.sample_rate);
            arrangement.take_audio_region(id);
            arrangement.occlude_audio_span(track, windowed.start_beat, windowed.end_beat, spb)?;
            arrangement.end_beat = arrangement.end_beat.max(windowed.end_beat);
            arrangement.insert_audio_region_sorted(track, windowed);
            Ok(())
        })
    }

    /// Turn a region's loop on or off. Turning it on loops the audio the
    /// region plays now, so nothing changes until the region is extended.
    pub fn audio_region_set_loop(&mut self, id: ClipId, enabled: bool) -> Result<(), String> {
        let spb = self.seconds_per_beat();
        self.edit_arrangement("Audio clip loop", move |arrangement, _scenes| {
            let (_, region) = Self::locate_audio_region(arrangement, id)?;
            let meta = arrangement.region_source(&region)?;
            let mut looped = region.clone();
            looped.loop_enabled = enabled;
            if enabled {
                let end = region.source_frame_after(
                    region.source_offset as f64,
                    region.end_beat - region.start_beat,
                    spb,
                    meta.sample_rate,
                );
                looped.loop_start = region.source_offset;
                looped.loop_end = end.round().min(meta.frames as f64) as u64;
                if looped.loop_end <= looped.loop_start {
                    return Err("The region plays no audio to loop".to_string());
                }
            }
            *region_mut(arrangement, id)? = looped;
            Ok(())
        })
    }

    /// Apply `patch` to a region: clip gain (dB), edge fades (seconds),
    /// mute, pitch (semitones; warp off, so speed follows), and optional
    /// display name. With `live`, consecutive calls for the same region
    /// coalesce into one undo step (a slider or knob drag).
    pub fn audio_region_update(&mut self, id: ClipId, patch: AudioRegionPatch, live: bool) -> Result<(), String> {
        self.audio_regions_update(&[id], patch, live)
    }

    /// Apply `patch` to every region in `ids` as one undo step.
    pub fn audio_regions_update(
        &mut self,
        ids: &[ClipId],
        patch: AudioRegionPatch,
        live: bool,
    ) -> Result<(), String> {
        if ids.is_empty() {
            return Ok(());
        }
        let AudioRegionPatch {
            gain_db,
            fade_in_seconds,
            fade_out_seconds,
            muted,
            transpose,
            name,
            reversed,
            polarity_invert,
            channel_mode,
            warp_enabled,
            warp_mode,
            sample_bpm,
            warp_scale,
            warp_preserve,
            warp_fill,
            warp_decay,
            warp_anchor_frame,
            warp_markers,
            source_offset,
            loop_frames,
        } = patch;
        for value in [
            gain_db,
            fade_in_seconds,
            fade_out_seconds,
            transpose,
            sample_bpm,
            warp_scale,
            warp_decay,
        ]
        .into_iter()
        .flatten()
        {
            if !value.is_finite() {
                return Err(format!("Audio region parameter {value} must be finite"));
            }
        }
        if let Some(scale) = warp_scale {
            if !(scale > 0.0) {
                return Err(format!("Warp scale must be positive (got {scale})"));
            }
        }
        let project_bpm = self.bpm() as f64;
        let spb = self.seconds_per_beat();
        // Snapshot detected analysis results (if ready) for any regions whose
        // warp is being enabled for the first time without an explicit BPM.
        let mut detected_seeds: HashMap<ClipId, (f32, u64)> = HashMap::new();
        if warp_enabled == Some(true) && sample_bpm.is_none() {
            let candidates: Vec<(ClipId, String)> = self.state.with_committed_arrangement(|arr| {
                let Some(arr) = arr else {
                    return Vec::new();
                };
                ids.iter()
                    .filter_map(|&id| {
                        let (_, region) = arr.find_audio_region(id)?;
                        if region.warp.sample_bpm.is_some() {
                            return None;
                        }
                        let meta = arr.audio_source(region.source)?;
                        Some((id, meta.file.clone()))
                    })
                    .collect()
            });
            for (id, file) in candidates {
                if let Some(result) = self.audio_source_analysis(&file) {
                    if result.bpm.is_finite() && (20.0..=400.0).contains(&result.bpm) {
                        detected_seeds.insert(id, (result.bpm, result.downbeat_frame.unwrap_or(0) as u64));
                    }
                }
            }
        }
        let timing_changed = warp_enabled.is_some()
            || warp_mode.is_some()
            || sample_bpm.is_some()
            || warp_scale.is_some();
        let merge_key = live.then(|| {
            let joined: Vec<String> = ids.iter().map(|id| id.0.to_string()).collect();
            crate::app::history::MergeKey::new(format!("audio-region-{}", joined.join(",")))
        });
        let ids = ids.to_vec();
        self.edit_arrangement_keyed("Audio region", merge_key, move |arrangement, _scenes| {
            for id in &ids {
                let (track, existing) = Self::locate_audio_region(arrangement, *id)?;
                let meta = arrangement.region_source(&existing)?.clone();
                let old_span_frames = existing.source_frame_after(
                    existing.source_offset as f64,
                    (existing.end_beat - existing.start_beat).max(0.0),
                    spb,
                    meta.sample_rate,
                ) - existing.source_offset as f64;
                let next_neighbor_start = arrangement
                    .audio_lane(track)
                    .iter()
                    .find(|candidate| candidate.start_beat >= existing.end_beat - 1e-6 && candidate.id != *id)
                    .map(|candidate| candidate.start_beat);
                let region = region_mut(arrangement, *id)?;
                if let Some(gain) = gain_db {
                    region.gain_db = gain.clamp(-60.0, 24.0);
                }
                if let Some(fade) = fade_in_seconds {
                    region.fade_in_seconds = fade.max(0.0);
                }
                if let Some(fade) = fade_out_seconds {
                    region.fade_out_seconds = fade.max(0.0);
                }
                if let Some(muted) = muted {
                    region.muted = muted;
                }
                if let Some(semitones) = transpose {
                    region.transpose = semitones.clamp(-48.0, 48.0);
                }
                if let Some(ref custom_name) = name {
                    let trimmed = custom_name.trim();
                    region.name = (!trimmed.is_empty()).then(|| trimmed.to_string());
                }
                if let Some(reversed) = reversed {
                    region.reversed = reversed;
                }
                if let Some(polarity_invert) = polarity_invert {
                    region.polarity_invert = polarity_invert;
                }
                if let Some(channel_mode) = channel_mode {
                    region.channel_mode = channel_mode;
                }
                if let Some(enabled) = warp_enabled {
                    let enabling = enabled && !region.warp.enabled;
                    region.warp.enabled = enabled;
                    if enabling && region.warp.sample_bpm.is_none() && sample_bpm.is_none() {
                        if let Some(&(bpm, downbeat)) = detected_seeds.get(id) {
                            region.warp.sample_bpm = Some(bpm);
                            if region.warp.anchor_frame == 0 {
                                region.warp.anchor_frame = downbeat.min(meta.frames);
                            }
                        } else {
                            region.warp.sample_bpm = Some(project_bpm.clamp(20.0, 400.0) as f32);
                        }
                    }
                }
                if let Some(mode) = warp_mode {
                    region.warp.mode = mode;
                }
                if let Some(bpm) = sample_bpm {
                    region.warp.sample_bpm = Some(bpm.clamp(20.0, 400.0));
                }
                if let Some(scale) = warp_scale {
                    let current = region.warp.effective_sample_bpm(project_bpm);
                    region.warp.sample_bpm = Some((current * scale as f64).clamp(20.0, 400.0) as f32);
                }
                if let Some(preserve) = warp_preserve {
                    region.warp.preserve = preserve.clamp(0, warp_grid::PRESERVE_TRANSIENTS);
                }
                if let Some(fill) = warp_fill {
                    region.warp.fill = fill.clamp(0, FILL_PINGPONG);
                }
                if let Some(decay) = warp_decay {
                    region.warp.decay = decay.clamp(0.0, 1.0);
                }
                if let Some(anchor) = warp_anchor_frame {
                    region.warp.anchor_frame = anchor.min(meta.frames);
                }
                if let Some(markers) = &warp_markers {
                    region.warp.markers = markers.clone();
                    normalize_markers(&mut region.warp.markers);
                }
                if let Some(offset) = source_offset {
                    region.source_offset = offset.min(meta.frames.saturating_sub(1));
                }
                if region.loop_enabled {
                    if let Some((start, end)) = loop_frames {
                        let end = if end == 0 { meta.frames } else { end.min(meta.frames) };
                        if end <= start {
                            return Err("The loop needs a positive length".to_string());
                        }
                        (region.loop_start, region.loop_end) = (start, end);
                    }
                    // Playback enters the loop from its start point, so that
                    // point is never past the loop's end.
                    if region.source_offset >= region.loop_end {
                        region.source_offset = region.loop_start;
                    }
                }
                if timing_changed && !region.loop_enabled && old_span_frames > 0.0 {
                    let from = region.source_offset as f64;
                    let new_beats = region.beats_between(from, from + old_span_frames, spb, meta.sample_rate);
                    if new_beats.is_finite() {
                        let mut desired_end = region.start_beat + new_beats.max(1.0 / 64.0);
                        if let Some(limit) = next_neighbor_start {
                            desired_end = desired_end.min(limit);
                        }
                        if desired_end > region.start_beat {
                            region.end_beat = desired_end;
                            region.clamp_fades(spb);
                        }
                    }
                }
                let new_end = region.end_beat;
                arrangement.end_beat = arrangement.end_beat.max(new_end);
            }
            Ok(())
        })
    }

    /// Apply `edit` to source seconds `[start, end)` of region `id`: the
    /// edited audio becomes a new source this region alone plays, so other
    /// regions of the same recording are untouched and undo brings the
    /// original back. The source keeps its length, so nothing moves.
    pub fn audio_region_edit_range(
        &mut self,
        id: ClipId,
        start_seconds: f64,
        end_seconds: f64,
        edit: RangeEdit,
        edge: EdgeMode,
    ) -> Result<(), String> {
        if !start_seconds.is_finite() || !end_seconds.is_finite() {
            return Err("The selection must be finite".to_string());
        }
        let arrangement = self.require_arrangement()?;
        let (_, region) = Self::locate_audio_region(&arrangement, id)?;
        let meta = arrangement.region_source(&region)?.clone();
        let pcm = Arc::clone(
            self.audio_tracks
                .pcm
                .get(&meta.file)
                .ok_or_else(|| format!("Audio '{}' is offline", meta.name))?,
        );
        let frame = |seconds: f64| (seconds.max(0.0) * f64::from(pcm.sample_rate)).round() as usize;
        let start = frame(start_seconds.min(end_seconds));
        let end = frame(start_seconds.max(end_seconds)).min(pcm.frames());
        if end <= start {
            return Err("Select a stretch of the clip's audio".to_string());
        }
        let range = EditRange {
            start: EditPos::Frames { frame: start as f64 },
            end: EditPos::Frames { frame: end as f64 },
        };
        let xfade_ms = 3.0;
        let (op, label) = match edit {
            RangeEdit::Reverse => (ClipEditOp::Reverse { range, edge, xfade_ms }, "Reverse audio range"),
            RangeEdit::Silence => (ClipEditOp::Silence { range, edge, xfade_ms }, "Silence audio range"),
            RangeEdit::Fade(direction) => (ClipEditOp::Fade { range, direction, curve: 1.0 }, "Fade audio range"),
            RangeEdit::Normalize => {
                let peak = clip_edits::region_peak(&pcm, start, end);
                if peak < 1e-6 {
                    return Err("The selection is silent".to_string());
                }
                let gain_db = (20.0 * (10f32.powf(-0.5 / 20.0) / peak).log10()).clamp(-48.0, 24.0);
                (ClipEditOp::Gain { range, gain_db, xfade_ms }, "Normalize audio range")
            }
        };
        let edited = clip_edits::evaluate_clip_stack(
            AudioClipId(0),
            &pcm,
            &[],
            self.bpm() as f64,
            0.0,
            &[ClipEdit { id: 1, bypassed: false, op }],
            None,
            &|_| None,
            &mut clip_edits::ClipEditCache::default(),
        );
        let meta = self.import_audio_pcm(meta.name, edited.samples.to_vec(), edited.sample_rate)?;
        self.edit_arrangement(label, move |arrangement, _scenes| {
            let source = arrangement.add_audio_source(meta)?;
            region_mut(arrangement, id)?.source = source;
            Ok(())
        })
    }

    /// The clip editor shows region `id` (`None`: no region).
    pub fn set_edited_audio_region(&mut self, id: Option<ClipId>) {
        self.audio_tracks.edited_region = id;
    }

    /// The region the clip editor shows with its track and its source's
    /// file, while it exists.
    pub fn edited_audio_region(&self) -> Option<(usize, ClipId, String)> {
        let id = self.audio_tracks.edited_region?;
        self.state.with_committed_arrangement(|arrangement| {
            let arrangement = arrangement?;
            let (track, region) = arrangement.find_audio_region(id)?;
            Some((track, id, arrangement.audio_source(region.source)?.file.clone()))
        })
    }

    /// `file`'s onsets in seconds, once it has been analysed.
    pub fn audio_source_onset_seconds(&self, file: &str) -> Vec<f64> {
        let (Some(onsets), Some(pcm)) = (self.audio_tracks.onsets.get(file), self.audio_tracks.pcm.get(file)) else {
            return Vec::new();
        };
        onsets.iter().map(|&frame| f64::from(frame) / f64::from(pcm.sample_rate.max(1))).collect()
    }

    /// Normalize every region in `ids` non-destructively by scanning peak
    /// amplitude across its active source span and setting `gain_db` to hit
    /// `target_db` (default -0.3 dBFS). Silent regions are skipped; one undo step.
    pub fn audio_regions_normalize(&mut self, ids: &[ClipId], target_db: f32) -> Result<usize, String> {
        if !target_db.is_finite() {
            return Err(format!("Normalize target {target_db} dB must be finite"));
        }
        if ids.is_empty() {
            return Ok(0);
        }
        let spb = self.seconds_per_beat();
        let arrangement = self.require_arrangement()?;
        let mut updates: Vec<(ClipId, f32)> = Vec::new();
        for &id in ids {
            let (_, region) = Self::locate_audio_region(&arrangement, id)?;
            let meta = arrangement.region_source(&region)?;
            let pcm = self
                .audio_tracks
                .pcm
                .get(&meta.file)
                .ok_or_else(|| format!("Audio '{}' is offline", meta.name))?;
            let (start_frame, end_frame) = active_source_frame_range(&region, pcm, spb);
            let mut peak = 0.0_f32;
            for frame in start_frame..end_frame {
                let i = frame * 2;
                let (l, r) = region.channel_mode.apply(pcm.samples[i], pcm.samples[i + 1]);
                peak = peak.max(l.abs()).max(r.abs());
            }
            if peak > 1e-7 {
                let peak_db = 20.0 * peak.log10();
                let gain_db = (target_db - peak_db).clamp(-60.0, 24.0);
                updates.push((id, gain_db));
            }
        }
        if updates.is_empty() {
            return Ok(0);
        }
        let count = updates.len();
        self.edit_arrangement("Normalize audio", move |arrangement, _scenes| {
            for (id, gain_db) in updates {
                region_mut(arrangement, id)?.gain_db = gain_db;
            }
            Ok(())
        })?;
        Ok(count)
    }

    /// Standalone audition of an audio region's active window (or swept clip
    /// editor `range_seconds`) through `audio::preview` (post clip gain, pitch,
    /// polarity, channel mode, and reverse). Passing `stop = true` stops preview.
    pub fn audio_region_audition(
        &self,
        id: ClipId,
        range_seconds: Option<(f64, f64)>,
        stop: bool,
    ) -> Result<bool, String> {
        if stop {
            crate::audio::preview::stop();
            return Ok(false);
        }
        let spb = self.seconds_per_beat();
        let arrangement = self.require_arrangement()?;
        let (_, region) = Self::locate_audio_region(&arrangement, id)?;
        let meta = arrangement.region_source(&region)?;
        let pcm = self
            .audio_tracks
            .pcm
            .get(&meta.file)
            .ok_or_else(|| format!("Audio '{}' is offline", meta.name))?;
        let total_frames = pcm.frames();
        let (start_frame, end_frame) = match range_seconds {
            Some((start, end)) if start.is_finite() && end.is_finite() && end > start => {
                let rate = pcm.sample_rate.max(1) as f64;
                let a = (start.max(0.0) * rate).round() as usize;
                let b = (end.max(0.0) * rate).round() as usize;
                (a.min(total_frames), b.min(total_frames))
            }
            _ => active_source_frame_range(&region, pcm, spb),
        };
        if end_frame <= start_frame {
            return Err("Nothing to audition in the selected audio range".to_string());
        }
        let count = end_frame - start_frame;
        let gain = 10f32.powf(region.gain_db / 20.0) * if region.polarity_invert { -1.0 } else { 1.0 };
        let looping = region.loop_enabled && range_seconds.is_none();
        let project_bpm = self.bpm() as f64;
        if region.warp.enabled && region.warp.mode == WarpMode::Beats {
            let host_rate = self.graph.sample_rate.max(1) as f32;
            let sample_bpm = region.warp.effective_sample_bpm(project_bpm);
            let target_ratio = (project_bpm / sample_bpm).clamp(0.05, 16.0) as f32;
            let src_rate = pcm.sample_rate.max(1) as f64;
            let src_per_host = (src_rate / host_rate as f64) as f32;
            let out_frames = ((count as f64) / (target_ratio as f64 * src_per_host as f64))
                .round()
                .clamp(1.0, (host_rate as f64) * 120.0) as usize;
            let b_start = start_frame as f64;
            let b_end = end_frame as f64;
            let mirror_sum = b_start + b_end - 1.0;
            let onsets = self
                .audio_source_analysis(&meta.file)
                .map(|r| r.onsets_frames)
                .unwrap_or_default();
            let virtual_onsets: Vec<u32> = if region.reversed {
                let mut m: Vec<u32> = onsets
                    .into_iter()
                    .filter(|&f| (f as usize) >= start_frame && (f as usize) < end_frame)
                    .map(|f| (start_frame + end_frame - 1).saturating_sub(f as usize) as u32)
                    .collect();
                m.reverse();
                m
            } else {
                onsets
            };
            let anchor = if region.reversed {
                mirror_sum - region.warp.anchor_frame as f64
            } else {
                region.warp.anchor_frame as f64
            };
            let block = BeatsBlock {
                start: b_start,
                end: b_end,
                host_sample_rate: host_rate,
                src_per_host,
                target_ratio,
                ratio_coeff: one_pole_coeff(host_rate, RATIO_SMOOTH_SECONDS),
                fill: region.warp.fill,
                decay: region.warp.decay,
                region_loop: looping,
            };
            let next_boundary = |after: f64| {
                warp_grid::next_segment_boundary(
                    after,
                    anchor,
                    sample_bpm,
                    src_rate,
                    region.warp.preserve,
                    &virtual_onsets,
                )
            };
            let frame = BeatsFrame {
                read_step: src_per_host * region.speed() as f32,
                timeline_mul: 1.0,
                scrub_frames: 0.0,
            };
            let read = |pos: f64| -> (f32, f32) {
                let src_pos = if region.reversed { mirror_sum - pos } else { pos };
                sample_core::read_stereo_at(&pcm.samples, src_pos)
            };
            let mut warp = BeatsWarp::default();
            warp.reset(b_start, target_ratio, &next_boundary);
            let mut rendered = Vec::with_capacity(out_frames * 2);
            for _ in 0..out_frames {
                let out = warp.tick(&block, &frame, &next_boundary, &read);
                let (l, r) = region.channel_mode.apply(out.left, out.right);
                rendered.push(l * gain);
                rendered.push(r * gain);
            }
            crate::audio::preview::play_region(
                Arc::new(rendered),
                host_rate as u32,
                0,
                out_frames,
                looping,
            );
            return Ok(true);
        }
        if region.warp.enabled && matches!(region.warp.mode, WarpMode::Complex | WarpMode::ComplexPro) {
            let host_rate = self.graph.sample_rate.max(1) as f32;
            let sample_bpm = region.warp.effective_sample_bpm(project_bpm);
            let target_ratio = (project_bpm / sample_bpm).clamp(0.05, 16.0) as f32;
            let src_rate = pcm.sample_rate.max(1) as f64;
            let src_per_host = (src_rate / host_rate as f64) as f32;
            let out_frames = ((count as f64) / (target_ratio as f64 * src_per_host as f64))
                .round()
                .clamp(1.0, (host_rate as f64) * 120.0) as usize;
            let b_start = start_frame as f64;
            let b_end = end_frame as f64;
            let b_len = (b_end - b_start).max(1.0);
            let mirror_sum = b_start + b_end - 1.0;
            let block = ComplexBlock {
                start: b_start,
                end: b_end,
                src_sample_rate: src_rate as f32,
                host_sample_rate: host_rate,
                src_per_host,
                target_ratio,
                ratio_coeff: one_pole_coeff(host_rate, RATIO_SMOOTH_SECONDS),
                pitch_ratio: region.speed() as f32,
                region_loop: looping,
                formant_preserve: region.warp.mode == WarpMode::ComplexPro,
            };
            let step = f64::from(target_ratio) * f64::from(src_per_host);
            let read = |pos: f64| -> (f32, f32) {
                let p = if looping {
                    b_start + (pos - b_start).rem_euclid(b_len)
                } else if pos < b_start || pos >= b_end {
                    return (0.0, 0.0);
                } else {
                    pos
                };
                let src_pos = if region.reversed { mirror_sum - p } else { p };
                sample_core::read_stereo_at(&pcm.samples, src_pos)
            };
            let mut warp = ComplexWarp::new();
            warp.reset_mapped(b_start, &block, &|d| b_start + d * step, &read);
            let mut rendered = Vec::with_capacity(out_frames * 2);
            for i in 0..out_frames {
                let cur = b_start + i as f64 * step;
                let out = warp.tick_mapped(&block, cur, &|d| cur + d * step, &read);
                let (l, r) = region.channel_mode.apply(out.left, out.right);
                rendered.push(l * gain);
                rendered.push(r * gain);
            }
            crate::audio::preview::play_region(
                Arc::new(rendered),
                host_rate as u32,
                0,
                out_frames,
                looping,
            );
            return Ok(true);
        }
        let mut rendered = Vec::with_capacity(count * 2);
        if region.reversed {
            for frame in (start_frame..end_frame).rev() {
                let i = frame * 2;
                let (l, r) = region.channel_mode.apply(pcm.samples[i], pcm.samples[i + 1]);
                rendered.push(l * gain);
                rendered.push(r * gain);
            }
        } else {
            for frame in start_frame..end_frame {
                let i = frame * 2;
                let (l, r) = region.channel_mode.apply(pcm.samples[i], pcm.samples[i + 1]);
                rendered.push(l * gain);
                rendered.push(r * gain);
            }
        }
        let warp_ratio = if region.warp.enabled {
            project_bpm / region.warp.effective_sample_bpm(project_bpm)
        } else {
            1.0
        };
        let effective_rate = (pcm.sample_rate as f64 * warp_ratio * region.speed()).round().max(1.0) as u32;
        crate::audio::preview::play_region(Arc::new(rendered), effective_rate, 0, count, looping);
        Ok(true)
    }

    /// Drag a region's fade handle on the timeline (Ableton's fade
    /// handles): a length handle to song beat `value`, a curve handle to the
    /// 0..1 level `value` its fade passes at its midpoint. Fades never
    /// overlap and crossfades stay within the audio each region has past the
    /// shared edge. With `live`, a drag is one undo step.
    pub fn audio_region_fade(&mut self, id: ClipId, handle: FadeHandle, value: f64, live: bool) -> Result<(), String> {
        if !value.is_finite() {
            return Err(format!("Fade position {value} must be finite"));
        }
        let spb = self.seconds_per_beat();
        let merge_key = live.then(|| crate::app::history::MergeKey::new(format!("audio-fade-{}", id.0)));
        self.edit_arrangement_keyed("Audio fade", merge_key, move |arrangement, _scenes| {
            let (track, region) = Self::locate_audio_region(arrangement, id)?;
            let lane = arrangement.audio_lane(track);
            let index = lane.iter().position(|candidate| candidate.id == id).unwrap_or(0);
            let prev = index.checked_sub(1).map(|i| lane[i].clone()).filter(|prev| regions_abut(prev, &region));
            let next = lane.get(index + 1).cloned().filter(|next| regions_abut(&region, next));
            let length = region.length_seconds(spb);
            let seconds = |beats: f64| (beats * spb) as f32;
            match handle {
                FadeHandle::InCurve => region_mut(arrangement, id)?.fade_in_curve = fade_curve_for_midpoint(value),
                FadeHandle::OutCurve => region_mut(arrangement, id)?.fade_out_curve = fade_curve_for_midpoint(value),
                FadeHandle::In => {
                    let into = value - region.start_beat;
                    // Left past the start: crossfade with the region
                    // before, as long as the drag, when either has audio past
                    // the cut to blend. It sits before the cut as far as this
                    // region has audio before its start, and runs on past the
                    // cut over the other's audio after its end for the rest.
                    let room = match prev.as_ref() {
                        Some(prev) if into < 0.0 => room(arrangement, prev, &region, spb)?,
                        _ => (0.0, 0.0),
                    };
                    if let (Some(prev), true) = (prev.as_ref(), room.0 + room.1 > 0.0) {
                        let (pre_room, post_room) = room;
                        let want = seconds(-into);
                        let pre = want.min(pre_room);
                        let post = (want - pre).min(post_room);
                        set_crossfade(arrangement, prev.id, id, pre, post)?;
                    } else {
                        let this = region_mut(arrangement, id)?;
                        this.fade_in_seconds = seconds(into.max(0.0)).min((length as f32 - this.fade_out_seconds).max(0.0));
                        this.crossfade_pre_seconds = 0.0;
                        this.crossfade_post_seconds = 0.0;
                    }
                }
                FadeHandle::Out => {
                    let past = value - region.end_beat;
                    // Right past the end: the mirror of the fade-in's
                    // crossfade, after the cut first, before it for the rest.
                    let room = match next.as_ref() {
                        Some(next) if past > 0.0 => room(arrangement, &region, next, spb)?,
                        _ => (0.0, 0.0),
                    };
                    if let (Some(next), true) = (next.as_ref(), room.0 + room.1 > 0.0) {
                        let (pre_room, post_room) = room;
                        let want = seconds(past);
                        let post = want.min(post_room);
                        let pre = (want - post).min(pre_room);
                        set_crossfade(arrangement, id, next.id, pre, post)?;
                    } else {
                        let this = region_mut(arrangement, id)?;
                        this.fade_out_seconds = seconds((-past).max(0.0)).min((length as f32 - this.fade_in_seconds).max(0.0));
                        if let Some(next) = next {
                            let after = region_mut(arrangement, next.id)?;
                            after.crossfade_pre_seconds = 0.0;
                            after.crossfade_post_seconds = 0.0;
                        }
                    }
                }
                FadeHandle::CrossfadeEnd => {
                    // On the later region: the window's end, after its start.
                    let Some(prev) = prev else {
                        return Err("The region has no crossfade".to_string());
                    };
                    let (_, post_room) = room(arrangement, &prev, &region, spb)?;
                    region_mut(arrangement, id)?.crossfade_post_seconds =
                        seconds((value - region.start_beat).max(0.0)).min(post_room);
                }
                FadeHandle::CrossfadeStart => {
                    // On the earlier region: the window's start, before its end.
                    let Some(next) = next else {
                        return Err("The region has no crossfade".to_string());
                    };
                    let (pre_room, _) = room(arrangement, &region, &next, spb)?;
                    region_mut(arrangement, next.id)?.crossfade_pre_seconds =
                        seconds((region.end_beat - value).max(0.0)).min(pre_room);
                }
            }
            Ok(())
        })
    }

    /// The lock target for effect parameter `slot`:`param` of the effect
    /// `track`'s slot holds now; `None` when there is no such parameter.
    fn effect_lock_target(&self, track: usize, slot: usize, param: usize) -> Option<RegionLockTarget> {
        let descriptor = self.graph.effect_descriptors.get(track)?.get(slot)?;
        (param < descriptor.params.len()).then(|| RegionLockTarget::Effect {
            slot: slot as u16,
            effect: descriptor.name.clone(),
            param: param as u16,
        })
    }

    /// Whether `track`'s slot still holds `effect` (the one rule, exact, by
    /// which a stored lock applies).
    fn slot_holds(&self, track: usize, slot: usize, effect: &str) -> bool {
        (self.graph.effect_descriptors.get(track))
            .and_then(|chain| chain.get(slot))
            .is_some_and(|descriptor| descriptor.name == effect)
    }

    /// Lock (`Some`) or unlock (`None`) each `(param, value)` of effect slot
    /// `slot` on every region in `ids`, all on `track` (eseq-a921), as one
    /// undo step: while a region plays its locks replace the track values,
    /// like step p-locks. With `live`, consecutive calls for the same
    /// regions and slot coalesce into one undo step (a knob drag).
    pub fn audio_region_set_effect_locks(
        &mut self,
        track: usize,
        ids: &[ClipId],
        slot: usize,
        values: &[(usize, Option<f32>)],
        live: bool,
    ) -> Result<(), String> {
        self.require_audio_track(track)?;
        if ids.is_empty() {
            return Err("No audio region to lock".to_string());
        }
        if values.iter().any(|(_, value)| value.is_some_and(|value| !value.is_finite())) {
            return Err("A region lock value must be finite".to_string());
        }
        let locks = values
            .iter()
            .map(|&(param, value)| {
                let target = self
                    .effect_lock_target(track, slot, param)
                    .ok_or_else(|| format!("Track {track} has no effect parameter {slot}:{param}"))?;
                Ok((target, value))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let mut sorted = ids.to_vec();
        sorted.sort_by_key(|id| id.0);
        let merge_key = live.then(|| {
            let ids: Vec<String> = sorted.iter().map(|id| id.0.to_string()).collect();
            crate::app::history::MergeKey::new(format!("audio-region-lock-{}-{slot}", ids.join(",")))
        });
        let label = if values.iter().any(|(_, value)| value.is_some()) {
            "Lock region parameter"
        } else {
            "Clear region lock"
        };
        self.edit_arrangement_keyed(label, merge_key, move |arrangement, _scenes| {
            for &id in &sorted {
                let (owner, region) = arrangement
                    .find_audio_region_mut(id)
                    .ok_or_else(|| format!("Audio region {} does not exist", id.0))?;
                if owner != track {
                    return Err(format!("Audio region {} is not on track {track}", id.0));
                }
                for (target, value) in &locks {
                    region.set_lock(target.clone(), *value);
                }
            }
            Ok(())
        })
    }

    /// Select `regions` on `track` for locking (`None`: no region), as the
    /// arrangement's clip selection: effect edits on that track then lock
    /// them, and its knobs show their locks.
    pub fn set_audio_lock_selection(&mut self, selection: Option<(usize, Vec<ClipId>)>) {
        let selection = selection.filter(|(track, regions)| self.is_audio_track(*track) && !regions.is_empty());
        if self.state.audio_lock_view().selection == selection {
            return;
        }
        self.state.audio_lock_view().selection = selection;
        self.refresh_audio_lock_view();
    }

    /// The regions an effect edit on `track` locks right now.
    pub fn audio_lock_regions(&self, track: usize) -> Option<Vec<ClipId>> {
        self.state.audio_lock_view().regions_for(track).map(<[ClipId]>::to_vec)
    }

    /// Recompute what the knobs show for region locks: the selection's
    /// surviving regions, the first one's locks and every locked parameter,
    /// counting only locks whose slot still holds their effect.
    pub(crate) fn refresh_audio_lock_view(&mut self) {
        let selection = self.state.audio_lock_view().selection.clone();
        let (selection, shown, locked) = self.state.with_committed_arrangement(|arrangement| {
            let (mut shown, mut locked) = (Vec::new(), Vec::new());
            let Some(arrangement) = arrangement else {
                return (None, shown, locked);
            };
            let selection = selection.and_then(|(track, regions)| {
                let lane = arrangement.audio_lane(track);
                let regions: Vec<ClipId> =
                    regions.into_iter().filter(|id| lane.iter().any(|region| region.id == *id)).collect();
                (!regions.is_empty()).then_some((track, regions))
            });
            let first = selection.as_ref().map(|(track, regions)| (*track, regions[0]));
            for (track, lane) in arrangement.audio_lanes.iter().enumerate() {
                for region in lane {
                    for lock in &region.locks {
                        let RegionLockTarget::Effect { slot, effect, param } = &lock.target;
                        let (slot, param) = (*slot as usize, *param as usize);
                        if !self.slot_holds(track, slot, effect) {
                            continue;
                        }
                        if !locked.contains(&(track, slot, param)) {
                            locked.push((track, slot, param));
                        }
                        if first == Some((track, region.id)) {
                            shown.push(((slot, param), lock.value));
                        }
                    }
                }
            }
            (selection, shown, locked)
        });
        let mut view = self.state.audio_lock_view();
        view.selection = selection;
        view.shown = shown;
        view.locked = locked;
        // The params projection checks this before taking the view's lock.
        self.state.set_audio_locks_present(view.selection.is_some() || !view.locked.is_empty());
    }

    /// Clear every lock on effect parameter `slot`:`param` across `track`'s
    /// regions (the knob menu's "Clear p-locks").
    pub fn audio_track_clear_effect_locks(&mut self, track: usize, slot: usize, param: usize) -> Result<(), String> {
        let ids: Vec<ClipId> = self
            .audio_region_effect_locks(track, slot, param)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        self.audio_region_set_effect_locks(track, &ids, slot, &[(param, None)], false)
    }

    /// `(region, value)` for every region on `track` locking effect
    /// parameter `slot`:`param` of the effect the slot holds now.
    pub fn audio_region_effect_locks(&self, track: usize, slot: usize, param: usize) -> Vec<(ClipId, f32)> {
        let Some(target) = self.effect_lock_target(track, slot, param) else {
            return Vec::new();
        };
        self.state.with_committed_arrangement(|arrangement| {
            arrangement
                .map(|arrangement| {
                    arrangement
                        .audio_lane(track)
                        .iter()
                        .filter_map(|region| Some((region.id, region.lock(&target)?)))
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    /// An audio track has ONE fx and mixer state: every scene cell it holds
    /// shares the track sound's entities, so a row apply, a scene launch, a
    /// Stop resync or a view switch all install the same values, and an edit
    /// lands in the one sound wherever it is routed. A cell that drifted
    /// (a new scene, an older project, an undo) is re-linked here and the
    /// track sound reinstalled, so what plays is what the panel shows.
    fn link_audio_track_sounds(&mut self, players: &[(usize, usize)]) {
        // Runs every frame: read first, and take the write lock (which bumps
        // the scenes revision) only when a cell actually drifted.
        let drifted = self.state.with_project_scenes(|scenes| {
            players.iter().any(|&(track, _)| scenes.track_pool_drifted_from_track_sound(track))
        });
        if !drifted {
            return;
        }
        let relinked: Vec<usize> = self.state.with_scenes_mut(|scenes| {
            players
                .iter()
                .map(|&(track, _)| track)
                .filter(|&track| scenes.link_track_pool_to_track_sound(track))
                .collect()
        });
        for track in relinked {
            self.after_sound_repoint(track);
            self.push_track_volume(track);
            self.push_track_pan(track);
        }
        self.state.publish_scheduler_snapshot();
    }

    /// Publish each audio track's regions to its player when what it would
    /// play changed. Cheap when nothing did: one arrangement borrow and a
    /// gate comparison (song revision, tempo, sources, players).
    pub fn sync_audio_track_playback(&mut self) {
        self.audio_players.reclaim();
        // Session clips publish on their own pointer, every frame.
        self.sync_audio_clips();
        let bpm = self.bpm();
        let host_rate = self.graph.sample_rate as f32;
        let players: Vec<(usize, usize)> = self
            .graph
            .track_node_ids
            .iter()
            .enumerate()
            .filter_map(|(track, nodes)| nodes.audio_player.map(|player| (track, player.slot)))
            .collect();
        // A scene launch never latches an audio track: it has no session
        // content, so its lane keeps showing (and playing) the timeline.
        self.state.set_audio_track_lane_mask(
            players.iter().filter(|(track, _)| *track < 64).fold(0, |mask, (track, _)| mask | 1 << track),
        );
        if players.is_empty() {
            return;
        }
        self.link_audio_track_sounds(&players);
        let locks = self.gate_locks(&players);
        let gate = SyncGate { view: self.audio_view_key(), host_rate: host_rate.to_bits(), players, locks };
        if self.audio_tracks.sync_gate.as_ref() == Some(&gate) {
            return;
        }
        // Forget snapshots of players that are gone (track deleted, project
        // reloaded).
        self.audio_tracks
            .published
            .retain(|slot, _| gate.players.iter().any(|&(_, live)| live == *slot));
        let players = gate.players.clone();
        let loaded = self.audio_tracks.pcm.len();
        let analysis_gen = gate.view.3;
        // Pre-populate onset Arcs for any loaded audio sources whose analysis finished.
        let files_to_cache: Vec<String> = self
            .audio_tracks
            .analysis_ids
            .keys()
            .filter(|file| !self.audio_tracks.onsets.contains_key(*file))
            .cloned()
            .collect();
        for file in files_to_cache {
            let _ = self.audio_source_onsets(&file);
        }
        let mut publish = Vec::new();
        self.state.with_committed_arrangement(|arrangement| {
            for &(track, slot) in &players {
                let regions = arrangement
                    .map(|arrangement| arrangement.audio_lane(track).to_vec())
                    .unwrap_or_default();
                // This snapshot's lock targets: its regions' plus the last
                // snapshot's (reverted to the track value), while they
                // still resolve.
                let (mut targets, mut lock_params): (Vec<RegionLockTarget>, Vec<LockParam>) = Default::default();
                let earlier = self.audio_tracks.lock_targets.get(&slot).into_iter().flatten();
                for target in regions.iter().flat_map(|region| region.locks.iter().map(|lock| &lock.target)).chain(earlier) {
                    if targets.contains(target) {
                        continue;
                    }
                    if let Some(param) = self.resolve_region_lock(track, target) {
                        targets.push(target.clone());
                        lock_params.push(param);
                    }
                }
                let key = PublishedKey {
                    regions,
                    lock_params,
                    bpm,
                    host_rate: host_rate.to_bits(),
                    loaded,
                    analysis_gen,
                };
                if self.audio_tracks.published.get(&slot) == Some(&key) {
                    continue;
                }
                let audible: Vec<(&AudioRegion, &AudioSourceMeta, &Arc<SourcePcm>)> = key
                    .regions
                    .iter()
                    .filter(|region| !region.muted)
                    .filter_map(|region| {
                        let meta = arrangement?.audio_source(region.source)?;
                        Some((region, meta, self.audio_tracks.pcm.get(&meta.file)?))
                    })
                    .collect();
                let spb = 60.0 / bpm.max(1) as f64;
                let playback = AudioTrackPlayback {
                    regions: audible
                        .iter()
                        .enumerate()
                        .map(|(index, &(region, meta, pcm))| {
                            let onsets = self
                                .audio_tracks
                                .onsets
                                .get(&meta.file)
                                .cloned()
                                .unwrap_or_else(|| Arc::from([]));
                            let mut playing = playback_region(region, pcm, onsets, spb, host_rate);
                            // Only the region heard just before can crossfade:
                            // a muted or offline neighbour leaves a plain edge.
                            if let Some((pre, post)) = index
                                .checked_sub(1)
                                .and_then(|i| crossfade_window(audible[i].0, audible[i].1, region, meta, spb))
                            {
                                playing.xfade_pre = pre * host_rate as f64;
                                playing.xfade_post = post * host_rate as f64;
                            }
                            playing.locks = region
                                .locks
                                .iter()
                                .filter_map(|lock| {
                                    let index = targets.iter().position(|target| *target == lock.target)?;
                                    Some((index as u16, lock.value))
                                })
                                .collect();
                            playing
                        })
                        .collect(),
                    lock_params: key.lock_params.clone(),
                    generation: 0, // set by `publish`
                };
                publish.push((slot, key, playback, targets));
            }
        });
        for (slot, key, playback, targets) in publish {
            self.audio_players.publish(slot, playback);
            self.audio_tracks.published.insert(slot, key);
            if targets.is_empty() {
                self.audio_tracks.lock_targets.remove(&slot);
            } else {
                self.audio_tracks.lock_targets.insert(slot, targets);
            }
        }
        self.refresh_audio_lock_view();
        // The gate's locks reflect the targets just published, so the next
        // frame does not see a spurious change.
        let mut gate = gate;
        gate.locks = self.gate_locks(&gate.players);
        self.audio_tracks.sync_gate = Some(gate);
    }

    /// The gate's lock parameters: each locking slot's targets, resolved now
    /// (a track value edit or an effect rebuild moves them).
    fn gate_locks(&self, players: &[(usize, usize)]) -> Vec<(usize, Vec<LockParam>)> {
        players
            .iter()
            .filter_map(|&(track, slot)| {
                let targets = self.audio_tracks.lock_targets.get(&slot)?;
                Some((slot, targets.iter().filter_map(|target| self.resolve_region_lock(track, target)).collect()))
            })
            .collect()
    }

    /// Where a region lock on `track` writes and the track value it
    /// reverts to; `None` when its slot is gone or holds another effect.
    fn resolve_region_lock(&self, track: usize, target: &RegionLockTarget) -> Option<LockParam> {
        match target {
            RegionLockTarget::Effect { slot, effect, param } => {
                let (slot, param) = (*slot as usize, *param as usize);
                if !self.slot_holds(track, slot, effect) {
                    return None;
                }
                let state = self.state.pattern.effect_chains.get(track)?.get(slot)?;
                let id = state.param_node_id(param)?;
                Some(LockParam { logical_id: id.logical_id, idx: id.node_param_idx as u64, base: state.defaults.get(param) })
            }
        }
    }

    /// What the region views depend on beyond track topology: the committed
    /// song revision (every arrangement install bumps it), the tempo (a
    /// region's span in source seconds), the decoded-source count, and the
    /// sample analysis cache generation (detected BPM / onset tables).
    pub fn audio_view_key(&self) -> (u64, u32, usize, u64) {
        (
            self.state.committed_song_revision(),
            self.bpm(),
            self.audio_tracks.pcm.len(),
            self.sample_analysis.cache().generation(),
        )
    }

    /// Every track's audio regions as the UI draws them, by track index.
    pub fn audio_region_views(&self) -> Vec<Vec<AudioRegionView>> {
        let project_bpm = self.bpm() as f64;
        let spb = self.seconds_per_beat();
        self.state.with_committed_arrangement(|arrangement| {
            let Some(arrangement) = arrangement else {
                return Vec::new();
            };
            arrangement
                .audio_lanes
                .iter()
                .map(|lane| {
                    // The crossfade each region makes with the one before.
                    let crossfades: Vec<Option<(f64, f64)>> = (0..lane.len())
                        .map(|index| {
                            let prev = lane.get(index.checked_sub(1)?)?;
                            let next = &lane[index];
                            crossfade_window(
                                prev,
                                arrangement.audio_source(prev.source)?,
                                next,
                                arrangement.audio_source(next.source)?,
                                spb,
                            )
                        })
                        .collect();
                    lane.iter()
                        .enumerate()
                        .filter_map(|(index, region)| {
                            let meta = arrangement.audio_source(region.source)?;
                            let rate = meta.sample_rate.max(1) as f64;
                            let beats = |seconds: f64| seconds / spb;
                            let crossfade = crossfades[index].map(|(pre, post)| (beats(pre), beats(post)));
                            let crossfade_next_pre =
                                crossfades.get(index + 1).copied().flatten().map(|(pre, _)| beats(pre));
                            let effective_sample_bpm = region
                                .warp
                                .sample_bpm
                                .filter(|bpm| bpm.is_finite() && *bpm > 0.0)
                                .or_else(|| {
                                    self.audio_source_analysis(&meta.file)
                                        .map(|res| res.bpm)
                                        .filter(|bpm| bpm.is_finite() && (20.0..=400.0).contains(bpm))
                                })
                                .unwrap_or(project_bpm as f32)
                                .clamp(20.0, 400.0);
                            let span_seconds = (region.source_frame_after(
                                region.source_offset as f64,
                                (region.end_beat - region.start_beat).max(0.0),
                                spb,
                                meta.sample_rate,
                            ) - region.source_offset as f64)
                                / rate;
                            Some(AudioRegionView {
                                id: region.id.0,
                                start_beat: region.start_beat,
                                end_beat: region.end_beat,
                                name: region.name.clone().unwrap_or_else(|| meta.name.clone()),
                                waveform_key: self.audio_tracks.waveform_key(meta),
                                offset_seconds: region.source_offset as f64 / rate,
                                span_seconds,
                                source_seconds: meta.duration_seconds(),
                                sample_rate: meta.sample_rate.max(1),
                                gain_db: region.gain_db,
                                fade_in_seconds: region.fade_in_seconds,
                                fade_out_seconds: region.fade_out_seconds,
                                fade_in_beats: beats(region.fade_in_seconds as f64),
                                fade_out_beats: beats(region.fade_out_seconds as f64),
                                fade_in_curve: region.fade_in_curve,
                                fade_out_curve: region.fade_out_curve,
                                crossfade,
                                crossfade_next_pre,
                                muted: region.muted,
                                loaded: self.audio_tracks.pcm.contains_key(&meta.file),
                                transpose: region.transpose,
                                loop_seconds: region
                                    .loop_window()
                                    .map(|(start, end)| (start / rate, end / rate)),
                                reversed: region.reversed,
                                polarity_invert: region.polarity_invert,
                                channel_mode: region.channel_mode,
                                warp_enabled: region.warp.enabled,
                                warp_mode: region.warp.mode,
                                sample_bpm: effective_sample_bpm,
                                warp_anchor_seconds: region.warp.anchor_frame as f64 / rate,
                                warp_markers_seconds: region
                                    .warp
                                    .markers
                                    .iter()
                                    .map(|marker| (marker.frame / rate, marker.beat))
                                    .collect(),
                                warp_preserve: region.warp.preserve,
                                warp_fill: region.warp.fill,
                                warp_decay: region.warp.decay,
                            })
                        })
                        .collect()
                })
                .collect()
        })
    }

    /// Current audio store directory (override, `ESEQ_AUDIO_STORE_DIR`, or user data dir).
    pub fn audio_store_dir(&self) -> PathBuf {
        self.audio_tracks.store_dir()
    }

    /// Keep audio sources in `dir` instead of the user-data audio store
    /// (tests and tools that must not write into the user's data).
    pub fn set_audio_store_dir(&mut self, dir: PathBuf) {
        self.audio_tracks.set_store_dir(dir);
    }

    /// Resolve a non-empty list of region ids on one audio track into their
    /// bounding `(track, start_beat, end_beat)` span for consolidation.
    pub fn resolve_consolidate_regions(&self, ids: &[ClipId]) -> Result<(usize, f64, f64), String> {
        if ids.is_empty() {
            return Err("Select at least one audio region to consolidate".to_string());
        }
        let arrangement = self.require_arrangement()?;
        let mut target_track: Option<usize> = None;
        let mut min_start = f64::INFINITY;
        let mut max_end = f64::NEG_INFINITY;
        for &id in ids {
            let (track, region) = Self::locate_audio_region(&arrangement, id)?;
            self.require_audio_track(track)?;
            if let Some(prev) = target_track {
                if prev != track {
                    return Err("Consolidate requires selected regions to be on the same audio track".to_string());
                }
            } else {
                target_track = Some(track);
            }
            min_start = min_start.min(region.start_beat);
            max_end = max_end.max(region.end_beat);
        }
        let track = target_track.ok_or_else(|| "Select at least one audio region to consolidate".to_string())?;
        if !(max_end > min_start) {
            return Err("Selected audio regions have no duration".to_string());
        }
        Ok((track, min_start, max_end))
    }

    /// Snapshot everything needed to consolidate `[start_beat, end_beat)` on
    /// `track` offline (docs/audio-tracks-daw-parity-spec.md §4). Refuses if
    /// any non-muted source inside the span is offline.
    pub fn prepare_audio_consolidate(
        &mut self,
        track: usize,
        start_beat: f64,
        end_beat: f64,
    ) -> Result<ConsolidateSpec, String> {
        self.require_audio_track(track)?;
        if !start_beat.is_finite() || !end_beat.is_finite() || !(end_beat > start_beat) {
            return Err(format!(
                "Consolidate needs a positive beat span (got [{start_beat}, {end_beat}))"
            ));
        }
        let bpm = self.bpm() as f64;
        let spb = 60.0 / bpm.max(1.0);
        let host_rate = self.graph.sample_rate.max(1);
        // Ensure onset caches are warmed for any completed analyses before snapshotting.
        let files_to_cache: Vec<String> = self
            .audio_tracks
            .analysis_ids
            .keys()
            .filter(|file| !self.audio_tracks.onsets.contains_key(*file))
            .cloned()
            .collect();
        for file in files_to_cache {
            let _ = self.audio_source_onsets(&file);
        }
        let arrangement = self.require_arrangement()?;
        let lane = arrangement.audio_lane(track);
        let overlapping: Vec<&AudioRegion> = lane
            .iter()
            .filter(|region| region.end_beat > start_beat + 1e-9 && region.start_beat < end_beat - 1e-9)
            .collect();
        if overlapping.is_empty() {
            return Err("No audio regions in the selected range to consolidate".to_string());
        }
        let mut had_locks = false;
        for region in &overlapping {
            if !region.locks.is_empty() {
                had_locks = true;
            }
            if region.muted {
                continue;
            }
            let meta = arrangement.region_source(region)?;
            if !self.audio_tracks.pcm.contains_key(&meta.file) {
                return Err(format!("Audio '{}' is offline; cannot consolidate", meta.name));
            }
        }
        // Build the track's full AudioTrackPlayback snapshot (including abutting
        // crossfade neighbors) so crossfades at the selection edges render identically.
        let audible: Vec<(&AudioRegion, &AudioSourceMeta, &Arc<SourcePcm>)> = lane
            .iter()
            .filter(|region| !region.muted)
            .filter_map(|region| {
                let meta = arrangement.audio_source(region.source)?;
                Some((region, meta, self.audio_tracks.pcm.get(&meta.file)?))
            })
            .collect();
        let regions = audible
            .iter()
            .enumerate()
            .map(|(index, &(region, meta, pcm))| {
                let onsets = self
                    .audio_tracks
                    .onsets
                    .get(&meta.file)
                    .cloned()
                    .unwrap_or_else(|| Arc::from([]));
                let mut playing = playback_region(region, pcm, onsets, spb, host_rate as f32);
                if let Some((pre, post)) = index
                    .checked_sub(1)
                    .and_then(|i| crossfade_window(audible[i].0, audible[i].1, region, meta, spb))
                {
                    playing.xfade_pre = pre * host_rate as f64;
                    playing.xfade_post = post * host_rate as f64;
                }
                playing
            })
            .collect();
        let track_name = self
            .tracks
            .get(track)
            .cloned()
            .unwrap_or_else(|| format!("Track {}", track + 1));
        let name = if overlapping.len() == 1 {
            let r = overlapping[0];
            let base = r
                .name
                .clone()
                .or_else(|| arrangement.audio_source(r.source).map(|m| m.name.clone()))
                .unwrap_or(track_name);
            format!("{base} [consolidated]")
        } else {
            format!("{track_name} [consolidated]")
        };
        Ok(ConsolidateSpec {
            track,
            start_beat,
            end_beat,
            bpm,
            host_rate,
            store_dir: self.audio_tracks.store_dir(),
            name,
            had_locks,
            playback: AudioTrackPlayback {
                regions,
                lock_params: Vec::new(),
                generation: 0,
            },
        })
    }

    /// Commit a finished [`ConsolidatedAudio`] onto the arrangement as one
    /// undoable step replacing `[start_beat, end_beat)` on `track`.
    pub fn commit_consolidated_audio(&mut self, result: ConsolidatedAudio) -> Result<(ClipId, bool), String> {
        self.require_audio_track(result.track)?;
        let spb = self.seconds_per_beat();
        let meta = result.meta;
        if !self.audio_tracks.pcm.contains_key(&meta.file) {
            self.submit_audio_source_analysis(&meta.file, &result.stereo, meta.sample_rate);
            self.audio_tracks.insert_pcm(&meta, result.stereo, meta.sample_rate);
        }
        let mut new_id = None;
        let track = result.track;
        let start_beat = result.start_beat;
        let end_beat = result.end_beat;
        self.edit_arrangement("Consolidate audio", |arrangement, _scenes| {
            let source = arrangement.add_audio_source(meta)?;
            let id = arrangement.allocate_clip_id()?;
            arrangement.occlude_audio_span(track, start_beat, end_beat, spb)?;
            arrangement.insert_audio_region_sorted(track, AudioRegion::new(id, source, start_beat, end_beat));
            arrangement.end_beat = arrangement.end_beat.max(end_beat);
            new_id = Some(id);
            Ok(())
        })?;
        self.sync_audio_track_playback();
        let id = new_id.ok_or_else(|| "Consolidate produced no region".to_string())?;
        Ok((id, result.had_locks))
    }

    /// Synchronously consolidate `[start_beat, end_beat)` on `track`.
    pub fn consolidate_audio_span(
        &mut self,
        track: usize,
        start_beat: f64,
        end_beat: f64,
    ) -> Result<(ClipId, bool), String> {
        let spec = self.prepare_audio_consolidate(track, start_beat, end_beat)?;
        let rendered = render_and_store_consolidate(spec)?;
        self.commit_consolidated_audio(rendered)
    }

    /// Synchronously consolidate the bounding span of `ids` on one audio track.
    pub fn consolidate_audio_regions(&mut self, ids: &[ClipId]) -> Result<(ClipId, bool), String> {
        let (track, start_beat, end_beat) = self.resolve_consolidate_regions(ids)?;
        self.consolidate_audio_span(track, start_beat, end_beat)
    }

    /// Dry-resample a single arrangement [`AudioRegion`] (baking warp/warp
    /// markers, reverse, transpose, fades, channel mode, polarity, loop, and
    /// gain) into a stored WAV file and return its resolved filesystem path
    /// and display title.
    pub fn audio_region_dry_resample_to_path(
        &mut self,
        region_id: ClipId,
    ) -> Result<(PathBuf, String), String> {
        let bpm = self.bpm() as f64;
        let spb = 60.0 / bpm.max(1.0);
        let host_rate = self.graph.sample_rate.max(1);
        let (region, meta) = {
            let arrangement = self.require_arrangement()?;
            let (_track, region) = arrangement
                .find_audio_region(region_id)
                .ok_or_else(|| format!("Audio region {} not found", region_id.0))?;
            let meta = arrangement.region_source(region)?.clone();
            (region.clone(), meta)
        };
        let onsets = self.audio_source_onsets(&meta.file);
        let pcm = self
            .audio_tracks
            .pcm
            .get(&meta.file)
            .cloned()
            .ok_or_else(|| format!("Audio '{}' is offline; cannot resample", meta.name))?;
        let playing = playback_region(&region, &pcm, onsets, spb, host_rate as f32);
        let playback = AudioTrackPlayback {
            regions: vec![playing],
            lock_params: Vec::new(),
            generation: 0,
        };
        let stereo = playback.render_offline(region.start_beat, region.end_beat, bpm, host_rate);
        if stereo.len() < 2 {
            return Err("Audio region rendered empty audio".to_string());
        }
        let base_label = region
            .name
            .clone()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| meta.name.clone());
        let new_name = if base_label.ends_with(" [dry]") {
            base_label
        } else {
            format!("{base_label} [dry]")
        };
        let parent_path = self.audio_tracks.store_dir().join(&meta.file);
        let parent_str = parent_path.display().to_string();
        let source_ref = self.store_clip_pcm(
            stereo,
            host_rate,
            &new_name,
            &[],
            Some(crate::sample_db::RESAMPLE_METHOD),
            Some(&parent_str),
        )?;
        Ok((crate::app::audio_clips::clip_source_path(&source_ref), new_name))
    }

    /// Start an asynchronous background consolidation of `[start_beat, end_beat)`
    /// on `track`. Poll [`App::poll_audio_consolidates`] on the UI tick to commit.
    pub fn start_audio_consolidate_span(
        &mut self,
        track: usize,
        start_beat: f64,
        end_beat: f64,
    ) -> Result<(), String> {
        let spec = self.prepare_audio_consolidate(track, start_beat, end_beat)?;
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("audio-consolidate".to_string())
            .spawn(move || {
                let _ = tx.send(render_and_store_consolidate(spec));
            })
            .map_err(|error| format!("Failed to start audio consolidate worker: {error}"))?;
        self.audio_tracks.pending_consolidates.push(rx);
        Ok(())
    }

    /// Start an asynchronous background consolidation of `ids`.
    pub fn start_audio_consolidate_regions(&mut self, ids: &[ClipId]) -> Result<(), String> {
        let (track, start_beat, end_beat) = self.resolve_consolidate_regions(ids)?;
        self.start_audio_consolidate_span(track, start_beat, end_beat)
    }

    /// True while any background consolidation job is still running.
    pub fn has_pending_audio_consolidates(&self) -> bool {
        !self.audio_tracks.pending_consolidates.is_empty()
    }

    /// Drain any finished background consolidation jobs and commit them onto
    /// the arrangement. Returns one status message (or error) per finished job.
    pub fn poll_audio_consolidates(&mut self) -> Vec<Result<String, String>> {
        let mut ready = Vec::new();
        let mut remaining = Vec::new();
        for rx in std::mem::take(&mut self.audio_tracks.pending_consolidates) {
            match rx.try_recv() {
                Ok(result) => ready.push(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => remaining.push(rx),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    ready.push(Err("Audio consolidate worker exited unexpectedly".to_string()));
                }
            }
        }
        self.audio_tracks.pending_consolidates = remaining;
        ready
            .into_iter()
            .map(|result| {
                let rendered = result?;
                let (_, had_locks) = self.commit_consolidated_audio(rendered)?;
                if had_locks {
                    Ok("Consolidated audio (region FX p-locks cleared)".to_string())
                } else {
                    Ok("Consolidated audio".to_string())
                }
            })
            .collect()
    }

    /// Build a [`BounceToAudioSpec`] for bouncing track `track` to a new audio
    /// track. If `track` lives inside a group, the new audio track is placed
    /// inside that same group (since tapping `track_node_ids[track].pdc_id`
    /// captures only the track's own FX, never the group's).
    pub fn resolve_bounce_to_audio_track(
        &self,
        track: usize,
        pre_fx: bool,
        start_beat: f64,
        mute_source: bool,
    ) -> Result<BounceToAudioSpec, String> {
        let track_name = self
            .tracks
            .get(track)
            .cloned()
            .ok_or_else(|| format!("Track {} does not exist", track + 1))?;
        let parent_group_id = self
            .groups
            .iter()
            .find(|group| group.members.contains(&track))
            .map(|group| group.id);
        Ok(BounceToAudioSpec {
            target: crate::bounce::BounceTarget::Track { index: track, pre_fx },
            name: format!("{track_name} [audio]"),
            start_beat: start_beat.max(0.0),
            parent_group_id,
            mute_source,
        })
    }

    /// Build a [`BounceToAudioSpec`] for bouncing group `group_id` (baking its
    /// insert FX chain) to a new audio track created OUTSIDE that group.
    pub fn resolve_bounce_to_audio_group(
        &self,
        group_id: u64,
        start_beat: f64,
        mute_source: bool,
    ) -> Result<BounceToAudioSpec, String> {
        let group = self
            .groups
            .iter()
            .find(|group| group.id == group_id)
            .ok_or_else(|| format!("Group {group_id} does not exist"))?;
        let parent_group_id = self
            .rack_parent_group(group_id)
            .and_then(|idx| self.groups.get(idx))
            .map(|parent| parent.id);
        Ok(BounceToAudioSpec {
            target: crate::bounce::BounceTarget::Group { bus_id: group.bus_id },
            name: format!("{} [audio]", group.name),
            start_beat: start_beat.max(0.0),
            parent_group_id,
            mute_source,
        })
    }

    /// Commit a rendered bounce WAV onto a new audio track according to `spec`:
    /// imports the WAV into the content-addressed store, creates and names the
    /// audio track, preserves group membership rules (inside parent group for a
    /// member track; outside for a bounced group), places the clip at
    /// `spec.start_beat`, and optionally mutes the source.
    pub fn commit_bounced_audio_track(
        &mut self,
        wav_path: &Path,
        spec: &BounceToAudioSpec,
    ) -> Result<(usize, ClipId), String> {
        let mut meta = self.import_audio_file(wav_path)?;
        meta.name = spec.name.clone();
        let new_track = self.add_audio_track()?;
        let _ = self.apply_recorded_track_name(new_track, &spec.name);
        if let Some(gid) = spec.parent_group_id {
            if let Some(group_idx) = self.groups.iter().position(|group| group.id == gid) {
                self.move_track_to_group_recorded(new_track, group_idx)?;
            }
        }
        let bpm = self.bpm() as f64;
        let spb = self.seconds_per_beat();
        let length = audio_frames_to_beats(meta.frames, meta.sample_rate, bpm).max(1.0 / 64.0);
        let start = spec.start_beat.max(0.0);
        let mut region_id = None;
        self.edit_arrangement("Bounce to audio", |arrangement, _scenes| {
            let source = arrangement.add_audio_source(meta)?;
            let id = arrangement.allocate_clip_id()?;
            let end = start + length;
            arrangement.occlude_audio_span(new_track, start, end, spb)?;
            arrangement.insert_audio_region_sorted(new_track, AudioRegion::new(id, source, start, end));
            arrangement.end_beat = arrangement.end_beat.max(end);
            region_id = Some(id);
            Ok(())
        })?;
        if spec.mute_source {
            match spec.target {
                crate::bounce::BounceTarget::Track { index, .. } => {
                    if let Some(params) = self.state.pattern.track_params.get(index) {
                        if !params.mute.load(std::sync::atomic::Ordering::Relaxed) {
                            let _ = crate::app::edit::try_apply_command(
                                self,
                                crate::app::AppCommand::ToggleTrackMute { track: index },
                            );
                        }
                    }
                }
                crate::bounce::BounceTarget::Group { bus_id } => {
                    if let Some(bus_idx) = self.buses.iter().position(|bus| bus.id.0 == bus_id) {
                        if !self.buses[bus_idx].mute {
                            let _ = crate::app::edit::try_apply_command(
                                self,
                                crate::app::AppCommand::ToggleBusMute {
                                    bus: crate::sequencer::BusId(bus_id),
                                },
                            );
                        }
                    }
                }
                crate::bounce::BounceTarget::Master => {}
            }
        }
        self.sync_audio_track_playback();
        let id = region_id.ok_or_else(|| "Bounce produced no audio region".to_string())?;
        Ok((new_track, id))
    }
}

/// Track `track`'s audio regions clipped to `[start_beat, end_beat)`, in
/// absolute beats. A region the window cuts into keeps playing the same
/// audio: its source offset advances to the cut. Region ids are kept (the
/// caller assigns fresh ones when it stores copies).
pub(super) fn audio_regions_in(
    arrangement: &ProjectArrangement,
    track: usize,
    start_beat: f64,
    end_beat: f64,
    seconds_per_beat: f64,
) -> Vec<AudioRegion> {
    arrangement
        .audio_lane(track)
        .iter()
        .filter_map(|region| {
            let start = region.start_beat.max(start_beat);
            let end = region.end_beat.min(end_beat);
            if end - start <= 1e-9 {
                return None;
            }
            let rate = arrangement.audio_source(region.source)?.sample_rate;
            let mut slice = region.tail_at(start, seconds_per_beat, rate);
            slice.end_beat = end;
            Some(slice)
        })
        .collect()
}

/// Slide `track`'s audio regions at or after `insert_beat` right by
/// `len_beats`, splitting one that straddles it so the moving part keeps
/// playing the audio it played there.
pub(super) fn ripple_audio_lane_right(
    arrangement: &mut ProjectArrangement,
    track: usize,
    insert_beat: f64,
    len_beats: f64,
    seconds_per_beat: f64,
) -> Result<(), String> {
    let straddling = arrangement
        .audio_lane(track)
        .iter()
        .find(|region| region.start_beat < insert_beat && region.end_beat > insert_beat)
        .cloned();
    if let Some(region) = straddling {
        let rate = arrangement.region_source(&region)?.sample_rate;
        let mut tail = region.tail_at(insert_beat, seconds_per_beat, rate);
        tail.id = arrangement.allocate_clip_id()?;
        let lane = arrangement.audio_lane_mut(track);
        if let Some(head) = lane.iter_mut().find(|candidate| candidate.id == region.id) {
            head.end_beat = insert_beat;
        }
        arrangement.insert_audio_region_sorted(track, tail);
    }
    if let Some(lane) = arrangement.audio_lanes.get_mut(track) {
        for region in lane.iter_mut().filter(|region| region.start_beat >= insert_beat) {
            region.start_beat += len_beats;
            region.end_beat += len_beats;
        }
    }
    Ok(())
}

/// [`crossfade_room`] of two regions in `arrangement`, as timeline seconds.
fn room(
    arrangement: &ProjectArrangement,
    prev: &AudioRegion,
    next: &AudioRegion,
    seconds_per_beat: f64,
) -> Result<(f32, f32), String> {
    let (pre, post) = crossfade_room(
        prev,
        arrangement.region_source(prev)?,
        next,
        arrangement.region_source(next)?,
        seconds_per_beat,
    );
    Ok((pre as f32, post as f32))
}

/// Make `[edge - pre, edge + post]` the crossfade between `prev` and `next`;
/// it replaces their plain fades at that edge.
fn set_crossfade(
    arrangement: &mut ProjectArrangement,
    prev: ClipId,
    next: ClipId,
    pre: f32,
    post: f32,
) -> Result<(), String> {
    region_mut(arrangement, prev)?.fade_out_seconds = 0.0;
    let after = region_mut(arrangement, next)?;
    after.fade_in_seconds = 0.0;
    after.crossfade_pre_seconds = pre.max(0.0);
    after.crossfade_post_seconds = post.max(0.0);
    Ok(())
}

/// A region `id`, mutably, or an error naming it.
fn region_mut(arrangement: &mut ProjectArrangement, id: ClipId) -> Result<&mut AudioRegion, String> {
    arrangement
        .find_audio_region_mut(id)
        .map(|(_, region)| region)
        .ok_or_else(|| format!("Audio region {} does not exist", id.0))
}

/// Move or copy region `id` to `start_beat` on `to_track` (else its own
/// track). Returns the placed region's id.
fn place_region_in(
    arrangement: &mut ProjectArrangement,
    id: ClipId,
    start_beat: f64,
    to_track: Option<usize>,
    seconds_per_beat: f64,
    mode: Place,
) -> Result<ClipId, String> {
    let copy = mode == Place::Copy;
    if !start_beat.is_finite() || start_beat < 0.0 {
        return Err(format!("Region start must be finite and non-negative (got {start_beat})"));
    }
    let (from_track, region) = App::locate_audio_region(arrangement, id)?;
    let track = to_track.unwrap_or(from_track);
    if !copy && track == from_track && region.start_beat == start_beat {
        return Ok(id);
    }
    let mut placed = region.clone();
    placed.start_beat = start_beat;
    placed.end_beat = start_beat + (region.end_beat - region.start_beat);
    if copy {
        placed.id = arrangement.allocate_clip_id()?;
    } else {
        arrangement.take_audio_region(id);
    }
    arrangement.occlude_audio_span(track, placed.start_beat, placed.end_beat, seconds_per_beat)?;
    let placed_id = placed.id;
    arrangement.end_beat = arrangement.end_beat.max(placed.end_beat);
    arrangement.insert_audio_region_sorted(track, placed);
    // Automation names a device of its own track: it stays behind when the
    // region changes tracks.
    if track == from_track {
        let span = (region.start_beat, region.end_beat);
        arrangement.carry_track_automation(track, span, start_beat, copy)?;
    }
    Ok(placed_id)
}

/// Active `[start_frame, end_frame)` slice of `pcm` played by `region`.
fn active_source_frame_range(region: &AudioRegion, pcm: &SourcePcm, spb: f64) -> (usize, usize) {
    let total = pcm.frames();
    if let Some((loop_start, loop_end)) = region.loop_window() {
        let a = (loop_start.max(0.0) as usize).min(total);
        let b = (loop_end.max(0.0) as usize).min(total);
        return (a, b);
    }
    let start = (region.source_offset as usize).min(total);
    let span = region
        .source_frame_delta((region.end_beat - region.start_beat).max(0.0), spb, pcm.sample_rate)
        .round()
        .max(0.0) as usize;
    let end = start.saturating_add(span).min(total);
    (start, end)
}

/// Encode interleaved float32 samples as canonical WAV bytes for the audio store.
fn encode_float_wav_bytes(sample_rate: u32, channels: u16, samples: &[f32]) -> Result<Vec<u8>, String> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    let spec = hound::WavSpec {
        channels,
        sample_rate: sample_rate.max(1),
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::new(&mut cursor, spec)
        .map_err(|error| format!("Failed to initialize WAV encoder: {error}"))?;
    for &sample in samples {
        writer
            .write_sample(sample)
            .map_err(|error| format!("Failed to write WAV sample: {error}"))?;
    }
    writer
        .finalize()
        .map_err(|error| format!("Failed to finalize WAV buffer: {error}"))?;
    Ok(cursor.into_inner())
}

fn beats_config_tag(
    source_offset: u64,
    reversed: bool,
    loop_window: Option<(f64, f64)>,
    total_frames: usize,
) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mix = |h: &mut u64, value: u64| {
        *h ^= value;
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(&mut hash, source_offset);
    mix(&mut hash, reversed as u64);
    mix(&mut hash, total_frames as u64);
    if let Some((a, b)) = loop_window {
        mix(&mut hash, a.to_bits());
        mix(&mut hash, b.to_bits());
    }
    hash
}

fn playback_region(
    region: &AudioRegion,
    pcm: &Arc<SourcePcm>,
    onsets: Arc<[u32]>,
    spb: f64,
    host_rate: f32,
) -> PlaybackRegion {
    let fade = |seconds: f32| seconds.max(0.0) as f64 * host_rate as f64;
    let loop_window = region.loop_window();
    let reverse_anchor = if let Some((loop_start, loop_end)) = loop_window {
        let len = (loop_end - loop_start).max(1.0);
        let into = (region.source_offset as f64 - loop_start).rem_euclid(len);
        (loop_end - 1.0 - into).max(loop_start)
    } else {
        let span = region.source_frame_delta(
            (region.end_beat - region.start_beat).max(0.0),
            spb,
            pcm.sample_rate,
        );
        let window_end = (region.source_offset as f64 + span).min(pcm.frames() as f64);
        (window_end - 1.0).max(0.0)
    };
    let project_bpm = 60.0 / spb.max(1e-6);
    let repitch_frames_per_beat = (region.warp.enabled && region.warp.mode == WarpMode::Repitch)
        .then(|| region.source_frames_per_beat(spb, pcm.sample_rate));
    let beats_warp = (region.warp.enabled && region.warp.mode == WarpMode::Beats).then(|| {
        let sample_bpm = region.warp.effective_sample_bpm(project_bpm);
        let bounds = loop_window.unwrap_or((0.0, pcm.frames() as f64));
        let (b_start, b_end) = bounds;
        let mirror_sum = b_start + b_end - 1.0;
        let start_pos = if region.reversed {
            mirror_sum - reverse_anchor
        } else {
            region.source_offset as f64
        };
        // One marker moves the grid's line through it (spec §3).
        let line_anchor = region.warp.map(project_bpm, pcm.sample_rate.max(1) as f64).line().map_or(0.0, |(anchor, _)| anchor);
        let anchor_frame = if region.reversed {
            mirror_sum - line_anchor
        } else {
            line_anchor
        };
        let voice_step = (sample_core::playback_ratio(pcm.sample_rate, host_rate) * region.speed()) as f32;
        let virtual_onsets = if region.reversed
            && !onsets.is_empty()
            && region.warp.preserve == warp_grid::PRESERVE_TRANSIENTS
        {
            let min_f = b_start.max(0.0).ceil() as u32;
            let max_f = (b_end.max(0.0) as u32).saturating_sub(1);
            let sum_u = mirror_sum.round().max(0.0) as u32;
            let mut mirrored: Vec<u32> = onsets
                .iter()
                .copied()
                .filter(|&f| f >= min_f && f <= max_f)
                .map(|f| sum_u.saturating_sub(f))
                .collect();
            mirrored.reverse();
            Arc::from(mirrored.into_boxed_slice())
        } else {
            onsets
        };
        BeatsWarpConfig {
            sample_bpm,
            anchor_frame,
            preserve: region.warp.preserve,
            fill: region.warp.fill,
            decay: region.warp.decay,
            voice_step,
            start_pos,
            bounds,
            mirror_sum,
            onsets: virtual_onsets,
            config_tag: beats_config_tag(region.source_offset, region.reversed, loop_window, pcm.frames())
                ^ markers_key(&region.warp.markers),
        }
    });
    let complex_warp = (region.warp.enabled
        && matches!(region.warp.mode, WarpMode::Complex | WarpMode::ComplexPro))
    .then(|| {
        let sample_bpm = region.warp.effective_sample_bpm(project_bpm);
        let bounds = loop_window.unwrap_or((0.0, pcm.frames() as f64));
        let (b_start, b_end) = bounds;
        let mirror_sum = b_start + b_end - 1.0;
        let start_pos = if region.reversed {
            mirror_sum - reverse_anchor
        } else {
            region.source_offset as f64
        };
        let line_anchor = region.warp.map(project_bpm, pcm.sample_rate.max(1) as f64).line().map_or(0.0, |(anchor, _)| anchor);
        ComplexWarpConfig {
            sample_bpm,
            pitch_ratio: region.speed() as f32,
            start_pos,
            bounds,
            mirror_sum,
            config_tag: beats_config_tag(region.source_offset, region.reversed, loop_window, pcm.frames())
                ^ markers_key(&region.warp.markers),
            anchor_frame: if region.reversed { mirror_sum - line_anchor } else { line_anchor },
            preserve: region.warp.preserve,
            fill: region.warp.fill,
            decay: region.warp.decay,
            voice_step: (sample_core::playback_ratio(pcm.sample_rate, host_rate) * region.speed()) as f32,
            formant_preserve: region.warp.mode == WarpMode::ComplexPro,
        }
    });
    let warp_map = region.marker_map(spb, pcm.sample_rate).map(|map| RegionWarpMap {
        markers: Arc::from(region.warp.markers.as_slice()),
        source_rate: pcm.sample_rate.max(1) as f64,
        sample_bpm: region.warp.effective_sample_bpm(project_bpm),
        rate: region.map_beats_per_beat(),
        start_beat: map.beat_at(region.source_offset as f64),
        loop_beats: loop_window.map(|(start, end)| (map.beat_at(start), map.beat_at(end))),
    });
    PlaybackRegion {
        id: region.id.0,
        start_beat: region.start_beat,
        end_beat: region.end_beat,
        source_offset: region.source_offset as f64,
        step: sample_core::playback_ratio(pcm.sample_rate, host_rate) * region.speed(),
        repitch_frames_per_beat,
        beats_warp,
        complex_warp,
        warp_map,
        loop_window,
        reversed: region.reversed,
        reverse_anchor,
        polarity_invert: region.polarity_invert,
        channel_mode: region.channel_mode,
        gain: 10f32.powf(region.gain_db / 20.0),
        fade_in: fade(region.fade_in_seconds),
        fade_out: fade(region.fade_out_seconds),
        fade_in_power: fade_curve_power(region.fade_in_curve),
        fade_out_power: fade_curve_power(region.fade_out_curve),
        xfade_pre: 0.0,
        xfade_post: 0.0,
        pcm: Arc::clone(pcm),
        locks: Vec::new(),
    }
}

#[cfg(test)]
mod tests;

/// Audio sources' analysis ids count down from here.
const AUDIO_SOURCE_ANALYSIS_ID_BASE: i32 = -1_000_000;

/// Interleaved stereo averaged to mono, for onset/tempo analysis.
pub(crate) fn stereo_to_mono(stereo: &[f32]) -> Vec<f32> {
    stereo.chunks_exact(2).map(|frame| 0.5 * (frame[0] + frame[1])).collect()
}
