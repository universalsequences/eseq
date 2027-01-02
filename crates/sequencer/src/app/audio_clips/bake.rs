//! Generational resampling for session audio clips
//! (`docs/audio-clip-sculpting-spec.md` §7):
//! - **Bake Clip → Next Slot:** dry (instant, in-process pure PCM) or
//!   post-Track-FX (isolated `metal_seq clip-bake-worker` subprocess with
//!   1-loop preroll so reverb and delay tails wrap seamlessly across the loop
//!   boundary).
//! - **Resample Group → Target Clip Slot:** isolated subprocess render of a
//!   track group's backing bus for `cycles` passes of the longest active loop
//!   among its unmuted members, landing in the chosen audio track slot while
//!   leaving source tracks untouched.
//!
//! IMPORTANT: Offline renders that construct a [`engine::HeadlessEngine`] MUST
//! ALWAYS run in a dedicated subprocess (`clip-bake-worker`) — never in a
//! thread of the interactive app — because the C `audiograph` engine and its
//! worker pool are process-global (`crates/sequencer/src/bounce/worker.rs`).

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::analysis::AnalysisService;
use crate::audio::{engine, offline::OfflineAudioSession};
use crate::audio_track::SourcePcm;
use crate::bounce::tap::{add_audio_capture_tap, AudioCaptureBuffer};
use crate::instruments::warp_map::WarpMap;
use crate::project::ProjectFile;
use crate::sequencer::{AudioClip, AudioClipId, BusId, TrackId};

use super::super::App;
use super::edits::{is_identity_warp, render_warp_offline_with_transpose};
use super::{gain_from_db, ClipLaunchOptions};

static BAKES_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

pub fn bakes_in_flight() -> bool {
    BAKES_IN_FLIGHT.load(Ordering::Relaxed) > 0
}

/// Pending target slot rendering indicator (`(track_index, slot_row)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingBakeSlot {
    pub track: usize,
    pub slot: Option<usize>,
    pub label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) enum OfflineTapTarget {
    TrackPostFx(usize),
    GroupBus(u64),
}

/// Parameters serialized to `spec.json` for `metal_seq clip-bake-worker`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct ClipBakeWorkerSpec {
    pub(crate) tap: OfflineTapTarget,
    /// Audio clips to launch at beat 0 in the isolated worker engine.
    pub(crate) launches: Vec<(usize, u64)>,
    /// Optional track index to unmute (single-clip bake ignores live mute).
    pub(crate) unmute_track: Option<usize>,
    /// Optional group bus id to unmute.
    pub(crate) unmute_bus: Option<u64>,
    pub(crate) sample_rate: u32,
    pub(crate) bpm: u32,
    pub(crate) cycle_beats: f64,
    pub(crate) cycles: usize,
    pub(crate) preroll: bool,
    pub(crate) store_dir_override: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum ClipBakeWorkerStatus {
    Completed { sample_rate: u32, frames: usize },
    Failed { message: String },
}

fn write_status_atomic(path: &Path, status: &ClipBakeWorkerStatus) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(tmp.as_file_mut(), status)?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn write_stereo_f32_wav_atomic(path: &Path, samples: &[f32], sample_rate: u32) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = tempfile::NamedTempFile::new_in(parent)?;
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: sample_rate.max(1),
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    {
        let mut writer = hound::WavWriter::new(io::BufWriter::new(tmp.as_file()), spec)
            .map_err(|e| io::Error::other(format!("wav header: {e}")))?;
        for &s in samples {
            let clamped = if s.is_finite() { s } else { 0.0 };
            writer
                .write_sample(clamped)
                .map_err(|e| io::Error::other(format!("wav write: {e}")))?;
        }
        writer
            .finalize()
            .map_err(|e| io::Error::other(format!("wav finalize: {e}")))?;
    }
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

fn read_stereo_f32_wav(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let mut reader = hound::WavReader::open(path).map_err(|e| format!("open rendered wav: {e}"))?;
    let spec = reader.spec();
    if spec.channels != 2 || spec.sample_format != hound::SampleFormat::Float {
        return Err(format!("unexpected rendered wav format: {spec:?}"));
    }
    let samples: Vec<f32> = reader
        .samples::<f32>()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("read rendered wav: {e}"))?;
    Ok((samples, spec.sample_rate.max(1)))
}

struct ActiveBakeProcess {
    job_id: u64,
    child: Child,
    directory: tempfile::TempDir,
    out_path: PathBuf,
    status_path: PathBuf,
    log_path: PathBuf,
    target_track: TrackId,
    target_slot: Option<usize>,
    replace_existing: bool,
    select_on_land: bool,
    looping: bool,
    bpm: u32,
    name: String,
}

pub(crate) struct BakeRuntime {
    pub(crate) next_job_id: u64,
    pub(crate) pending: Vec<(u64, PendingBakeSlot)>,
    pub(crate) notices: Vec<String>,
    active: Vec<ActiveBakeProcess>,
}

impl Default for BakeRuntime {
    fn default() -> Self {
        Self {
            next_job_id: 1,
            pending: Vec::new(),
            notices: Vec::new(),
            active: Vec::new(),
        }
    }
}

impl Drop for BakeRuntime {
    fn drop(&mut self) {
        let running = std::mem::take(&mut self.active);
        if running.is_empty() {
            return;
        }
        BAKES_IN_FLIGHT.fetch_sub(running.len().min(BAKES_IN_FLIGHT.load(Ordering::Relaxed)), Ordering::Relaxed);
        std::thread::spawn(move || {
            for mut job in running {
                let _ = job.child.wait();
                drop(job.directory);
            }
        });
    }
}

struct WorkerEngine(engine::HeadlessEngine);
impl Drop for WorkerEngine {
    fn drop(&mut self) {
        unsafe { self.0.destroy() };
    }
}

/// Pure offline render using a freshly created isolated [`HeadlessEngine`].
///
/// MUST ONLY be called in a dedicated worker process (or in a test after any
/// prior `HeadlessEngine` has been dropped), never concurrently with a live
/// engine in the same process.
pub(crate) fn run_offline_bake_isolated(
    mut project: ProjectFile,
    spec: &ClipBakeWorkerSpec,
) -> Result<(Vec<f32>, u32), String> {
    // Clear solo flags so only the tapped track/group's own mute state governs.
    for bus in &mut project.buses {
        bus.solo = false;
        if spec.unmute_bus == Some(bus.id) {
            bus.mute = false;
        }
    }
    for pattern in &mut project.patterns {
        for (idx, params) in pattern.track_params.iter_mut().enumerate() {
            params.solo = false;
            if spec.unmute_track == Some(idx) {
                params.mute = false;
            }
        }
    }

    // Declare `capture_tap` BEFORE `owner` (`WorkerEngine`) and drop `app`
    // BEFORE `owner`, so the graph nodes' raw pointer to `capture_tap` stays
    // valid until after `WorkerEngine::drop` destroys the live graph!
    let mut capture_tap = AudioCaptureBuffer::new(engine::ENGINE_BLOCK_FRAMES);
    let owner = WorkerEngine(
        engine::init_headless_engine(spec.sample_rate, 2)
            .map_err(|e| format!("init offline engine: {e}"))?,
    );
    let eng = &owner.0;
    let mut app = App::new(
        Arc::clone(&eng.state),
        eng.lg_ptr,
        eng.sample_rate,
        eng.buses.clone(),
        Arc::clone(&eng.master_recorder),
        eng.keyboard_tx.clone(),
    );
    if let Some(dir) = &spec.store_dir_override {
        app.set_audio_store_dir(dir.clone());
    }
    app.sample_analysis = AnalysisService::synchronous();
    // Clip layer edit stacks evaluate off-thread in the live app; here they
    // must land before capture, or the clip plays its raw source (silent
    // when its loop brace sits past the unedited audio).
    app.audio_clips.eval_worker.synchronous = true;
    let project_name = project.name.clone();
    app.queue_bounce_project(&project_name, project)?;
    while app.has_pending_project_load() {
        app.advance_pending_project_load()?;
        if !unsafe { crate::audiograph::prepare_graph_for_render(eng.lg_ptr.0) } {
            return Err("offline graph preparation failed".into());
        }
    }
    app.sample_analysis.require_complete()?;
    app.publish_all_sampler_analysis_runtime();

    // Launch requested session clips and settle all base + slice decodes,
    // synchronous onset analyses, and procedural edit stacks.
    for &(track, clip_id) in &spec.launches {
        app.audio_clip_launch(track, Some(AudioClipId(clip_id)), ClipLaunchOptions::now())?;
    }
    for _ in 0..4 {
        app.sync_audio_track_playback();
        app.wait_for_audio_clip_decodes();
        app.sync_audio_track_playback();
        if app.audio_clips.decoding.is_empty() {
            break;
        }
    }

    // Tap the post-FX track node or group bus node.
    let (tap_name, left_node, left_port, right_node, right_port) = match spec.tap {
        OfflineTapTarget::TrackPostFx(track) => {
            let nodes = app
                .graph
                .track_node_ids
                .get(track)
                .ok_or_else(|| format!("track {track} missing from offline graph"))?;
            (format!("clip_bake_track_{track}"), nodes.pdc_id, 0, nodes.pdc_id, 1)
        }
        OfflineTapTarget::GroupBus(bus_id) => {
            let nodes = app
                .graph
                .bus_node_ids
                .iter()
                .find(|b| b.id == BusId(bus_id))
                .ok_or_else(|| format!("group bus {bus_id} missing from offline graph"))?;
            (format!("group_resample_bus_{bus_id}"), nodes.pdc_id, 0, nodes.pdc_id, 1)
        }
    };
    unsafe {
        add_audio_capture_tap(
            eng.lg_ptr.0,
            &tap_name,
            left_node,
            left_port,
            right_node,
            right_port,
            &mut capture_tap,
        )
    }?;
    if !unsafe { crate::audiograph::prepare_graph_for_render(eng.lg_ptr.0) } {
        return Err("offline graph preparation failed after installing capture tap".into());
    }

    let latency = unsafe { app.prepare_bounce_latency() }?;
    let bpm = spec.bpm.max(20);
    eng.state.transport.bpm.store(bpm, Ordering::Relaxed);
    eng.state.transport.playing.store(true, Ordering::Relaxed);
    eng.state.publish_scheduler_snapshot();

    let out_sr = eng.sample_rate;
    let sr = f64::from(out_sr.max(1));
    let cycle_frames = ((spec.cycle_beats.max(0.125) * 60.0 / f64::from(bpm)) * sr).round().max(1.0) as usize;
    let preroll_frames = if spec.preroll { cycle_frames } else { 0 };
    let capture_frames = cycle_frames * spec.cycles.max(1);
    let pdc_frames = latency.mix_latency as usize;
    let total_frames = preroll_frames + capture_frames + pdc_frames;
    let block_size = eng.block_size.max(1);
    let total_blocks = total_frames.div_ceil(block_size);
    let source_end = (total_blocks * block_size) as u64;

    let mut session = OfflineAudioSession::new_session(eng, source_end).map_err(|e| e.to_string())?;
    let mut scratch = vec![0.0f32; block_size * 2];
    let mut all = Vec::with_capacity(total_blocks * block_size * 2);

    for block in 0..total_blocks {
        let start = (block * block_size) as u64;
        capture_tap.clear();
        session.render_block(start, &mut scratch).map_err(|e| e.to_string())?;
        let copied = capture_tap.interleaved.len().min(block_size * 2);
        all.extend_from_slice(&capture_tap.interleaved[..copied]);
        if copied < block_size * 2 {
            all.resize(all.len() + (block_size * 2 - copied), 0.0);
        }
    }
    drop(session);
    drop(app);
    drop(owner);
    drop(capture_tap);

    let start_frame = preroll_frames + pdc_frames;
    let end_frame = (start_frame + capture_frames).min(all.len() / 2);
    if end_frame <= start_frame {
        return Err("offline resample captured empty audio".into());
    }
    Ok((all[start_frame * 2..end_frame * 2].to_vec(), out_sr))
}

/// Entry point for the dedicated `metal_seq clip-bake-worker` subprocess.
/// Runs before any live audio engine or UI exists in the process.
pub fn run_clip_bake_worker(
    mut args: impl Iterator<Item = String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut project_path: Option<PathBuf> = None;
    let mut spec_path: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut status_path: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--project" => project_path = Some(PathBuf::from(args.next().ok_or("--project needs a path")?)),
            "--spec" => spec_path = Some(PathBuf::from(args.next().ok_or("--spec needs a path")?)),
            "--out" => out_path = Some(PathBuf::from(args.next().ok_or("--out needs a path")?)),
            "--status" => status_path = Some(PathBuf::from(args.next().ok_or("--status needs a path")?)),
            other => return Err(format!("Unknown clip-bake-worker option: {other}").into()),
        }
    }
    let project_path = project_path.ok_or("--project is required")?;
    let spec_path = spec_path.ok_or("--spec is required")?;
    let out_path = out_path.ok_or("--out is required")?;
    let status_path = status_path.ok_or("--status is required")?;

    let app_paths = crate::app_paths::init()?;
    if !app_paths.is_release() {
        let _ = crate::paths::enter_sequencer_dir();
    }

    let outcome: Result<(u32, usize), String> = (|| {
        let project = crate::project::load_project_from_path(&project_path)
            .map_err(|e| format!("load bake project: {e}"))?;
        let spec_file = File::open(&spec_path).map_err(|e| format!("open bake spec: {e}"))?;
        let spec: ClipBakeWorkerSpec =
            serde_json::from_reader(spec_file).map_err(|e| format!("parse bake spec: {e}"))?;
        let (samples, sample_rate) = std::thread::Builder::new()
            .name("clip-bake-render".into())
            .stack_size(crate::REQUIRED_THREAD_STACK_SIZE)
            .spawn(move || run_offline_bake_isolated(project, &spec))
            .map_err(|e| format!("spawn bake render thread: {e}"))?
            .join()
            .map_err(|_| "clip bake render thread panicked".to_string())??;
        let frames = samples.len() / 2;
        write_stereo_f32_wav_atomic(&out_path, &samples, sample_rate)
            .map_err(|e| format!("write rendered wav: {e}"))?;
        Ok((sample_rate, frames))
    })();

    match outcome {
        Ok((sample_rate, frames)) => {
            let _ = write_status_atomic(&status_path, &ClipBakeWorkerStatus::Completed { sample_rate, frames });
            Ok(())
        }
        Err(message) => {
            let _ = write_status_atomic(&status_path, &ClipBakeWorkerStatus::Failed { message: message.clone() });
            Err(message.into())
        }
    }
}

impl App {
    /// Block until any background audio clip decodes finish (used by offline bake
    /// worker and tests).
    pub(crate) fn wait_for_audio_clip_decodes(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !self.audio_clips.decoding.is_empty() && std::time::Instant::now() < deadline {
            if let Ok(decoded) = self.audio_clips.rx.recv_timeout(std::time::Duration::from_millis(20)) {
                self.audio_clips.land(decoded);
            }
        }
    }

    /// Loop length of `clip` in beats at `project_bpm`.
    pub(crate) fn audio_clip_cycle_beats(&self, clip: &AudioClip, project_bpm: f64) -> Option<f64> {
        let pcm = self.audio_clip_effective_pcm(clip)?;
        let total = pcm.frames() as u64;
        if total == 0 {
            return None;
        }
        let rate = f64::from(pcm.sample_rate.max(1));
        let end = if clip.loop_end == 0 { total } else { clip.loop_end.min(total) };
        let start = if clip.looping {
            clip.loop_start.min(end.saturating_sub(1))
        } else {
            clip.start_frame.min(end.saturating_sub(1))
        };
        if end <= start {
            return None;
        }
        if clip.warp.enabled {
            let sample_bpm = clip.warp.effective_sample_bpm(project_bpm);
            let map = WarpMap::new(&clip.warp.markers, clip.warp.anchor_frame as f64, sample_bpm, rate);
            let beats = map.beat_at(end as f64) - map.beat_at(start as f64);
            (beats.is_finite() && beats > 1e-4).then_some(beats)
        } else {
            let speed = 2f64.powf(f64::from(clip.transpose) / 12.0);
            let secs = ((end - start) as f64 / rate) / speed;
            let beats = secs * project_bpm / 60.0;
            (beats.is_finite() && beats > 1e-4).then_some(beats)
        }
    }

    /// Build the immutable `(ProjectFile, ClipBakeWorkerSpec)` for baking
    /// session clip `id` of `track` through its Track FX chain.
    pub(crate) fn build_clip_bake_spec(
        &mut self,
        track: usize,
        id: AudioClipId,
        preroll: bool,
    ) -> Result<(ProjectFile, ClipBakeWorkerSpec, TrackId, usize, bool, String), String> {
        let track_id = self.require_clip_track(track)?;
        let clip = self.clip_on(track_id, track, id)?.clone();
        let target_slot = self.next_empty_audio_slot(track_id, clip.slot);
        let bpm = self.state.transport.bpm.load(Ordering::Relaxed).max(20);
        let project_bpm = f64::from(bpm);
        let base_label = if clip.name.is_empty() { "Clip".to_string() } else { clip.name.clone() };
        let new_name = format!("{base_label} [resample]");
        let cycle_beats = self.audio_clip_cycle_beats(&clip, project_bpm).unwrap_or(4.0);
        let project = self.capture_export_project()?;
        let store_dir_override = self.audio_tracks.has_store_dir_override().then(|| self.audio_tracks.store_dir());
        let spec = ClipBakeWorkerSpec {
            tap: OfflineTapTarget::TrackPostFx(track),
            launches: vec![(track, id.0)],
            unmute_track: Some(track),
            unmute_bus: None,
            sample_rate: self.graph.sample_rate.max(1),
            bpm,
            cycle_beats,
            cycles: 1,
            preroll: preroll && clip.looping,
            store_dir_override,
        };
        Ok((project, spec, track_id, target_slot, clip.looping, new_name))
    }

    /// Build the immutable `(ProjectFile, ClipBakeWorkerSpec)` for resampling
    /// track group `group_id` into `(target_track, target_slot)`.
    pub(crate) fn build_group_resample_spec(
        &mut self,
        group_id: u64,
        target_track: usize,
        cycles: usize,
        preroll: bool,
    ) -> Result<(ProjectFile, ClipBakeWorkerSpec, TrackId, String), String> {
        let target_track_id = self.require_clip_track(target_track)?;
        let group = self
            .groups
            .iter()
            .find(|g| g.id == group_id)
            .cloned()
            .ok_or_else(|| format!("group {group_id} not found"))?;
        let bpm = self.state.transport.bpm.load(Ordering::Relaxed).max(20);
        let project_bpm = f64::from(bpm);

        let mut longest_beats = 0.0f64;
        let mut launches: Vec<(usize, u64)> = Vec::new();
        for &member in &group.members {
            if member >= self.tracks.len() {
                continue;
            }
            if self.state.pattern.track_params[member].is_muted() {
                continue;
            }
            if let Some(member_tid) = self.audio_clip_track_id(member) {
                let active_id = self
                    .audio_clips
                    .launches
                    .get(&member_tid)
                    .filter(|l| l.clip != 0)
                    .map(|l| AudioClipId(l.clip))
                    .or_else(|| self.audio_clip_shown(member))
                    .or_else(|| self.audio_clips.store.clips(member_tid).first().map(|c| c.id));
                if let Some(cid) = active_id {
                    if let Some(clip) = self.audio_clips.store.get(member_tid, cid) {
                        if let Some(beats) = self.audio_clip_cycle_beats(clip, project_bpm) {
                            longest_beats = longest_beats.max(beats);
                        }
                        launches.push((member, cid.0));
                    }
                }
            } else {
                let steps = self.state.pattern.track_params[member].get_num_steps();
                let timebase = self.state.pattern.track_params[member].get_timebase();
                let beats = timebase.cycle_beats(steps);
                if beats.is_finite() && beats > 0.0 {
                    longest_beats = longest_beats.max(beats);
                }
            }
        }
        let cycle_beats = if longest_beats > 1e-4 { longest_beats } else { 4.0 };
        let label = if group.name.is_empty() {
            format!("Group {group_id} resample")
        } else {
            format!("{} resample", group.name)
        };
        let project = self.capture_export_project()?;
        let store_dir_override = self.audio_tracks.has_store_dir_override().then(|| self.audio_tracks.store_dir());
        let spec = ClipBakeWorkerSpec {
            tap: OfflineTapTarget::GroupBus(group.bus_id),
            launches,
            unmute_track: None,
            unmute_bus: Some(group.bus_id),
            sample_rate: self.graph.sample_rate.max(1),
            bpm,
            cycle_beats,
            cycles: cycles.max(1),
            preroll,
            store_dir_override,
        };
        Ok((project, spec, target_track_id, label))
    }

    /// Ensure `clip`'s base source, referenced slice sources, active edit stack,
    /// and Beats-mode onset analysis are ready for synchronous dry rendering.
    pub(super) fn ensure_audio_clip_ready_for_dry_render(&mut self, clip: &AudioClip) -> Result<(), String> {
        let mut sources = vec![clip.source.clone()];
        sources.extend(clip.slice_sources().map(str::to_string));
        let mut pending = false;
        for source in sources {
            if self.audio_clips.resident(&source).is_none()
                && !self.audio_clips.failed_sources.contains(&source)
            {
                self.audio_clips.request_decode(&source);
                pending = true;
            }
        }
        // Only block when this clip's own sources are missing; unrelated
        // in-flight decodes must not stall the UI thread.
        if pending {
            self.wait_for_audio_clip_decodes();
        }
        let needs_edits = clip.has_active_edits()
            || self
                .audio_clips
                .active_stamp
                .as_ref()
                .is_some_and(|s| s.stamp.clip == clip.id);
        if needs_edits {
            self.sync_audio_clips();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while self.audio_clips.eval_worker.has_submitted(clip.id)
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
                self.sync_audio_clips();
            }
            // Rendering past the deadline would silently drop the edits.
            if self.audio_clips.eval_worker.has_submitted(clip.id) {
                return Err("Clip edits are still rendering; try again".into());
            }
        }
        if clip.warp.enabled && clip.warp.mode == crate::sequencer::WarpMode::Beats {
            self.sync_clip_analyses();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while self.audio_clips.analyzing.contains_key(&clip.source)
                && std::time::Instant::now() < deadline
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
                self.sync_clip_analyses();
            }
        }
        Ok(())
    }

    /// Synchronously dry-render session clip `id` of `track` into interleaved
    /// stereo PCM (non-destructive edits + warp/warp markers + pitch + gain)
    /// and store it as a content-addressed derived sample.
    fn dry_render_and_store_audio_clip(
        &mut self,
        track: usize,
        id: AudioClipId,
    ) -> Result<(TrackId, AudioClip, String, String, f64), String> {
        let track_id = self.require_clip_track(track)?;
        let clip = self.clip_on(track_id, track, id)?.clone();
        self.ensure_audio_clip_ready_for_dry_render(&clip)?;
        let bpm = self.state.transport.bpm.load(Ordering::Relaxed).max(20);
        let project_bpm = f64::from(bpm);
        let base_label = if clip.name.is_empty() { "Clip".to_string() } else { clip.name.clone() };
        let new_name = if base_label.ends_with(" [dry]") {
            base_label
        } else {
            format!("{base_label} [dry]")
        };
        let pcm = self
            .audio_clip_effective_pcm(&clip)
            .ok_or("clip audio is not loaded yet")?;
        let total = pcm.frames() as u64;
        let end = if clip.loop_end == 0 { total } else { clip.loop_end.min(total) };
        let start = if clip.looping {
            clip.loop_start.min(end.saturating_sub(1))
        } else {
            clip.start_frame.min(end.saturating_sub(1))
        };
        if end <= start {
            return Err("clip loop region is empty".into());
        }
        let rendered = if !is_identity_warp(&clip.warp, project_bpm) || clip.transpose.abs() > 1e-4 {
            let onsets = self.audio_clip_effective_onsets(&clip).map_or(&[][..], |(o, _)| o);
            render_warp_offline_with_transpose(
                &pcm,
                onsets,
                &clip.warp,
                project_bpm,
                start,
                end,
                clip.transpose,
            )
        } else {
            let s = start as usize;
            let e = end as usize;
            SourcePcm {
                samples: pcm.samples[s * 2..e * 2].to_vec().into_boxed_slice(),
                sample_rate: pcm.sample_rate,
            }
        };
        let gain = gain_from_db(clip.gain_db);
        let samples: Vec<f32> = rendered.samples.iter().map(|&v| v * gain).collect();
        let source_ref = self.store_clip_pcm(
            samples,
            rendered.sample_rate,
            &new_name,
            &[],
            Some(crate::sample_db::RESAMPLE_METHOD),
            Some(&clip.source),
        )?;
        Ok((track_id, clip, source_ref, new_name, project_bpm))
    }

    /// Dry-resample session clip `id` of `track` (baking waveform edits, warp
    /// markers/stretch, transpose, loop/start bounds, and gain) into a stored
    /// WAV file and return its resolved filesystem path and display title.
    pub fn audio_clip_dry_resample_to_path(
        &mut self,
        track: usize,
        id: AudioClipId,
    ) -> Result<(PathBuf, String), String> {
        let (_track_id, _clip, source_ref, new_name, _project_bpm) =
            self.dry_render_and_store_audio_clip(track, id)?;
        Ok((super::clip_source_path(&source_ref), new_name))
    }

    /// Bake session clip `id` of `track` into the next empty slot below it.
    /// - `with_fx = false`: instant synchronous dry render (edits + warp + pitch + gain).
    /// - `with_fx = true`: isolated subprocess render through the track's full FX
    ///   chain (with 1-loop preroll when looping so reverb/delay tails wrap seamlessly).
    pub fn audio_clip_bake(
        &mut self,
        track: usize,
        id: AudioClipId,
        with_fx: bool,
        preroll: bool,
    ) -> Result<Option<AudioClipId>, String> {
        if self.audio_clips.active_stamp.as_ref().is_some_and(|s| s.stamp.clip == id) {
            self.audio_clip_stamp_commit()?;
        }
        if !with_fx {
            let (track_id, clip, source_ref, new_name, project_bpm) =
                self.dry_render_and_store_audio_clip(track, id)?;
            let target_slot = self.next_empty_audio_slot(track_id, clip.slot);
            let new_id = self.audio_clip_create(track, &source_ref, &new_name, Some(target_slot), None)?;
            self.audio_clip_edit(track, new_id, |c| {
                c.warp.enabled = clip.warp.enabled;
                c.warp.sample_bpm = Some(project_bpm as f32);
                c.looping = clip.looping;
            })?;
            self.audio_clip_set_selection(Some((track_id, new_id)));
            self.audio_clips.view_revision += 1;
            return Ok(Some(new_id));
        }

        let (project, spec, track_id, target_slot, looping, new_name) =
            self.build_clip_bake_spec(track, id, preroll)?;
        self.spawn_offline_bake_process(
            project,
            spec,
            track,
            track_id,
            Some(target_slot),
            false,
            true,
            looping,
            new_name,
        )?;
        Ok(None)
    }

    /// Resample track group `group_id` into `(target_track, target_slot)` for
    /// `cycles` passes of the longest active loop across all unmuted group
    /// members, leaving all source tracks untouched.
    pub fn audio_clip_resample_group(
        &mut self,
        group_id: u64,
        target_track: usize,
        target_slot: Option<usize>,
        cycles: usize,
        preroll: bool,
    ) -> Result<(), String> {
        let (project, spec, target_track_id, label) =
            self.build_group_resample_spec(group_id, target_track, cycles, preroll)?;
        self.spawn_offline_bake_process(
            project,
            spec,
            target_track,
            target_track_id,
            target_slot,
            true,
            false,
            true,
            label,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_offline_bake_process(
        &mut self,
        project: ProjectFile,
        spec: ClipBakeWorkerSpec,
        target_track_index: usize,
        target_track: TrackId,
        target_slot: Option<usize>,
        replace_existing: bool,
        select_on_land: bool,
        looping: bool,
        name: String,
    ) -> Result<(), String> {
        let executable = std::env::current_exe().map_err(|e| format!("locate worker executable: {e}"))?;
        let directory = tempfile::tempdir().map_err(|e| format!("create bake tempdir: {e}"))?;
        let project_path = directory.path().join("project.json");
        let spec_path = directory.path().join("spec.json");
        let out_path = directory.path().join("out.wav");
        let status_path = directory.path().join("status.json");
        let log_path = directory.path().join("worker.log");

        serde_json::to_writer(
            File::create(&project_path).map_err(|e| format!("write bake project: {e}"))?,
            &project,
        )
        .map_err(|e| format!("serialize bake project: {e}"))?;
        serde_json::to_writer(
            File::create(&spec_path).map_err(|e| format!("write bake spec: {e}"))?,
            &spec,
        )
        .map_err(|e| format!("serialize bake spec: {e}"))?;
        let log = File::create(&log_path).map_err(|e| format!("create bake log: {e}"))?;

        let mut command = Command::new(&executable);
        command
            .arg("clip-bake-worker")
            .arg("--project")
            .arg(&project_path)
            .arg("--spec")
            .arg(&spec_path)
            .arg("--out")
            .arg(&out_path)
            .arg("--status")
            .arg(&status_path)
            .stdin(Stdio::null())
            .stdout(log.try_clone().map_err(|e| format!("clone bake log: {e}"))?)
            .stderr(log);
        if let Some(dir) = &spec.store_dir_override {
            command.env("ESEQ_AUDIO_STORE_DIR", dir);
        } else {
            command.env("ESEQ_AUDIO_STORE_DIR", self.audio_tracks.store_dir());
        }

        let child = command
            .spawn()
            .map_err(|e| format!("spawn clip-bake-worker: {e}"))?;

        let job_id = self.audio_clips.bakes.next_job_id;
        self.audio_clips.bakes.next_job_id += 1;
        BAKES_IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
        self.audio_clips.bakes.pending.push((
            job_id,
            PendingBakeSlot { track: target_track_index, slot: target_slot, label: name.clone() },
        ));
        self.audio_clips.bakes.active.push(ActiveBakeProcess {
            job_id,
            child,
            directory,
            out_path,
            status_path,
            log_path,
            target_track,
            target_slot,
            replace_existing,
            select_on_land,
            looping,
            bpm: spec.bpm,
            name,
        });
        self.audio_clips.view_revision += 1;
        Ok(())
    }

    /// Land completed offline PCM into `target_track` / `target_slot`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn land_baked_clip_pcm(
        &mut self,
        target_track: TrackId,
        target_slot: Option<usize>,
        replace_existing: bool,
        select_on_land: bool,
        looping: bool,
        bpm: u32,
        name: &str,
        samples: Vec<f32>,
        sample_rate: u32,
    ) -> Result<AudioClipId, String> {
        let Some(track) = self.track_registry.index_of(target_track) else {
            return Err("target audio track no longer exists".into());
        };
        let source_ref = self.store_clip_pcm(
            samples,
            sample_rate,
            name,
            &[],
            Some(crate::sample_db::RESAMPLE_METHOD),
            None,
        )?;
        if replace_existing {
            if let Some(slot) = target_slot {
                for old in self.audio_clips.store.ids_in_slot(target_track, slot) {
                    let _ = self.audio_clip_delete(track, old);
                }
            }
        }
        let new_id = self.audio_clip_create(track, &source_ref, name, target_slot, None)?;
        self.audio_clip_edit(track, new_id, |c| {
            c.warp.enabled = true;
            c.warp.sample_bpm = Some(bpm as f32);
            c.looping = looping;
        })?;
        if select_on_land {
            self.audio_clip_set_selection(Some((target_track, new_id)));
        }
        let slot_label = target_slot.map_or_else(|| "clip list".into(), |s| format!("slot {}", s + 1));
        self.audio_clips
            .bakes
            .notices
            .push(format!("Resampled \"{name}\" into {slot_label}"));
        self.audio_clips.view_revision += 1;
        Ok(new_id)
    }

    pub(crate) fn poll_clip_bakes(&mut self) {
        if self.audio_clips.bakes.active.is_empty() {
            return;
        }
        let mut finished: Vec<(ActiveBakeProcess, Result<std::process::ExitStatus, io::Error>)> = Vec::new();
        let mut idx = 0;
        while idx < self.audio_clips.bakes.active.len() {
            match self.audio_clips.bakes.active[idx].child.try_wait() {
                Ok(Some(status)) => {
                    let job = self.audio_clips.bakes.active.remove(idx);
                    BAKES_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
                    finished.push((job, Ok(status)));
                }
                Ok(None) => idx += 1,
                Err(err) => {
                    let job = self.audio_clips.bakes.active.remove(idx);
                    BAKES_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
                    finished.push((job, Err(err)));
                }
            }
        }

        for (job, wait_result) in finished {
            self.audio_clips.bakes.pending.retain(|(id, _)| *id != job.job_id);
            let outcome: Result<(Vec<f32>, u32), String> = match wait_result {
                Err(err) => Err(format!("wait for bake worker: {err}")),
                Ok(exit) => {
                    let parsed: Option<ClipBakeWorkerStatus> = File::open(&job.status_path)
                        .ok()
                        .and_then(|f| serde_json::from_reader(f).ok());
                    match parsed {
                        Some(ClipBakeWorkerStatus::Completed { .. }) if exit.success() => {
                            read_stereo_f32_wav(&job.out_path)
                        }
                        Some(ClipBakeWorkerStatus::Failed { message }) => Err(message),
                        _ => {
                            let tail = std::fs::read_to_string(&job.log_path)
                                .ok()
                                .map(|s| {
                                    s.lines()
                                        .rev()
                                        .take(4)
                                        .collect::<Vec<_>>()
                                        .into_iter()
                                        .rev()
                                        .collect::<Vec<_>>()
                                        .join(" | ")
                                })
                                .unwrap_or_default();
                            if tail.is_empty() {
                                Err(format!("resample worker exited ({exit})"))
                            } else {
                                Err(format!("resample worker exited ({exit}): {tail}"))
                            }
                        }
                    }
                }
            };
            drop(job.directory);
            match outcome {
                Ok((samples, sample_rate)) => {
                    if let Err(err) = self.land_baked_clip_pcm(
                        job.target_track,
                        job.target_slot,
                        job.replace_existing,
                        job.select_on_land,
                        job.looping,
                        job.bpm,
                        &job.name,
                        samples,
                        sample_rate,
                    ) {
                        eprintln!("clip-bake land failed: {err}");
                        self.audio_clips.bakes.notices.push(format!("Resample save failed: {err}"));
                    }
                }
                Err(err) => {
                    eprintln!("clip-bake failed: {err}");
                    self.audio_clips.bakes.notices.push(format!("Resample failed: {err}"));
                }
            }
            self.audio_clips.view_revision += 1;
        }
    }

    pub fn take_audio_clip_bake_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.audio_clips.bakes.notices)
    }

    pub fn pending_audio_clip_bakes(&self) -> Vec<PendingBakeSlot> {
        self.audio_clips.bakes.pending.iter().map(|(_, s)| s.clone()).collect()
    }
}
