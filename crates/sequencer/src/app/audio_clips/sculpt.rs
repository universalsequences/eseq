//! Session audio clip waveform sculpting, Slice Clipboard, Wet-Stamp Paste-Mix
//! staging, and atomic clip-edit Undo/Redo (`docs/audio-clip-sculpting-spec.md`).

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};

use crate::analysis::AnalysisEntry;
use crate::audio_track::SourcePcm;
use crate::instruments::warp_map::markers_key;
use crate::sequencer::{
    AudioClip, AudioClipId, ClipEdit, ClipEditOp, EdgeMode, EditPos, EditRange, FadeDirection, SliceWarpMode, TrackId, WarpMode,
};

use super::super::App;
use super::edits::{
    base_stack_hash, build_live_overlay, effective_slice_duration_seconds,
    evaluate_clip_stack_cancellable, fold_warp_if_needed, frame_to_edit_pos, is_identity_warp,
    prepare_live_overlay_slice, region_peak, render_warp_offline, resolve_edit_pos,
    stamp_cut_range_seconds, ClipEditCache, PreparedSliceKey, StagedStamp,
};
use super::{
    clip_channel_first_bucket, clip_waveform_key, ActiveStampState, RenderedClip, SliceClipboard,
    CLIP_WAVEFORM_FIRST_BUCKET,
};

/// Background clip-sculpt evaluations in flight (queued, running, or waiting to
/// be drained on the UI thread). Keeps `audio_clips::decoding()` true so the UI
/// event loop and headless capture poll until the latest render lands.
static EVALS_IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);

pub(super) fn evals_in_flight() -> bool {
    EVALS_IN_FLIGHT.load(Ordering::Relaxed) > 0
}

struct ClipEvalJob {
    clip_id: AudioClipId,
    eval_key: u64,
    seq: u64,
    wf_key: String,
    prev_wf_key: Option<String>,
    prev_stack_hash: Option<u64>,
    skip_edit_id: Option<u64>,
    was_staged: bool,
    base_pcm: Arc<SourcePcm>,
    base_onsets: Arc<[u32]>,
    initial_bpm: f64,
    initial_anchor: f64,
    edits: Vec<ClipEdit>,
    staged: Option<StagedStamp>,
    slices: HashMap<String, (Arc<SourcePcm>, Arc<[u32]>)>,
    cancel_seq: Arc<AtomicU64>,
}

struct ClipEvalDone {
    clip_id: AudioClipId,
    eval_key: u64,
    stack_hash: u64,
    seq: u64,
    wf_key: String,
    was_staged: bool,
    pcm: Arc<SourcePcm>,
}

struct LiveSliceJob {
    clip_id: AudioClipId,
    key: PreparedSliceKey,
    seq: u64,
    stamp: StagedStamp,
    canvas_rate: u32,
    canvas_bpm: f64,
    canvas_frames: usize,
    cancel_seq: Arc<AtomicU64>,
}

struct LiveSliceDone {
    clip_id: AudioClipId,
    key: PreparedSliceKey,
    seq: u64,
    samples: Arc<[f32]>,
    nominal_frames: usize,
}

enum EvalDone {
    ClipStack(ClipEvalDone),
    LiveSlice(LiveSliceDone),
}

#[derive(Default)]
struct EvalWorkerQueue {
    jobs: HashMap<AudioClipId, ClipEvalJob>,
    live_slice: Option<LiveSliceJob>,
    shutdown: bool,
}

struct EvalWorkerShared {
    pending: Mutex<EvalWorkerQueue>,
    cv: Condvar,
}

/// Coalescing, latest-wins, mid-FFT-cancellable background worker for offline
/// clip-sculpting, live overlay slice preparation, and waveform peak building.
pub(crate) struct ClipEvalWorker {
    shared: Arc<EvalWorkerShared>,
    tx: Sender<EvalDone>,
    rx: Receiver<EvalDone>,
    cancel_seqs: HashMap<AudioClipId, Arc<AtomicU64>>,
    /// Latest `(eval_key, seq)` submitted for each clip (prevents duplicate submissions).
    submitted: HashMap<AudioClipId, (u64, u64)>,
    slice_cancel_seq: Arc<AtomicU64>,
    submitted_slice: Option<(PreparedSliceKey, u64)>,
    next_seq: u64,
    thread: Option<std::thread::JoinHandle<()>>,
    /// Synchronous mode for deterministic unit tests; async off-thread in the live app.
    pub(crate) synchronous: bool,
}

impl Default for ClipEvalWorker {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            shared: Arc::new(EvalWorkerShared {
                pending: Mutex::new(EvalWorkerQueue::default()),
                cv: Condvar::new(),
            }),
            tx,
            rx,
            cancel_seqs: HashMap::new(),
            submitted: HashMap::new(),
            slice_cancel_seq: Arc::new(AtomicU64::new(0)),
            submitted_slice: None,
            next_seq: 0,
            thread: None,
            synchronous: cfg!(test),
        }
    }
}

impl Drop for ClipEvalWorker {
    fn drop(&mut self) {
        for seq in self.cancel_seqs.values() {
            seq.fetch_add(1, Ordering::Relaxed);
        }
        self.slice_cancel_seq.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut q) = self.shared.pending.lock() {
            let dropped = q.jobs.len() + usize::from(q.live_slice.take().is_some());
            q.jobs.clear();
            q.shutdown = true;
            if dropped > 0 {
                EVALS_IN_FLIGHT.fetch_sub(dropped, Ordering::Relaxed);
            }
            self.shared.cv.notify_all();
        }
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        while let Ok(done) = self.rx.try_recv() {
            if let EvalDone::ClipStack(done) = done {
                eseqlisp::audio::sample::SampleBuffer::unregister(&done.wf_key);
            }
            EVALS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl ClipEvalWorker {
    fn ensure_spawned(&mut self) {
        if self.thread.is_some() {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let tx = self.tx.clone();
        if let Ok(handle) = std::thread::Builder::new()
            .name("eseq-clip-eval".into())
            .spawn(move || Self::worker_loop(shared, tx))
        {
            self.thread = Some(handle);
        }
    }

    fn worker_loop(shared: Arc<EvalWorkerShared>, tx: Sender<EvalDone>) {
        enum NextWork {
            LiveSlice(LiveSliceJob),
            ClipStack(ClipEvalJob),
        }
        let mut cache = ClipEditCache::default();
        loop {
            let work = {
                let Ok(mut q) = shared.pending.lock() else {
                    return;
                };
                while q.jobs.is_empty() && q.live_slice.is_none() && !q.shutdown {
                    q = match shared.cv.wait(q) {
                        Ok(guard) => guard,
                        Err(_) => return,
                    };
                }
                if q.shutdown {
                    let remaining = q.jobs.len() + usize::from(q.live_slice.take().is_some());
                    q.jobs.clear();
                    if remaining > 0 {
                        EVALS_IN_FLIGHT.fetch_sub(remaining, Ordering::Relaxed);
                    }
                    return;
                }
                // Prioritize interactive live slice preparation over background stack renders.
                if let Some(slice_job) = q.live_slice.take() {
                    NextWork::LiveSlice(slice_job)
                } else if let Some((&clip_id, _)) = q.jobs.iter().next() {
                    let Some(job) = q.jobs.remove(&clip_id) else {
                        continue;
                    };
                    NextWork::ClipStack(job)
                } else {
                    continue;
                }
            };
            match work {
                NextWork::LiveSlice(job) => {
                    let cancelled = || job.cancel_seq.load(Ordering::Relaxed) != job.seq;
                    if cancelled() {
                        EVALS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
                        continue;
                    }
                    let prepared = prepare_live_overlay_slice(
                        &job.stamp,
                        job.canvas_rate,
                        job.canvas_bpm,
                        job.canvas_frames,
                        &mut cache,
                        &cancelled,
                    );
                    let Some((samples, nominal_frames)) = prepared else {
                        EVALS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
                        continue;
                    };
                    if cancelled() {
                        EVALS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
                        continue;
                    }
                    let done = EvalDone::LiveSlice(LiveSliceDone {
                        clip_id: job.clip_id,
                        key: job.key,
                        seq: job.seq,
                        samples,
                        nominal_frames,
                    });
                    if tx.send(done).is_err() {
                        EVALS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
                    }
                }
                NextWork::ClipStack(job) => {
                    let cancelled = || job.cancel_seq.load(Ordering::Relaxed) != job.seq;
                    if cancelled() {
                        EVALS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
                        continue;
                    }
                    let evaluated = evaluate_clip_stack_cancellable(
                        job.clip_id,
                        &job.base_pcm,
                        &job.base_onsets,
                        job.initial_bpm,
                        job.initial_anchor,
                        &job.edits,
                        job.staged.as_ref(),
                        job.skip_edit_id,
                        job.prev_stack_hash,
                        &|src| job.slices.get(src).cloned(),
                        &mut cache,
                        &cancelled,
                    );
                    let Some(eval) = evaluated else {
                        EVALS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
                        continue;
                    };
                    if cancelled() {
                        EVALS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
                        continue;
                    }
                    // Patch or build waveform peak pyramids right here off the UI thread.
                    register_or_patch_rendered_waveform(
                        job.prev_wf_key.as_deref(),
                        &job.wf_key,
                        &eval.pcm,
                        eval.dirty_range,
                    );
                    if cancelled() {
                        eseqlisp::audio::sample::SampleBuffer::unregister(&job.wf_key);
                        EVALS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
                        continue;
                    }
                    let done = EvalDone::ClipStack(ClipEvalDone {
                        clip_id: job.clip_id,
                        eval_key: job.eval_key,
                        stack_hash: eval.stack_hash,
                        seq: job.seq,
                        wf_key: job.wf_key,
                        was_staged: job.was_staged,
                        pcm: eval.pcm,
                    });
                    if let Err(err) = tx.send(done) {
                        if let EvalDone::ClipStack(d) = err.0 {
                            eseqlisp::audio::sample::SampleBuffer::unregister(&d.wf_key);
                        }
                        EVALS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            }
        }
    }

    fn cancel(&mut self, clip_id: AudioClipId) {
        self.submitted.remove(&clip_id);
        if let Some(seq) = self.cancel_seqs.get(&clip_id) {
            seq.fetch_add(1, Ordering::Relaxed);
        }
        if let Ok(mut q) = self.shared.pending.lock() {
            if q.jobs.remove(&clip_id).is_some() {
                EVALS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }

    fn cancel_live_slice(&mut self) {
        self.submitted_slice = None;
        self.slice_cancel_seq.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut q) = self.shared.pending.lock() {
            if q.live_slice.take().is_some() {
                EVALS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }

    pub(crate) fn has_pending_work(&self) -> bool {
        !self.submitted.is_empty() || self.submitted_slice.is_some()
    }

    fn is_submitted(&self, clip_id: AudioClipId, eval_key: u64) -> bool {
        self.submitted
            .get(&clip_id)
            .is_some_and(|&(k, _)| k == eval_key)
    }

    pub(super) fn has_submitted(&self, clip_id: AudioClipId) -> bool {
        self.submitted.contains_key(&clip_id)
    }

    fn is_live_slice_submitted(&self, key: PreparedSliceKey) -> bool {
        self.submitted_slice.is_some_and(|(k, _)| k == key)
    }

    fn submit_live_slice(
        &mut self,
        clip_id: AudioClipId,
        key: PreparedSliceKey,
        stamp: StagedStamp,
        canvas_rate: u32,
        canvas_bpm: f64,
        canvas_frames: usize,
    ) {
        self.ensure_spawned();
        self.next_seq += 1;
        let seq = self.next_seq;
        self.slice_cancel_seq.store(seq, Ordering::Relaxed);
        self.submitted_slice = Some((key, seq));
        let job = LiveSliceJob {
            clip_id,
            key,
            seq,
            stamp,
            canvas_rate,
            canvas_bpm,
            canvas_frames,
            cancel_seq: Arc::clone(&self.slice_cancel_seq),
        };
        if let Ok(mut q) = self.shared.pending.lock() {
            let replaced = q.live_slice.replace(job).is_some();
            if !replaced {
                EVALS_IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
            }
            self.shared.cv.notify_one();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn submit(
        &mut self,
        clip_id: AudioClipId,
        eval_key: u64,
        prev_wf_key: Option<String>,
        prev_stack_hash: Option<u64>,
        skip_edit_id: Option<u64>,
        base_pcm: Arc<SourcePcm>,
        base_onsets: Arc<[u32]>,
        initial_bpm: f64,
        initial_anchor: f64,
        edits: Vec<ClipEdit>,
        staged: Option<StagedStamp>,
        slices: HashMap<String, (Arc<SourcePcm>, Arc<[u32]>)>,
    ) {
        self.ensure_spawned();
        self.next_seq += 1;
        let seq = self.next_seq;
        let cancel_seq = Arc::clone(
            self.cancel_seqs
                .entry(clip_id)
                .or_insert_with(|| Arc::new(AtomicU64::new(0))),
        );
        cancel_seq.store(seq, Ordering::Relaxed);
        self.submitted.insert(clip_id, (eval_key, seq));

        let wf_key = format!("clip-edit:{}:{seq}", clip_id.0);
        let was_staged = staged.is_some();
        let job = ClipEvalJob {
            clip_id,
            eval_key,
            seq,
            wf_key,
            prev_wf_key,
            prev_stack_hash,
            skip_edit_id,
            was_staged,
            base_pcm,
            base_onsets,
            initial_bpm,
            initial_anchor,
            edits,
            staged,
            slices,
            cancel_seq,
        };
        if let Ok(mut q) = self.shared.pending.lock() {
            if q.jobs.insert(clip_id, job).is_none() {
                EVALS_IN_FLIGHT.fetch_add(1, Ordering::Relaxed);
            }
            self.shared.cv.notify_one();
        }
    }

    fn drain_completed(&mut self) -> (Vec<ClipEvalDone>, Vec<LiveSliceDone>) {
        let mut stacks = Vec::new();
        let mut slices = Vec::new();
        while let Ok(done) = self.rx.try_recv() {
            EVALS_IN_FLIGHT.fetch_sub(1, Ordering::Relaxed);
            match done {
                EvalDone::ClipStack(done) => {
                    if self
                        .submitted
                        .get(&done.clip_id)
                        .is_some_and(|&(_, s)| s == done.seq)
                    {
                        self.submitted.remove(&done.clip_id);
                    }
                    stacks.push(done);
                }
                EvalDone::LiveSlice(done) => {
                    if self.submitted_slice.is_some_and(|(_, s)| s == done.seq) {
                        self.submitted_slice = None;
                    }
                    slices.push(done);
                }
            }
        }
        (stacks, slices)
    }
}

fn register_rendered_waveform(key: &str, pcm: &SourcePcm) {
    let path = PathBuf::from(key);
    let sample_rate = pcm.sample_rate.max(1);
    eseqlisp::audio::sample::SampleBuffer::unregister(key);
    let fine = clip_channel_first_bucket(pcm.frames());
    eseqlisp::audio::sample::SampleBuffer::register_stereo_coarse(
        &path,
        sample_rate,
        &pcm.samples,
        CLIP_WAVEFORM_FIRST_BUCKET,
        fine,
    );
}

fn register_or_patch_rendered_waveform(
    prev_key: Option<&str>,
    new_key: &str,
    pcm: &SourcePcm,
    dirty_range: Option<(usize, usize)>,
) {
    let sample_rate = pcm.sample_rate.max(1);
    let fine = clip_channel_first_bucket(pcm.frames());
    if let (Some(prev), Some((lo, hi))) = (prev_key, dirty_range) {
        if eseqlisp::audio::sample::SampleBuffer::patch_stereo_coarse(
            prev,
            new_key,
            sample_rate,
            &pcm.samples,
            CLIP_WAVEFORM_FIRST_BUCKET,
            fine,
            lo,
            hi,
        ) {
            return;
        }
    }
    register_rendered_waveform(new_key, pcm);
}

/// Whether `stamp` can be previewed cleanly via the O(1) real-time
/// [`SessionLiveOverlay`] on top of the committed canvas without cloning the
/// host clip's full PCM buffer.
///
/// True for all brand-new stamps (Edit Selection / Lift, Paste Mix, Paste
/// Overwrite, Browser Drop) and for re-editing a tail edit in place when no
/// non-bypassed edits follow it in `clip.edits`.
pub(super) fn can_use_live_overlay(clip: &AudioClip, stamp: &StagedStamp) -> bool {
    match stamp.editing_id {
        None => true,
        Some(eid) => {
            let Some(pos) = clip.edits.iter().position(|e| e.id == eid) else {
                return true;
            };
            clip.edits[pos + 1..].iter().all(|e| e.bypassed)
        }
    }
}

fn encode_stereo_f32_wav(samples: &[f32], sample_rate: u32) -> Result<Vec<u8>, String> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: sample_rate.max(1),
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::new(&mut cursor, spec).map_err(|e| format!("wav header: {e}"))?;
    for &sample in samples {
        let clamped = if sample.is_finite() { sample } else { 0.0 };
        writer.write_sample(clamped).map_err(|e| format!("wav sample: {e}"))?;
    }
    writer.finalize().map_err(|e| format!("wav finalize: {e}"))?;
    Ok(cursor.into_inner())
}

fn eval_state_hash(
    base: &Arc<SourcePcm>,
    clip: &AudioClip,
    project_bpm: f64,
    staged_rev: Option<u64>,
    skip_edit_id: Option<u64>,
    slice_ptrs: &[usize],
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    Arc::as_ptr(base).hash(&mut h);
    clip.id.0.hash(&mut h);
    clip.edits.len().hash(&mut h);
    for edit in &clip.edits {
        edit.id.hash(&mut h);
        edit.bypassed.hash(&mut h);
        if let Ok(json) = serde_json::to_string(&edit.op) {
            json.hash(&mut h);
        }
    }
    clip.warp.enabled.hash(&mut h);
    clip.warp.sample_bpm.map(f32::to_bits).hash(&mut h);
    clip.warp.anchor_frame.hash(&mut h);
    markers_key(&clip.warp.markers).hash(&mut h);
    project_bpm.to_bits().hash(&mut h);
    staged_rev.hash(&mut h);
    skip_edit_id.hash(&mut h);
    slice_ptrs.hash(&mut h);
    h.finish()
}

impl App {
    pub(crate) fn invalidate_clip_rendered(&mut self, id: AudioClipId) {
        self.audio_clips.eval_worker.cancel(id);
        if let Some(old) = self.audio_clips.rendered.remove(&id) {
            eseqlisp::audio::sample::SampleBuffer::unregister(&old.waveform_key);
        }
        self.audio_clips.edit_cache.invalidate(id);
        self.audio_clips.view_revision += 1;
    }

    /// Persist interleaved stereo PCM to the content-addressed sample store
    /// (or the test audio store override when configured), making it
    /// immediately resident in `self.audio_clips.pcm` with zero decode latency.
    /// When `derivation_method` is `Some`, records it as a first-class derived
    /// sample (`slice` / `resample`) so it appears under its dedicated browser
    /// category rather than flooding the main sample Library.
    pub(crate) fn store_clip_pcm(
        &mut self,
        samples: Vec<f32>,
        sample_rate: u32,
        title: &str,
        tags: &[String],
        derivation_method: Option<&str>,
        parent_source: Option<&str>,
    ) -> Result<String, String> {
        if samples.len() < 2 || sample_rate == 0 {
            return Err("empty audio buffer".into());
        }
        let source_ref = if self.audio_tracks.has_store_dir_override() {
            let wav = encode_stereo_f32_wav(&samples, sample_rate)?;
            let dir = self.audio_tracks.store_dir();
            let file = crate::audio_input::store_audio_bytes(&dir, &wav)?;
            dir.join(file).display().to_string()
        } else {
            let paths = crate::app_paths::app_paths();
            let mut db = crate::sample_db::SampleDb::open(&paths.sample_db_path())
                .map_err(|e| format!("open sample library: {e}"))?;
            let stored = if let Some(method) = derivation_method {
                let parent_hash = parent_source.and_then(|src| {
                    let resolved = super::clip_source_path(src);
                    crate::analysis::sample_path_hash(&resolved.to_string_lossy())
                });
                crate::sample_import::import_derived_pcm_sample(
                    samples.clone(),
                    sample_rate,
                    2,
                    title,
                    tags,
                    method,
                    parent_hash.as_deref(),
                    None,
                    &paths.samples_dir(),
                    &mut db,
                )?
            } else {
                crate::sample_import::import_pcm_sample(
                    samples.clone(),
                    sample_rate,
                    2,
                    title,
                    tags,
                    &paths.samples_dir(),
                    &mut db,
                )?
            };
            format!("samples/{}.wav", stored.hash)
        };
        let pcm = Arc::new(SourcePcm { samples: samples.into_boxed_slice(), sample_rate });
        let wf_key = super::clip_waveform_key(&source_ref);
        register_rendered_waveform(&wf_key, &pcm);
        let mono = super::super::audio_tracks::stereo_to_mono(&pcm.samples);
        if !self.audio_clips.analyses.contains_key(&source_ref) {
            self.audio_clips.to_analyze.push((source_ref.clone(), Arc::new(mono), sample_rate));
        }
        self.audio_clips.pcm.insert(source_ref.clone(), pcm);
        Ok(source_ref)
    }

    fn next_buffer_key(&mut self, prefix: &str) -> String {
        self.audio_clips.buffer_seq += 1;
        format!("{prefix}:{}", self.audio_clips.buffer_seq)
    }

    fn commit_audio_clip_edit_history(
        &mut self,
        track_id: TrackId,
        clip_id: AudioClipId,
        before: AudioClip,
        label: &str,
    ) {
        let Some(after) = self.audio_clips.store.get(track_id, clip_id).cloned() else {
            return;
        };
        if before == after {
            return;
        }
        crate::app::edit::finish_active_gesture(self);
        let patch = crate::app::history::AudioClipEditPatch {
            track_id,
            clip_id,
            before,
            after,
        };
        let bytes = patch.retained_bytes();
        self.history.commit(
            label,
            None,
            crate::app::history::EditPatch::AudioClipEdit(patch),
            bytes,
        );
    }

    /// Restore a session audio clip snapshot during unified `app.history`
    /// Undo/Redo replay, cleanly dropping any uncommitted staged Wet Stamp.
    pub(crate) fn restore_audio_clip_snapshot(
        &mut self,
        track_id: TrackId,
        clip_id: AudioClipId,
        snapshot: AudioClip,
    ) {
        if let Some(active) = self.audio_clips.active_stamp.take() {
            self.audio_clips.eval_worker.cancel_live_slice();
            self.audio_clips.eval_worker.cancel_live_slice();
            if active.owns_waveform_key {
                eseqlisp::audio::sample::SampleBuffer::unregister(&active.waveform_key);
            }
            self.audio_clips.staged_rev += 1;
        }
        self.audio_clips.store.edit(track_id, clip_id, |clip| {
            *clip = snapshot;
        });
        self.audio_clips.view_revision += 1;
        if let Some(track) = self.track_registry.index_of(track_id) {
            let _ = self.audio_clip_refresh_playing(track, clip_id);
        }
        self.sync_audio_clips();
    }

    /// Re-evaluate any edited or actively-staged clips whose inputs changed,
    /// registering updated `SampleBuffer`s and collecting post-edit onsets.
    ///
    /// In live interactive mode, heavy evaluation + waveform peak pyramid
    /// construction runs on [`ClipEvalWorker`] off the UI thread with
    /// latest-wins coalescing and mid-FFT cancellation so BPM/parameter drags
    /// stay smooth at 120 FPS.
    pub(crate) fn sync_rendered_clip_edits(&mut self, players: &[(usize, usize, TrackId)]) {
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
        let mut live_ids = std::collections::HashSet::new();

        // Collect pending work first to satisfy borrow checker cleanly.
        let clips: Vec<(TrackId, AudioClip)> = players
            .iter()
            .flat_map(|&(_, _, tid)| {
                self.audio_clips
                    .store
                    .clips(tid)
                    .iter()
                    .map(move |c| (tid, c.clone()))
            })
            .collect();

        for (_, clip) in &clips {
            live_ids.insert(clip.id);
        }

        // 1. Land any completed background renders first (non-blocking).
        let (completed_stacks, completed_slices) = self.audio_clips.eval_worker.drain_completed();
        for done in completed_slices {
            if let Some(active) = self.audio_clips.active_stamp.as_mut() {
                if active.stamp.clip == done.clip_id {
                    active.prepared = Some((done.key, done.samples, done.nominal_frames));
                    active.overlay_built_key = None;
                }
            }
        }
        for done in completed_stacks {
            let clip_still_active = clips.iter().any(|(_, c)| {
                c.id == done.clip_id
                    && (c.has_active_edits()
                        || self
                            .audio_clips
                            .active_stamp
                            .as_ref()
                            .is_some_and(|s| s.stamp.clip == c.id && !can_use_live_overlay(c, &s.stamp)))
            });
            let is_newer = self
                .audio_clips
                .rendered
                .get(&done.clip_id)
                .is_none_or(|r| done.seq > r.edit_rev);
            if !clip_still_active || !is_newer {
                eseqlisp::audio::sample::SampleBuffer::unregister(&done.wf_key);
                continue;
            }
            let prev_key = self
                .audio_clips
                .rendered
                .get(&done.clip_id)
                .map(|r| r.waveform_key.clone());
            let prev_onsets = self
                .audio_clips
                .rendered
                .get(&done.clip_id)
                .map(|r| Arc::clone(&r.onsets))
                .unwrap_or_else(|| Arc::from([]));
            if let Some(old_key) = prev_key {
                eseqlisp::audio::sample::SampleBuffer::unregister(&old_key);
            }
            let analyzing_key = if !done.was_staged {
                let key = format!("clip-edit-analysis:{}:{}", done.clip_id.0, done.seq);
                let mono = Arc::new(super::super::audio_tracks::stereo_to_mono(&done.pcm.samples));
                self.submit_audio_source_mono(&key, mono, done.pcm.sample_rate);
                Some(key)
            } else {
                None
            };
            self.audio_clips.rendered.insert(
                done.clip_id,
                RenderedClip {
                    eval_key: done.eval_key,
                    stack_hash: done.stack_hash,
                    edit_rev: done.seq,
                    pcm: done.pcm,
                    waveform_key: done.wf_key,
                    onsets: prev_onsets,
                    analyzing_key,
                },
            );
            self.audio_clips.view_revision += 1;
        }

        // 2. Submit or evaluate any clip whose inputs changed.
        for (_, clip) in clips {
            let active_for_clip = self
                .audio_clips
                .active_stamp
                .as_ref()
                .filter(|s| s.stamp.clip == clip.id);
            let (staged_for_clip, skip_edit_id) = match active_for_clip {
                Some(active) if can_use_live_overlay(&clip, &active.stamp) => {
                    (None, active.stamp.editing_id)
                }
                Some(active) => (Some(active.stamp.clone()), None),
                None => (None, None),
            };
            let has_active_committed = clip
                .edits
                .iter()
                .any(|e| !e.bypassed && skip_edit_id != Some(e.id));

            if !has_active_committed && staged_for_clip.is_none() {
                self.audio_clips.eval_worker.cancel(clip.id);
                if let Some(old) = self.audio_clips.rendered.remove(&clip.id) {
                    eseqlisp::audio::sample::SampleBuffer::unregister(&old.waveform_key);
                    self.audio_clips.edit_cache.invalidate(clip.id);
                    self.audio_clips.view_revision += 1;
                }
                continue;
            }

            let Some(base_pcm) = self.audio_clips.resident(&clip.source).cloned() else {
                continue;
            };
            // Wait until referenced slice sources are resident before finalizing.
            let slice_ptrs: Vec<usize> = clip
                .slice_sources()
                .filter_map(|s| self.audio_clips.resident(s).map(|p| Arc::as_ptr(p) as usize))
                .collect();

            let staged_rev = staged_for_clip.as_ref().map(|_| self.audio_clips.staged_rev);
            let eval_key = eval_state_hash(
                &base_pcm,
                &clip,
                project_bpm,
                staged_rev,
                skip_edit_id,
                &slice_ptrs,
            );

            let needs_eval = self
                .audio_clips
                .rendered
                .get(&clip.id)
                .is_none_or(|r| r.eval_key != eval_key);

            if needs_eval {
                let base_onsets: Arc<[u32]> = self
                    .audio_clips
                    .analyses
                    .get(&clip.source)
                    .map(|a| Arc::clone(&a.onsets))
                    .unwrap_or_else(|| Arc::from([]));
                let initial_bpm = clip.warp.effective_sample_bpm(project_bpm);
                let initial_anchor = clip.warp.anchor_frame as f64;
                let (prev_wf_key, prev_stack_hash) = match self.audio_clips.rendered.get(&clip.id) {
                    Some(r) => (Some(r.waveform_key.clone()), Some(r.stack_hash)),
                    None => (
                        Some(clip_waveform_key(&clip.source)),
                        Some(base_stack_hash(
                            &base_pcm,
                            &base_onsets,
                            initial_bpm,
                            initial_anchor,
                        )),
                    ),
                };

                if !self.audio_clips.eval_worker.synchronous {
                    if !self.audio_clips.eval_worker.is_submitted(clip.id, eval_key) {
                        let mut slices = HashMap::new();
                        for src in clip.slice_sources() {
                            if let Some(p) = self.audio_clips.pcm.get(src).cloned() {
                                let onsets = self
                                    .audio_clips
                                    .analyses
                                    .get(src)
                                    .map(|a| Arc::clone(&a.onsets))
                                    .unwrap_or_else(|| Arc::from([]));
                                slices.insert(src.to_string(), (p, onsets));
                            }
                        }
                        self.audio_clips.eval_worker.submit(
                            clip.id,
                            eval_key,
                            prev_wf_key,
                            prev_stack_hash,
                            skip_edit_id,
                            base_pcm,
                            base_onsets,
                            initial_bpm,
                            initial_anchor,
                            clip.edits.clone(),
                            staged_for_clip,
                            slices,
                        );
                    }
                    continue;
                }

                let pcm_map = &self.audio_clips.pcm;
                let analyses = &self.audio_clips.analyses;
                let eval = evaluate_clip_stack_cancellable(
                    clip.id,
                    &base_pcm,
                    &base_onsets,
                    initial_bpm,
                    initial_anchor,
                    &clip.edits,
                    staged_for_clip.as_ref(),
                    skip_edit_id,
                    prev_stack_hash,
                    &|s| {
                        pcm_map.get(s).cloned().map(|p| {
                            let onsets = analyses
                                .get(s)
                                .map(|a| Arc::clone(&a.onsets))
                                .unwrap_or_else(|| Arc::from([]));
                            (p, onsets)
                        })
                    },
                    &mut self.audio_clips.edit_cache,
                    &|| false,
                )
                .expect("synchronous clip stack eval cannot cancel");
                let prev_rev = self.audio_clips.rendered.get(&clip.id).map_or(0, |r| r.edit_rev);
                let prev_rendered_key = self
                    .audio_clips
                    .rendered
                    .get(&clip.id)
                    .map(|r| r.waveform_key.clone());
                let prev_onsets = self
                    .audio_clips
                    .rendered
                    .get(&clip.id)
                    .map(|r| Arc::clone(&r.onsets))
                    .unwrap_or_else(|| Arc::from([]));
                let next_rev = prev_rev + 1;
                let wf_key = format!("clip-edit:{}:{next_rev}", clip.id.0);
                register_or_patch_rendered_waveform(
                    prev_wf_key.as_deref(),
                    &wf_key,
                    &eval.pcm,
                    eval.dirty_range,
                );
                if let Some(old_key) = prev_rendered_key {
                    eseqlisp::audio::sample::SampleBuffer::unregister(&old_key);
                }

                // Queue fresh onset detection on committed edits (skip during live drag scrubbing).
                let analyzing_key = if staged_for_clip.is_none() {
                    let key = format!("clip-edit-analysis:{}:{next_rev}", clip.id.0);
                    let mono = Arc::new(super::super::audio_tracks::stereo_to_mono(&eval.pcm.samples));
                    self.submit_audio_source_mono(&key, mono, eval.pcm.sample_rate);
                    Some(key)
                } else {
                    None
                };

                self.audio_clips.rendered.insert(
                    clip.id,
                    RenderedClip {
                        eval_key,
                        stack_hash: eval.stack_hash,
                        edit_rev: next_rev,
                        pcm: eval.pcm,
                        waveform_key: wf_key,
                        onsets: prev_onsets,
                        analyzing_key,
                    },
                );
                self.audio_clips.view_revision += 1;
            } else if let Some(key) = self
                .audio_clips
                .rendered
                .get(&clip.id)
                .and_then(|r| r.analyzing_key.clone())
            {
                let entry = self.audio_source_analysis_entry(&key);
                match entry.as_deref() {
                    Some(AnalysisEntry::Ready(_)) => {
                        let onsets = self.audio_source_onsets(&key);
                        if let Some(r) = self.audio_clips.rendered.get_mut(&clip.id) {
                            r.onsets = onsets;
                            r.analyzing_key = None;
                        }
                        self.audio_clips.view_revision += 1;
                    }
                    Some(AnalysisEntry::Failed(_)) | None => {
                        if let Some(r) = self.audio_clips.rendered.get_mut(&clip.id) {
                            r.analyzing_key = None;
                        }
                    }
                    Some(AnalysisEntry::Pending) => {}
                }
            }
        }

        // Clean up rendered caches for deleted clips.
        let stale: Vec<AudioClipId> = self
            .audio_clips
            .rendered
            .keys()
            .copied()
            .filter(|id| !live_ids.contains(id))
            .collect();
        for id in stale {
            self.invalidate_clip_rendered(id);
        }
    }

    /// Synchronize the O(1) real-time [`SessionLiveOverlay`] for the active
    /// Edit Selection / Paste-Mix stamp.
    ///
    /// - Gain, Pan, Fade, and Position (`at`) reuse the cached prepared slice
    ///   (`Arc<[f32]>`) and update only lightweight overlay metadata (~1 µs,
    ///   0 bytes of PCM copied, 0 FFTs, 0 waveform rebuilds).
    /// - Pitch, BPM, Trim, Reverse, and Warp Mode prepare ONLY the tiny slice
    ///   on [`ClipEvalWorker`] off the UI thread (never touching the host
    ///   clip's full PCM buffer).
    pub(crate) fn sync_live_stamp_overlay(&mut self, players: &[(usize, usize, TrackId)]) {
        let Some((track_id, clip_id)) = self
            .audio_clips
            .active_stamp
            .as_ref()
            .map(|s| (s.stamp.track, s.stamp.clip))
        else {
            return;
        };
        if !players.iter().any(|&(_, _, tid)| tid == track_id) {
            return;
        }
        let Some(clip) = self.audio_clips.store.get(track_id, clip_id).cloned() else {
            return;
        };
        let use_overlay = self
            .audio_clips
            .active_stamp
            .as_ref()
            .is_some_and(|s| can_use_live_overlay(&clip, &s.stamp));
        if !use_overlay {
            if let Some(active) = self.audio_clips.active_stamp.as_mut() {
                if active.live_overlay.is_some() {
                    active.live_overlay = None;
                    active.overlay_built_key = None;
                    active.overlay_rev += 1;
                }
            }
            return;
        }
        let Some(canvas_pcm) = self.audio_clip_canvas_pcm(&clip) else {
            return;
        };
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
        let canvas_bpm = clip.warp.effective_sample_bpm(project_bpm);
        let canvas_anchor = clip.warp.anchor_frame as f64;
        let canvas_rate = canvas_pcm.sample_rate.max(1);
        let canvas_frames = canvas_pcm.frames();

        let (key, needs_prep, is_identity, stamp_clone) = {
            let Some(active) = self.audio_clips.active_stamp.as_ref() else {
                return;
            };
            let key = PreparedSliceKey::for_stamp(&active.stamp, canvas_rate, canvas_bpm, canvas_frames);
            let needs_prep = active.prepared.as_ref().is_none_or(|(k, _, _)| *k != key);
            let st = &active.stamp;
            let is_identity = st.warp_mode == SliceWarpMode::Off
                && st.transpose.abs() < 1e-6
                && !st.reversed
                && st.trim_start <= 1e-6
                && st.trim_end >= 1.0 - 1e-6
                && st.slice_pcm.sample_rate.max(1) == canvas_rate
                && st.slice_pcm.frames() <= canvas_frames;
            (key, needs_prep, is_identity, needs_prep.then(|| st.clone()))
        };

        if needs_prep {
            if let Some(stamp) = stamp_clone {
                if is_identity {
                    self.audio_clips.eval_worker.cancel_live_slice();
                    let samples: Arc<[f32]> = Arc::from(stamp.slice_pcm.samples.clone());
                    let nominal = stamp.slice_pcm.frames();
                    if let Some(active) = self.audio_clips.active_stamp.as_mut() {
                        active.prepared = Some((key, samples, nominal));
                        active.overlay_built_key = None;
                    }
                } else if self.audio_clips.eval_worker.synchronous {
                    if let Some((samples, nominal)) = prepare_live_overlay_slice(
                        &stamp,
                        canvas_rate,
                        canvas_bpm,
                        canvas_frames,
                        &mut self.audio_clips.edit_cache,
                        &|| false,
                    ) {
                        if let Some(active) = self.audio_clips.active_stamp.as_mut() {
                            active.prepared = Some((key, samples, nominal));
                            active.overlay_built_key = None;
                        }
                    }
                } else if !self.audio_clips.eval_worker.is_live_slice_submitted(key) {
                    self.audio_clips.eval_worker.submit_live_slice(
                        clip_id,
                        key,
                        stamp,
                        canvas_rate,
                        canvas_bpm,
                        canvas_frames,
                    );
                }
            }
        }

        let staged_rev = self.audio_clips.staged_rev;
        if let Some(active) = self.audio_clips.active_stamp.as_mut() {
            if let Some((_, ref samples, nominal_frames)) = active.prepared {
                let built_key = (
                    staged_rev,
                    Arc::as_ptr(&canvas_pcm) as usize,
                    samples.as_ptr() as usize,
                );
                if active.overlay_built_key != Some(built_key) {
                    let overlay = build_live_overlay(
                        &active.stamp,
                        Arc::clone(samples),
                        nominal_frames,
                        &canvas_pcm,
                        canvas_bpm,
                        canvas_anchor,
                    );
                    active.live_overlay = Some(Arc::new(overlay));
                    active.overlay_rev += 1;
                    active.overlay_built_key = Some(built_key);
                }
            }
        }
    }

    /// True when the active stamp on `clip_id` has a live overlay matching the
    /// current stamp parameters (used by async tests).
    #[cfg(test)]
    pub(crate) fn audio_clip_live_overlay_ready(&self, clip_id: AudioClipId) -> bool {
        self.audio_clips
            .active_stamp
            .as_ref()
            .is_some_and(|s| s.stamp.clip == clip_id && s.live_overlay.is_some())
    }

    /// Extract the audio heard in `[start_sec, end_sec)` of clip `id` on `track`
    /// (applying active top `clip.warp` if non-identity so copied/extracted
    /// slices match what the user hears!).
    fn extract_audible_slice(
        &self,
        track: usize,
        id: AudioClipId,
        start_sec: f64,
        end_sec: f64,
    ) -> Result<(SourcePcm, String), String> {
        let track_id = self.require_clip_track(track)?;
        let clip = self.clip_on(track_id, track, id)?.clone();
        let pcm = self
            .audio_clip_effective_pcm(&clip)
            .ok_or("clip audio is not loaded yet")?;
        let sr = pcm.sample_rate.max(1);
        let rate = f64::from(sr);
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));

        let (lo_sec, hi_sec) = (start_sec.min(end_sec).max(0.0), start_sec.max(end_sec));
        if !(hi_sec > lo_sec + 1e-4) {
            return Err("select a non-empty range".into());
        }
        let lo_frame = (lo_sec * rate).round() as u64;
        let hi_frame = ((hi_sec * rate).round() as u64).min(pcm.frames() as u64);
        if hi_frame <= lo_frame {
            return Err("selection is outside clip bounds".into());
        }

        let sliced = if !is_identity_warp(&clip.warp, project_bpm) {
            let onsets = self
                .audio_clip_effective_onsets(&clip)
                .map_or(&[][..], |(o, _)| o);
            render_warp_offline(&pcm, onsets, &clip.warp, project_bpm, lo_frame, hi_frame)
        } else {
            let s = lo_frame as usize;
            let e = hi_frame as usize;
            SourcePcm {
                samples: pcm.samples[s * 2..e * 2].to_vec().into_boxed_slice(),
                sample_rate: sr,
            }
        };
        let label = if clip.name.is_empty() { "slice".into() } else { clip.name.clone() };
        Ok((sliced, label))
    }

    fn replace_slice_clipboard(&mut self, next: SliceClipboard) {
        if let Some(prev) = self.audio_clips.slice_clipboard.take() {
            let in_use_by_stamp = self
                .audio_clips
                .active_stamp
                .as_mut()
                .filter(|active| active.waveform_key == prev.waveform_key)
                .map(|active| {
                    active.owns_waveform_key = true;
                })
                .is_some();
            if !in_use_by_stamp {
                eseqlisp::audio::sample::SampleBuffer::unregister(&prev.waveform_key);
            }
        }
        self.audio_clips.slice_clipboard = Some(next);
        self.audio_clips.view_revision += 1;
    }

    /// Copy `[start_sec, end_sec)` of session clip `id` into the Slice Clipboard.
    pub fn audio_clip_copy_slice(
        &mut self,
        track: usize,
        id: AudioClipId,
        start_sec: f64,
        end_sec: f64,
    ) -> Result<(f64, String), String> {
        let (sliced, label) = self.extract_audible_slice(track, id, start_sec, end_sec)?;
        let duration = sliced.frames() as f64 / f64::from(sliced.sample_rate.max(1));
        let wf_key = self.next_buffer_key("clip-slice");
        register_rendered_waveform(&wf_key, &sliced);
        self.replace_slice_clipboard(SliceClipboard {
            pcm: Arc::new(sliced),
            label: label.clone(),
            stored_ref: None,
            waveform_key: wf_key,
            gain_db: 0.0,
            pan: 0.0,
            transpose: 0.0,
            reversed: false,
            fade_in_ms: 3.0,
            fade_out_ms: 3.0,
            trim_start: 0.0,
            trim_end: 1.0,
            warp_mode: SliceWarpMode::Off,
            slice_bpm: None,
            onsets: Arc::from([]),
        });
        Ok((duration, label))
    }

    /// Copy the currently active Wet Stamp — preserving its live gain, pitch,
    /// reverse, fade, trim (`In`/`Len`), and per-slice warp edits — into the
    /// Slice Clipboard without committing or cancelling the active stamp.
    pub fn audio_clip_stamp_copy(&mut self) -> Result<(f64, String), String> {
        let stamp = self
            .audio_clips
            .active_stamp
            .as_ref()
            .ok_or("no active stamp")?
            .stamp
            .clone();
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
        let canvas_bpm = self
            .audio_clips
            .store
            .get(stamp.track, stamp.clip)
            .map_or(project_bpm, |c| c.warp.effective_sample_bpm(project_bpm));
        let duration = stamp.duration_seconds(canvas_bpm);
        let label = stamp.label.clone();
        let wf_key = self.next_buffer_key("clip-slice");
        register_rendered_waveform(&wf_key, &stamp.slice_pcm);
        self.replace_slice_clipboard(SliceClipboard {
            pcm: stamp.slice_pcm,
            label: label.clone(),
            stored_ref: stamp.slice_source,
            waveform_key: wf_key,
            gain_db: stamp.gain_db,
            pan: stamp.pan,
            transpose: stamp.transpose,
            reversed: stamp.reversed,
            fade_in_ms: stamp.fade_in_ms,
            fade_out_ms: stamp.fade_out_ms,
            trim_start: stamp.trim_start,
            trim_end: stamp.trim_end,
            warp_mode: stamp.warp_mode,
            slice_bpm: stamp.slice_bpm,
            onsets: stamp.slice_onsets,
        });
        Ok((duration, label))
    }

    pub fn audio_clip_has_slice_clipboard(&self) -> bool {
        self.audio_clips.slice_clipboard.is_some()
    }

    /// Extract `[start_sec, end_sec)` of session clip `id` into a fresh audio
    /// clip in the next empty slot below it on `track`.
    pub fn audio_clip_extract_selection(
        &mut self,
        track: usize,
        id: AudioClipId,
        start_sec: f64,
        end_sec: f64,
    ) -> Result<AudioClipId, String> {
        let track_id = self.require_clip_track(track)?;
        let source_clip = self.clip_on(track_id, track, id)?.clone();
        let (sliced, label) = self.extract_audible_slice(track, id, start_sec, end_sec)?;
        let new_name = format!("{label} slice");
        let source_ref = self.store_clip_pcm(
            sliced.samples.to_vec(),
            sliced.sample_rate,
            &new_name,
            &[],
            Some(crate::sample_db::SLICE_METHOD),
            Some(&source_clip.source),
        )?;
        let target_slot = self.next_empty_audio_slot(track_id, source_clip.slot);
        let new_id = self.audio_clip_create(track, &source_ref, &new_name, Some(target_slot), None)?;
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
        self.audio_clip_edit(track, new_id, |c| {
            c.warp.enabled = source_clip.warp.enabled;
            c.warp.sample_bpm = Some(project_bpm as f32);
            c.looping = true;
        })?;
        self.audio_clip_set_selection(Some((track_id, new_id)));
        Ok(new_id)
    }

    /// First unused slot row at or below `after_slot` (default starting at 0).
    pub(crate) fn next_empty_audio_slot(&self, track_id: TrackId, after_slot: Option<usize>) -> usize {
        let start = after_slot.map_or(0, |s| s + 1);
        let used: std::collections::HashSet<usize> = self
            .audio_clips
            .store
            .clips(track_id)
            .iter()
            .filter_map(|c| c.slot)
            .collect();
        (start..).find(|slot| !used.contains(slot)).unwrap_or(start)
    }

    /// Helper: fold non-identity `clip.warp` (remapping `[start_sec, end_sec)`
    /// into the post-fold timeline!) and return `(track_id, pre_fold_snapshot, range, folded)`.
    fn prepare_clip_for_range_op(
        &mut self,
        track: usize,
        id: AudioClipId,
        start_sec: f64,
        end_sec: f64,
    ) -> Result<(TrackId, AudioClip, EditRange, bool), String> {
        let track_id = self.require_clip_track(track)?;
        let clip_before = self.clip_on(track_id, track, id)?.clone();
        let pcm = self
            .audio_clip_effective_pcm(&clip_before)
            .ok_or("clip audio is not loaded yet")?;
        let sr = pcm.sample_rate.max(1);
        let rate = f64::from(sr);
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));

        let (lo_sec, hi_sec) = (start_sec.min(end_sec).max(0.0), start_sec.max(end_sec));
        if !(hi_sec > lo_sec + 1e-4) {
            return Err("select a non-empty range".into());
        }
        let mut lo_frame = (lo_sec * rate).round() as u64;
        let mut hi_frame = ((hi_sec * rate).round() as u64).min(pcm.frames() as u64);
        if hi_frame <= lo_frame {
            return Err("selection is outside clip bounds".into());
        }

        let mut folded = false;
        let (warped, canvas_bpm, anchor) = self
            .audio_clip_edit(track, id, |clip| {
                let (did_fold, _) = fold_warp_if_needed(clip, pcm.frames() as u64, sr, project_bpm, Some((lo_frame, hi_frame)));
                folded = did_fold;
                if did_fold {
                    if let Some(ClipEditOp::Warp { warp, render_bpm, crop_start_frame, .. }) =
                        clip.edits.last().map(|e| &e.op)
                    {
                        lo_frame = super::edits::remap_frame_after_warp(lo_frame, warp, sr, *render_bpm, *crop_start_frame);
                        hi_frame = super::edits::remap_frame_after_warp(hi_frame, warp, sr, *render_bpm, *crop_start_frame);
                    }
                }
                (clip.warp.enabled, clip.warp.effective_sample_bpm(project_bpm), clip.warp.anchor_frame as f64)
            })?;

        let range = EditRange {
            start: frame_to_edit_pos(lo_frame as f64, warped, sr, canvas_bpm, anchor),
            end: frame_to_edit_pos(hi_frame as f64, warped, sr, canvas_bpm, anchor),
        };
        Ok((track_id, clip_before, range, folded))
    }

    pub fn audio_clip_reverse_range(
        &mut self,
        track: usize,
        id: AudioClipId,
        start_sec: f64,
        end_sec: f64,
        edge: EdgeMode,
    ) -> Result<(), String> {
        let (track_id, before, range, folded) = self.prepare_clip_for_range_op(track, id, start_sec, end_sec)?;
        self.audio_clip_edit(track, id, |clip| {
            clip.push_edit(ClipEditOp::Reverse { range, edge, xfade_ms: 3.0 });
        })?;
        self.commit_audio_clip_edit_history(track_id, id, before, "Reverse clip range");
        self.finish_clip_edit(track, id, folded)
    }

    pub fn audio_clip_silence_range(
        &mut self,
        track: usize,
        id: AudioClipId,
        start_sec: f64,
        end_sec: f64,
        edge: EdgeMode,
    ) -> Result<(), String> {
        let (track_id, before, range, folded) = self.prepare_clip_for_range_op(track, id, start_sec, end_sec)?;
        self.audio_clip_edit(track, id, |clip| {
            clip.push_edit(ClipEditOp::Silence { range, edge, xfade_ms: 3.0 });
        })?;
        self.commit_audio_clip_edit_history(track_id, id, before, "Silence clip range");
        self.finish_clip_edit(track, id, folded)
    }

    pub fn audio_clip_gain_range(
        &mut self,
        track: usize,
        id: AudioClipId,
        start_sec: f64,
        end_sec: f64,
        gain_db: f32,
    ) -> Result<(), String> {
        self.audio_clip_gain_range_labeled(track, id, start_sec, end_sec, gain_db, "Adjust clip gain")
    }

    fn audio_clip_gain_range_labeled(
        &mut self,
        track: usize,
        id: AudioClipId,
        start_sec: f64,
        end_sec: f64,
        gain_db: f32,
        label: &str,
    ) -> Result<(), String> {
        let (track_id, before, range, folded) = self.prepare_clip_for_range_op(track, id, start_sec, end_sec)?;
        self.audio_clip_edit(track, id, |clip| {
            clip.push_edit(ClipEditOp::Gain { range, gain_db: gain_db.clamp(-48.0, 24.0), xfade_ms: 3.0 });
        })?;
        self.commit_audio_clip_edit_history(track_id, id, before, label);
        self.finish_clip_edit(track, id, folded)
    }

    pub fn audio_clip_normalize_range(
        &mut self,
        track: usize,
        id: AudioClipId,
        start_sec: f64,
        end_sec: f64,
    ) -> Result<f32, String> {
        let track_id = self.require_clip_track(track)?;
        let clip = self.clip_on(track_id, track, id)?.clone();
        let pcm = self
            .audio_clip_effective_pcm(&clip)
            .ok_or("clip audio is not loaded yet")?;
        let rate = f64::from(pcm.sample_rate.max(1));
        let s = (start_sec.min(end_sec).max(0.0) * rate).round() as usize;
        let e = ((start_sec.max(end_sec) * rate).round() as usize).min(pcm.frames());
        let peak = region_peak(&pcm, s, e);
        if peak < 1e-6 {
            return Err("selection is silent".into());
        }
        // Normalize to -0.5 dBFS cleanly.
        let target = 10f32.powf(-0.5 / 20.0);
        let gain_db = 20.0 * (target / peak).log10();
        self.audio_clip_gain_range_labeled(track, id, start_sec, end_sec, gain_db, "Normalize clip range")?;
        Ok(gain_db)
    }

    pub fn audio_clip_fade_range(
        &mut self,
        track: usize,
        id: AudioClipId,
        start_sec: f64,
        end_sec: f64,
        direction: FadeDirection,
    ) -> Result<(), String> {
        let (track_id, before, range, folded) = self.prepare_clip_for_range_op(track, id, start_sec, end_sec)?;
        self.audio_clip_edit(track, id, |clip| {
            clip.push_edit(ClipEditOp::Fade { range, direction, curve: 1.0 });
        })?;
        let label = match direction {
            FadeDirection::In => "Fade in clip range",
            FadeDirection::Out => "Fade out clip range",
        };
        self.commit_audio_clip_edit_history(track_id, id, before, label);
        self.finish_clip_edit(track, id, folded)
    }

    /// Duplicate a selected range `[start_sec, end_sec)` in place, or (when
    /// `range_sec` is `None`) double the active loop region (or entire clip if
    /// unlooped) so you can sculpt variations on the second half.
    pub fn audio_clip_duplicate_range(
        &mut self,
        track: usize,
        id: AudioClipId,
        range_sec: Option<(f64, f64)>,
        edge: EdgeMode,
    ) -> Result<(), String> {
        self.audio_clip_stamp_cancel();
        let track_id = self.require_clip_track(track)?;
        let clip_before = self.clip_on(track_id, track, id)?.clone();
        let pcm = self
            .audio_clip_effective_pcm(&clip_before)
            .ok_or("clip audio is not loaded yet")?;
        let sr = pcm.sample_rate.max(1);
        let rate = f64::from(sr);
        let total_frames = pcm.frames() as u64;
        if total_frames == 0 {
            return Err("clip audio is empty".into());
        }
        let (start_sec, end_sec) = match range_sec {
            Some((s, e)) => (s, e),
            None => {
                let lo = if clip_before.looping {
                    clip_before.loop_start.min(total_frames)
                } else {
                    0
                };
                let hi = if clip_before.looping && clip_before.loop_end > lo {
                    clip_before.loop_end.min(total_frames)
                } else {
                    total_frames
                };
                if hi <= lo {
                    (0.0, total_frames as f64 / rate)
                } else {
                    (lo as f64 / rate, hi as f64 / rate)
                }
            }
        };
        let (track_id, before, range, _) = self.prepare_clip_for_range_op(track, id, start_sec, end_sec)?;
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
        self.audio_clip_edit(track, id, |clip| {
            let canvas_bpm = clip.warp.effective_sample_bpm(project_bpm);
            let anchor = clip.warp.anchor_frame as f64;
            let lo = resolve_edit_pos(range.start, sr, canvas_bpm, anchor).round() as u64;
            let hi = resolve_edit_pos(range.end, sr, canvas_bpm, anchor).round() as u64;
            let span = hi.saturating_sub(lo);
            clip.push_edit(ClipEditOp::Duplicate { range, edge, xfade_ms: 3.0 });
            if span > 0 {
                if clip.loop_end > lo {
                    clip.loop_end = clip.loop_end.saturating_add(span);
                }
                if clip.loop_start >= hi {
                    clip.loop_start = clip.loop_start.saturating_add(span);
                }
                if clip.start_frame >= hi {
                    clip.start_frame = clip.start_frame.saturating_add(span);
                }
            }
        })?;
        let label = if range_sec.is_some() { "Duplicate selection" } else { "Duplicate clip" };
        self.commit_audio_clip_edit_history(track_id, id, before, label);
        self.finish_clip_edit(track, id, true)
    }

    /// Ensure the Slice Clipboard's PCM is persisted to the sample store and
    /// return `(slice_ref, label)`.
    fn persist_slice_clipboard(&mut self) -> Result<(String, String), String> {
        let clip = self
            .audio_clips
            .slice_clipboard
            .clone()
            .ok_or("nothing on slice clipboard (select a range and Copy first)")?;
        if let Some(stored) = clip.stored_ref {
            return Ok((stored, clip.label));
        }
        let title = format!("{} slice", clip.label);
        let stored = self.store_clip_pcm(
            clip.pcm.samples.to_vec(),
            clip.pcm.sample_rate,
            &title,
            &[],
            Some(crate::sample_db::SLICE_METHOD),
            None,
        )?;
        if let Some(cb) = self.audio_clips.slice_clipboard.as_mut() {
            cb.stored_ref = Some(stored.clone());
        }
        Ok((stored, clip.label))
    }

    pub fn audio_clip_paste_overwrite(
        &mut self,
        track: usize,
        id: AudioClipId,
        at_sec: f64,
    ) -> Result<f64, String> {
        let (slice_source, label) = self.persist_slice_clipboard()?;
        let clipboard = self
            .audio_clips
            .slice_clipboard
            .clone()
            .ok_or("nothing on slice clipboard (select a range and Copy first)")?;
        let track_id = self.require_clip_track(track)?;
        let clip_before = self.clip_on(track_id, track, id)?.clone();
        let pcm = self
            .audio_clip_effective_pcm(&clip_before)
            .ok_or("clip audio is not loaded yet")?;
        let sr = pcm.sample_rate.max(1);
        let rate = f64::from(sr);
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
        let mut at_frame = (at_sec.max(0.0) * rate).round() as u64;

        let mut folded = false;
        let (warped, canvas_bpm, anchor) = self.audio_clip_edit(track, id, |clip| {
            let (did_fold, _) = fold_warp_if_needed(clip, pcm.frames() as u64, sr, project_bpm, Some((at_frame, at_frame)));
            folded = did_fold;
            if did_fold {
                if let Some(ClipEditOp::Warp { warp, render_bpm, crop_start_frame, .. }) =
                    clip.edits.last().map(|e| &e.op)
                {
                    at_frame = super::edits::remap_frame_after_warp(at_frame, warp, sr, *render_bpm, *crop_start_frame);
                }
            }
            (clip.warp.enabled, clip.warp.effective_sample_bpm(project_bpm), clip.warp.anchor_frame as f64)
        })?;
        let at = frame_to_edit_pos(at_frame as f64, warped, sr, canvas_bpm, anchor);
        self.audio_clip_edit(track, id, |clip| {
            clip.push_edit(ClipEditOp::PasteOverwrite {
                at,
                slice_source,
                label,
                gain_db: clipboard.gain_db,
                pan: clipboard.pan,
                transpose: clipboard.transpose,
                reversed: clipboard.reversed,
                edge: EdgeMode::MicroFade,
                xfade_ms: clipboard.fade_in_ms,
                trim_start: clipboard.trim_start,
                trim_end: clipboard.trim_end,
                warp_mode: clipboard.warp_mode,
                slice_bpm: clipboard.slice_bpm,
            });
        })?;
        self.commit_audio_clip_edit_history(track_id, id, clip_before, "Paste Overwrite");
        self.finish_clip_edit(track, id, folded)?;
        let full_dur = effective_slice_duration_seconds(
            &clipboard.pcm,
            canvas_bpm,
            clipboard.warp_mode,
            clipboard.slice_bpm,
            clipboard.transpose,
        );
        let span_frac = f64::from((clipboard.trim_end - clipboard.trim_start).clamp(0.0, 1.0));
        let clip_dur = self
            .audio_clip_store()
            .get(track_id, id)
            .and_then(|c| self.audio_clip_effective_pcm(c))
            .map_or(f64::INFINITY, |p| p.frames() as f64 / f64::from(p.sample_rate.max(1)));
        let end_sec = (at_frame as f64 / rate + full_dur * span_frac).min(clip_dur);
        Ok(end_sec)
    }

    pub fn audio_clip_toggle_edit_bypass(
        &mut self,
        track: usize,
        id: AudioClipId,
        edit_id: u64,
    ) -> Result<(), String> {
        let track_id = self.require_clip_track(track)?;
        let before = self.clip_on(track_id, track, id)?.clone();
        let found = self.audio_clip_edit(track, id, |clip| {
            if let Some(edit) = clip.edits.iter_mut().find(|e| e.id == edit_id) {
                edit.bypassed = !edit.bypassed;
                true
            } else {
                false
            }
        })?;
        if !found {
            return Err(format!("no edit {edit_id} on clip {}", id.0));
        }
        self.commit_audio_clip_edit_history(track_id, id, before, "Toggle clip edit bypass");
        self.finish_clip_edit(track, id, false)
    }

    pub fn audio_clip_delete_edit(
        &mut self,
        track: usize,
        id: AudioClipId,
        edit_id: u64,
    ) -> Result<(), String> {
        let track_id = self.require_clip_track(track)?;
        let before = self.clip_on(track_id, track, id)?.clone();
        let removed = self.audio_clip_edit(track, id, |clip| {
            let n = clip.edits.len();
            clip.edits.retain(|e| e.id != edit_id);
            clip.edits.len() != n
        })?;
        if !removed {
            return Err(format!("no edit {edit_id} on clip {}", id.0));
        }
        self.commit_audio_clip_edit_history(track_id, id, before, "Delete clip edit");
        self.finish_clip_edit(track, id, false)
    }

    /// Tweak a historical `ClipEditOp::Warp` op's parameters in place,
    /// automatically re-evaluating every downstream edit on top of it.
    #[allow(clippy::too_many_arguments)]
    pub fn audio_clip_update_warp_edit(
        &mut self,
        track: usize,
        id: AudioClipId,
        edit_id: u64,
        mode: Option<WarpMode>,
        preserve: Option<i32>,
        fill: Option<i32>,
        decay: Option<f32>,
        sample_bpm: Option<f32>,
    ) -> Result<(), String> {
        let track_id = self.require_clip_track(track)?;
        let before = self.clip_on(track_id, track, id)?.clone();
        let updated = self.audio_clip_edit(track, id, |clip| {
            if let Some(ClipEditOp::Warp { warp, .. }) = clip.edits.iter_mut().find(|e| e.id == edit_id).map(|e| &mut e.op) {
                if let Some(m) = mode {
                    warp.mode = m;
                }
                if let Some(p) = preserve {
                    warp.preserve = p.clamp(0, crate::instruments::warp_grid::PRESERVE_TRANSIENTS);
                }
                if let Some(f) = fill {
                    warp.fill = f.clamp(0, crate::instruments::beats_warp::FILL_PINGPONG);
                }
                if let Some(d) = decay {
                    warp.decay = d.clamp(0.0, 1.0);
                }
                if let Some(bpm) = sample_bpm {
                    warp.sample_bpm = Some(bpm.clamp(20.0, 400.0));
                }
                true
            } else {
                false
            }
        })?;
        if !updated {
            return Err(format!("no warp edit {edit_id} on clip {}", id.0));
        }
        self.commit_audio_clip_edit_history(track_id, id, before, "Update warp edit");
        self.finish_clip_edit(track, id, false)
    }

    /// Undo via the unified `app.history` stack (unfolding any auto-folded
    /// `ClipEditOp::Warp` back into live `clip.warp` with all original markers).
    pub fn audio_clip_undo(&mut self) -> Result<bool, String> {
        match crate::app::edit::undo(self) {
            crate::app::history::HistoryReplay::Applied(_) => Ok(true),
            crate::app::history::HistoryReplay::Unavailable => Ok(false),
            crate::app::history::HistoryReplay::Failed(err) => Err(format!("{err:?}")),
        }
    }

    /// Redo via the unified `app.history` stack.
    pub fn audio_clip_redo(&mut self) -> Result<bool, String> {
        match crate::app::edit::redo(self) {
            crate::app::history::HistoryReplay::Applied(_) => Ok(true),
            crate::app::history::HistoryReplay::Unavailable => Ok(false),
            crate::app::history::HistoryReplay::Failed(err) => Err(format!("{err:?}")),
        }
    }

    fn finish_clip_edit(&mut self, track: usize, id: AudioClipId, folded: bool) -> Result<(), String> {
        self.audio_clips.view_revision += 1;
        self.sync_audio_clips();
        if folded {
            let _ = self.audio_clip_refresh_playing(track, id);
        }
        Ok(())
    }

    // ── Wet-Stamp Paste-Mix Staging ────────────────────────────────────────

    /// Enter live Wet-Stamp Paste-Mix staging on clip `id` of `track`.
    /// When `editing_id` is `Some(eid)`, re-opens an existing `PasteMix` /
    /// `PasteOverwrite` op from `clip.edits` in place!
    pub fn audio_clip_stamp_begin(
        &mut self,
        track: usize,
        id: AudioClipId,
        at_sec: f64,
        editing_id: Option<u64>,
        overwrite: bool,
    ) -> Result<(), String> {
        // Cancel any previous staging cleanly first.
        self.audio_clip_stamp_cancel();
        let track_id = self.require_clip_track(track)?;
        let clip_before = self.clip_on(track_id, track, id)?.clone();
        let pcm = self
            .audio_clip_effective_pcm(&clip_before)
            .ok_or("clip audio is not loaded yet")?;
        let sr = pcm.sample_rate.max(1);
        let rate = f64::from(sr);
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));

        if let Some(eid) = editing_id {
            let op = clip_before
                .edits
                .iter()
                .find(|e| e.id == eid)
                .map(|e| e.op.clone())
                .ok_or_else(|| format!("no edit {eid} on clip {}", id.0))?;
            let (at, slice_source, label, gain_db, pan, transpose, reversed, fade_in_ms, fade_out_ms, cut_range, trim_start, trim_end, warp_mode, slice_bpm, is_over) = match op {
                ClipEditOp::PasteMix {
                    at, slice_source, label, gain_db, pan, transpose, reversed, fade_in_ms, fade_out_ms, cut_range, cut_edge, trim_start, trim_end, warp_mode, slice_bpm,
                } => (
                    at,
                    slice_source,
                    label,
                    gain_db,
                    pan,
                    transpose,
                    reversed,
                    fade_in_ms,
                    fade_out_ms,
                    cut_range.map(|r| (r, cut_edge.unwrap_or(EdgeMode::MicroFade))),
                    trim_start,
                    trim_end,
                    warp_mode,
                    slice_bpm,
                    false,
                ),
                ClipEditOp::PasteOverwrite {
                    at, slice_source, label, gain_db, pan, transpose, reversed, xfade_ms, trim_start, trim_end, warp_mode, slice_bpm, ..
                } => (at, slice_source, label, gain_db, pan, transpose, reversed, xfade_ms, xfade_ms, None, trim_start, trim_end, warp_mode, slice_bpm, true),
                _ => return Err("edit is not a paste op".into()),
            };
            let slice_pcm = self
                .audio_clips
                .resident(&slice_source)
                .cloned()
                .ok_or("pasted slice audio is still loading")?;
            let slice_onsets = self
                .audio_clips
                .analyses
                .get(&slice_source)
                .map(|a| Arc::clone(&a.onsets))
                .unwrap_or_else(|| Arc::from([]));
            let wf_key = super::clip_waveform_key(&slice_source);
            self.audio_clips.active_stamp = Some(ActiveStampState {
                stamp: StagedStamp {
                    track: track_id,
                    clip: id,
                    editing_id: Some(eid),
                    overwrite: is_over,
                    at,
                    slice_pcm,
                    slice_source: Some(slice_source),
                    label,
                    gain_db,
                    pan,
                    transpose,
                    reversed,
                    fade_in_ms,
                    fade_out_ms,
                    cut_range,
                    trim_start,
                    trim_end,
                    warp_mode,
                    slice_bpm,
                    slice_onsets,
                },
                pre_fold_snapshot: Some(clip_before),
                waveform_key: wf_key,
                owns_waveform_key: false,
                prepared: None,
                live_overlay: None,
                overlay_rev: 0,
                overlay_built_key: None,
            });
            self.audio_clips.staged_rev += 1;
            self.audio_clips.view_revision += 1;
            self.sync_audio_clips();
            return Ok(());
        }

        let clipboard = self
            .audio_clips
            .slice_clipboard
            .clone()
            .ok_or("nothing on slice clipboard (select a range and Copy first)")?;

        let mut at_frame = (at_sec.max(0.0) * rate).round() as u64;
        let mut folded = false;
        let (warped, canvas_bpm, anchor) = self.audio_clip_edit(track, id, |clip| {
            let (did_fold, _) = fold_warp_if_needed(clip, pcm.frames() as u64, sr, project_bpm, Some((at_frame, at_frame)));
            folded = did_fold;
            if did_fold {
                if let Some(ClipEditOp::Warp { warp, render_bpm, crop_start_frame, .. }) =
                    clip.edits.last().map(|e| &e.op)
                {
                    at_frame = super::edits::remap_frame_after_warp(at_frame, warp, sr, *render_bpm, *crop_start_frame);
                }
            }
            (clip.warp.enabled, clip.warp.effective_sample_bpm(project_bpm), clip.warp.anchor_frame as f64)
        })?;
        let at = frame_to_edit_pos(at_frame as f64, warped, sr, canvas_bpm, anchor);
        self.audio_clips.active_stamp = Some(ActiveStampState {
            stamp: StagedStamp {
                track: track_id,
                clip: id,
                editing_id: None,
                overwrite,
                at,
                slice_pcm: clipboard.pcm,
                slice_source: clipboard.stored_ref,
                label: clipboard.label,
                gain_db: clipboard.gain_db,
                pan: clipboard.pan,
                transpose: clipboard.transpose,
                reversed: clipboard.reversed,
                fade_in_ms: clipboard.fade_in_ms,
                fade_out_ms: clipboard.fade_out_ms,
                cut_range: None,
                trim_start: clipboard.trim_start,
                trim_end: clipboard.trim_end,
                warp_mode: clipboard.warp_mode,
                slice_bpm: clipboard.slice_bpm,
                slice_onsets: clipboard.onsets,
            },
            pre_fold_snapshot: Some(clip_before),
            waveform_key: clipboard.waveform_key,
            owns_waveform_key: false,
            prepared: None,
            live_overlay: None,
            overlay_rev: 0,
            overlay_built_key: None,
        });
        self.audio_clips.staged_rev += 1;
        self.audio_clips.view_revision += 1;
        self.sync_audio_clips();
        if folded {
            let _ = self.audio_clip_refresh_playing(track, id);
        }
        Ok(())
    }

    /// Lift `[start_sec, end_sec)` from clip `id` into a live Wet Stamp:
    /// silences the original hole underneath and holds the lifted audio wet
    /// on top so the user can move, pitch, reverse, or gain-adjust it as one
    /// atomic non-destructive edit.
    pub fn audio_clip_lift_range(
        &mut self,
        track: usize,
        id: AudioClipId,
        start_sec: f64,
        end_sec: f64,
        edge: EdgeMode,
    ) -> Result<(), String> {
        self.audio_clip_stamp_cancel();
        let track_id = self.require_clip_track(track)?;
        let clip_before = self.clip_on(track_id, track, id)?.clone();
        let pcm = self
            .audio_clip_effective_pcm(&clip_before)
            .ok_or("clip audio is not loaded yet")?;
        let sr = pcm.sample_rate.max(1);
        let rate = f64::from(sr);
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));

        let (lo_sec, hi_sec) = (start_sec.min(end_sec).max(0.0), start_sec.max(end_sec));
        if !(hi_sec > lo_sec + 1e-4) {
            return Err("select a non-empty range".into());
        }
        let mut lo_frame = (lo_sec * rate).round() as u64;
        let mut hi_frame = ((hi_sec * rate).round() as u64).min(pcm.frames() as u64);
        if hi_frame <= lo_frame {
            return Err("selection is outside clip bounds".into());
        }

        let (sliced, label) = self.extract_audible_slice(track, id, lo_sec, hi_sec)?;
        let slice_pcm = Arc::new(sliced);
        let wf_key = self.next_buffer_key("clip-lift");
        register_rendered_waveform(&wf_key, &slice_pcm);

        let mut folded = false;
        let (warped, canvas_bpm, anchor) = self.audio_clip_edit(track, id, |clip| {
            let (did_fold, _) = fold_warp_if_needed(clip, pcm.frames() as u64, sr, project_bpm, Some((lo_frame, hi_frame)));
            folded = did_fold;
            if did_fold {
                if let Some(ClipEditOp::Warp { warp, render_bpm, crop_start_frame, .. }) =
                    clip.edits.last().map(|e| &e.op)
                {
                    lo_frame = super::edits::remap_frame_after_warp(lo_frame, warp, sr, *render_bpm, *crop_start_frame);
                    hi_frame = super::edits::remap_frame_after_warp(hi_frame, warp, sr, *render_bpm, *crop_start_frame);
                }
            }
            (clip.warp.enabled, clip.warp.effective_sample_bpm(project_bpm), clip.warp.anchor_frame as f64)
        })?;
        let cut_range = EditRange {
            start: frame_to_edit_pos(lo_frame as f64, warped, sr, canvas_bpm, anchor),
            end: frame_to_edit_pos(hi_frame as f64, warped, sr, canvas_bpm, anchor),
        };
        self.audio_clips.active_stamp = Some(ActiveStampState {
            stamp: StagedStamp {
                track: track_id,
                clip: id,
                editing_id: None,
                overwrite: false,
                at: cut_range.start,
                slice_pcm,
                slice_source: None,
                label,
                gain_db: 0.0,
                pan: 0.0,
                transpose: 0.0,
                reversed: false,
                fade_in_ms: 3.0,
                fade_out_ms: 3.0,
                cut_range: Some((cut_range, edge)),
                trim_start: 0.0,
                trim_end: 1.0,
                warp_mode: SliceWarpMode::Off,
                slice_bpm: Some(canvas_bpm as f32),
                slice_onsets: Arc::from([]),
            },
            pre_fold_snapshot: Some(clip_before),
            waveform_key: wf_key,
            owns_waveform_key: true,
            prepared: None,
            live_overlay: None,
            overlay_rev: 0,
            overlay_built_key: None,
        });
        self.audio_clips.staged_rev += 1;
        self.audio_clips.view_revision += 1;
        self.sync_audio_clips();
        if folded {
            let _ = self.audio_clip_refresh_playing(track, id);
        }
        Ok(())
    }

    /// Stage a sample file dragged from the browser onto the waveform directly
    /// as a live Wet-Stamp Paste-Mix at `at_sec`.
    pub fn audio_clip_stamp_from_file(
        &mut self,
        track: usize,
        id: AudioClipId,
        source_path: &str,
        label: &str,
        at_sec: f64,
    ) -> Result<(), String> {
        self.audio_clip_stamp_cancel();
        let track_id = self.require_clip_track(track)?;
        let clip_before = self.clip_on(track_id, track, id)?.clone();
        let pcm = self
            .audio_clip_effective_pcm(&clip_before)
            .ok_or("clip audio is not loaded yet")?;
        let sr = pcm.sample_rate.max(1);
        let rate = f64::from(sr);
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));

        let resolved = super::clip_source_path(source_path);
        let decoded = crate::instruments::sample_core::decode_stereo(&resolved)?;
        if decoded.samples.len() < 2 {
            return Err("dropped sample is empty".into());
        }
        let slice_pcm = Arc::new(SourcePcm {
            samples: decoded.samples.into_boxed_slice(),
            sample_rate: decoded.sample_rate.max(1),
        });
        let wf_key = self.next_buffer_key("clip-drop");
        register_rendered_waveform(&wf_key, &slice_pcm);

        let clean_label = if label.trim().is_empty() {
            resolved
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("sample")
                .to_string()
        } else {
            label.trim().to_string()
        };

        // If the dropped sample already lives in the content-addressed sample
        // store (`samples/<hash>.wav`), reference it directly so committing a
        // trimmed slice of a long song writes zero duplicate files and keeps
        // the full source available for later re-slipping.
        let trimmed_source = source_path.trim();
        let slice_source = if trimmed_source.starts_with("samples/") {
            self.audio_clips
                .pcm
                .entry(trimmed_source.to_string())
                .or_insert_with(|| Arc::clone(&slice_pcm));
            Some(trimmed_source.to_string())
        } else {
            None
        };

        let mut at_frame = (at_sec.max(0.0) * rate).round() as u64;
        let mut folded = false;
        let (warped, canvas_bpm, anchor, clip_limit_sec) = self.audio_clip_edit(track, id, |clip| {
            let (did_fold, _) = fold_warp_if_needed(clip, pcm.frames() as u64, sr, project_bpm, Some((at_frame, at_frame)));
            folded = did_fold;
            let mut post_frames = pcm.frames() as u64;
            if did_fold {
                if let Some(ClipEditOp::Warp { warp, render_bpm, crop_start_frame, .. }) =
                    clip.edits.last().map(|e| &e.op)
                {
                    at_frame = super::edits::remap_frame_after_warp(at_frame, warp, sr, *render_bpm, *crop_start_frame);
                    post_frames = super::edits::remap_frame_after_warp(post_frames, warp, sr, *render_bpm, *crop_start_frame);
                }
            }
            let end_frame = if clip.loop_end > at_frame {
                clip.loop_end
            } else {
                post_frames
            };
            (
                clip.warp.enabled,
                clip.warp.effective_sample_bpm(project_bpm),
                clip.warp.anchor_frame as f64,
                end_frame as f64 / rate,
            )
        })?;
        let at = frame_to_edit_pos(at_frame as f64, warped, sr, canvas_bpm, anchor);
        let at_post_sec = at_frame as f64 / rate;
        let raw_dur = slice_pcm.frames() as f64 / f64::from(slice_pcm.sample_rate.max(1));

        // Classify the dropped sample as a one-shot vs rhythmic loop using
        // cached analysis or a fast capped-length analysis pass (<= 30 s) so
        // one-shots land unwarped (1:1) while loops auto-seed Beats + Slice BPM.
        let (slice_onsets, guessed_bpm, is_one_shot): (Arc<[u32]>, Option<f32>, bool) =
            if let Some(existing) = slice_source.as_deref().and_then(|s| self.audio_clips.analyses.get(s)) {
                (Arc::clone(&existing.onsets), existing.bpm, existing.is_one_shot)
            } else {
                let slice_sr = slice_pcm.sample_rate.max(1);
                let max_frames = (slice_sr as usize).saturating_mul(30);
                let slice_samples = &slice_pcm.samples[..(slice_pcm.frames().min(max_frames) * 2)];
                let mono = super::super::audio_tracks::stereo_to_mono(slice_samples);
                let (onsets, detected_bpm) = match crate::analysis::analyze(&mono, slice_sr, 0) {
                    Ok(res) => (Arc::<[u32]>::from(res.onsets_frames), res.bpm),
                    Err(_) => (Arc::from([]), 0.0),
                };
                let one_shot = super::looks_like_one_shot(raw_dur, onsets.len(), detected_bpm);
                let bpm = super::clip_tempo_guess(raw_dur, detected_bpm);
                if let Some(ref src) = slice_source {
                    self.audio_clips.analyses.insert(
                        src.clone(),
                        super::ClipAnalysis {
                            onsets: Arc::clone(&onsets),
                            sample_rate: slice_sr,
                            bpm,
                            is_one_shot: one_shot,
                        },
                    );
                }
                (onsets, bpm, one_shot)
            };

        let (initial_warp_mode, initial_slice_bpm) = if is_one_shot {
            (SliceWarpMode::Off, Some(canvas_bpm as f32))
        } else if let Some(bpm) = guessed_bpm {
            (SliceWarpMode::Beats, Some(bpm))
        } else {
            (SliceWarpMode::Off, Some(canvas_bpm as f32))
        };

        let full_dur = effective_slice_duration_seconds(
            &slice_pcm,
            canvas_bpm,
            initial_warp_mode,
            initial_slice_bpm,
            0.0,
        );
        let initial_trim_end = if full_dur > 1e-4 && at_post_sec + full_dur > clip_limit_sec && clip_limit_sec > at_post_sec + 0.02 {
            ((clip_limit_sec - at_post_sec) / full_dur).clamp(0.005, 1.0) as f32
        } else {
            1.0
        };
        self.audio_clips.active_stamp = Some(ActiveStampState {
            stamp: StagedStamp {
                track: track_id,
                clip: id,
                editing_id: None,
                overwrite: false,
                at,
                slice_pcm,
                slice_source,
                label: clean_label,
                gain_db: 0.0,
                pan: 0.0,
                transpose: 0.0,
                reversed: false,
                fade_in_ms: 3.0,
                fade_out_ms: 3.0,
                cut_range: None,
                trim_start: 0.0,
                trim_end: initial_trim_end,
                warp_mode: initial_warp_mode,
                slice_bpm: initial_slice_bpm,
                slice_onsets,
            },
            pre_fold_snapshot: Some(clip_before),
            waveform_key: wf_key,
            owns_waveform_key: true,
            prepared: None,
            live_overlay: None,
            overlay_rev: 0,
            overlay_built_key: None,
        });
        self.audio_clips.staged_rev += 1;
        self.audio_clips.view_revision += 1;
        self.sync_audio_clips();
        if folded {
            let _ = self.audio_clip_refresh_playing(track, id);
        }
        Ok(())
    }

    /// Update the live Wet-Stamp Paste-Mix parameters (re-evaluates in < 1 ms
    /// via prefix cache and swaps live playback audio).
    pub fn audio_clip_stamp_update(
        &mut self,
        at_sec: Option<f64>,
        gain_db: Option<f32>,
        transpose: Option<f32>,
        reversed: Option<bool>,
        fade_ms: Option<f32>,
    ) -> Result<(), String> {
        self.audio_clip_stamp_apply(StampUpdate {
            at_sec,
            gain_db,
            transpose,
            reversed,
            fade_ms,
            ..Default::default()
        })
    }

    /// Apply a partial [`StampUpdate`] to the active Edit Selection / Paste-Mix
    /// stage (gain, pan, pitch, reverse, fade, edge trim, and `In`/`Len`).
    pub fn audio_clip_stamp_apply(&mut self, update: StampUpdate) -> Result<(), String> {
        let Some((track_id, clip_id)) = self
            .audio_clips
            .active_stamp
            .as_ref()
            .map(|s| (s.stamp.track, s.stamp.clip))
        else {
            return Err("no active stamp".into());
        };
        let clip = self
            .audio_clips
            .store
            .get(track_id, clip_id)
            .cloned()
            .ok_or("stamped clip no longer exists")?;
        let sr = self
            .audio_clip_effective_info(&clip)
            .map_or(48_000, |(rate, _)| rate.max(1));
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
        let canvas_bpm = clip.warp.effective_sample_bpm(project_bpm);
        let anchor = clip.warp.anchor_frame as f64;

        let Some(active) = self.audio_clips.active_stamp.as_mut() else {
            return Ok(());
        };
        if let Some(sec) = update.at_sec {
            let frame = (sec.max(0.0) * f64::from(sr)).round();
            active.stamp.at = frame_to_edit_pos(frame, clip.warp.enabled, sr, canvas_bpm, anchor);
        }
        if let Some(g) = update.gain_db {
            active.stamp.gain_db = g.clamp(-36.0, 12.0);
        }
        if let Some(p) = update.pan {
            active.stamp.pan = p.clamp(-1.0, 1.0);
        }
        if let Some(t) = update.transpose {
            active.stamp.transpose = t.clamp(-24.0, 24.0);
        }
        if let Some(r) = update.reversed {
            active.stamp.reversed = r;
        }
        if let Some(f) = update.fade_ms {
            let clamped = f.clamp(0.0, 50.0);
            active.stamp.fade_in_ms = clamped;
            active.stamp.fade_out_ms = clamped;
        }
        if let Some(mode) = update.warp_mode {
            active.stamp.warp_mode = mode;
            if !mode.is_off() && active.stamp.slice_bpm.is_none() {
                active.stamp.slice_bpm = Some(canvas_bpm as f32);
            }
        }
        if let Some(bpm) = update.slice_bpm {
            active.stamp.slice_bpm = Some(bpm.clamp(20.0, 400.0));
        }
        let full_dur = active.stamp.full_duration_seconds(canvas_bpm).max(1e-4);
        let min_dur = (0.01f64).min(full_dur * 0.5);
        let min_frac = (min_dur / full_dur).clamp(1e-4, 0.5);
        if let Some(new_end_sec) = update.trim_end_sec {
            let start_sec = resolve_edit_pos(active.stamp.at, sr, canvas_bpm, anchor) / f64::from(sr);
            let t0 = f64::from(active.stamp.trim_start);
            let t1 = (t0 + (new_end_sec - start_sec) / full_dur).clamp(t0 + min_frac, 1.0);
            active.stamp.trim_end = t1 as f32;
        }
        if let Some(new_start_sec) = update.trim_start_sec {
            let old_start_sec = resolve_edit_pos(active.stamp.at, sr, canvas_bpm, anchor) / f64::from(sr);
            let t1 = f64::from(active.stamp.trim_end);
            let end_sec = old_start_sec + active.stamp.duration_seconds(canvas_bpm);
            let min_start = (end_sec - t1 * full_dur).max(0.0);
            let max_start = (end_sec - min_dur).max(min_start);
            let clamped_start = new_start_sec.clamp(min_start, max_start);
            let t0 = (t1 - (end_sec - clamped_start) / full_dur).clamp(0.0, t1 - min_frac);
            active.stamp.trim_start = t0 as f32;
            let frame = (clamped_start * f64::from(sr)).round();
            active.stamp.at = frame_to_edit_pos(frame, clip.warp.enabled, sr, canvas_bpm, anchor);
        }
        if let Some(in_sec) = update.slip_in_sec {
            let cur_span = (f64::from(active.stamp.trim_end) - f64::from(active.stamp.trim_start)).clamp(min_frac, 1.0);
            let max_t0 = (1.0 - cur_span).max(0.0);
            let t0 = (in_sec / full_dur).clamp(0.0, max_t0);
            active.stamp.trim_start = t0 as f32;
            active.stamp.trim_end = (t0 + cur_span).clamp(t0 + min_frac, 1.0) as f32;
        }
        if let Some(len_sec) = update.length_sec {
            let t0 = f64::from(active.stamp.trim_start);
            let t1 = (t0 + len_sec / full_dur).clamp(t0 + min_frac, 1.0);
            active.stamp.trim_end = t1 as f32;
        }
        self.audio_clips.staged_rev += 1;
        self.audio_clips.view_revision += 1;
        self.sync_audio_clips();
        Ok(())
    }

    /// Commit the active Wet-Stamp Paste-Mix into `clip.edits`, persisting its
    /// slice snapshot to the content-addressed sample store. Returns
    /// `Some((clip_id, end_sec))` so the UI can advance the paste cursor to the
    /// end of the stamped region for rapid consecutive pasting.
    pub fn audio_clip_stamp_commit(&mut self) -> Result<Option<(AudioClipId, f64)>, String> {
        let stamp_end = self.audio_clips.active_stamp.as_ref().and_then(|active| {
            let clip = self.audio_clips.store.get(active.stamp.track, active.stamp.clip)?;
            let view = self.audio_clip_stamp_view(clip)?;
            let clip_dur = self
                .audio_clip_effective_info(clip)
                .map_or(f64::INFINITY, |(sr, frames)| frames as f64 / f64::from(sr.max(1)));
            Some((active.stamp.clip, view.end.min(clip_dur)))
        });
        let Some(active) = self.audio_clips.active_stamp.take() else {
            return Ok(None);
        };
        self.audio_clips.eval_worker.cancel_live_slice();
        let track_id = active.stamp.track;
        let clip_id = active.stamp.clip;
        let source_ref = match active.stamp.slice_source.clone() {
            Some(existing) => existing,
            None => {
                let title = format!("{} slice", active.stamp.label);
                let parent_source = self
                    .audio_clips
                    .store
                    .get(track_id, clip_id)
                    .map(|c| c.source.clone());
                let stored = self.store_clip_pcm(
                    active.stamp.slice_pcm.samples.to_vec(),
                    active.stamp.slice_pcm.sample_rate,
                    &title,
                    &[],
                    Some(crate::sample_db::SLICE_METHOD),
                    parent_source.as_deref(),
                )?;
                if let Some(cb) = self.audio_clips.slice_clipboard.as_mut() {
                    if cb.stored_ref.is_none()
                        && (cb.waveform_key == active.waveform_key || Arc::ptr_eq(&cb.pcm, &active.stamp.slice_pcm))
                    {
                        cb.stored_ref = Some(stored.clone());
                    }
                }
                stored
            }
        };
        let is_lift = active.stamp.cut_range.is_some();
        let is_overwrite = active.stamp.overwrite;
        let op = active.stamp.as_op(source_ref);
        let editing_id = active.stamp.editing_id;
        self.audio_clips.store.edit(track_id, clip_id, |clip| {
            if let Some(eid) = editing_id {
                if let Some(existing) = clip.edits.iter_mut().find(|e| e.id == eid) {
                    existing.op = op;
                    existing.bypassed = false;
                }
            } else {
                clip.push_edit(op);
            }
        });
        if let Some(pre) = active.pre_fold_snapshot {
            let label = if is_lift {
                "Edit clip selection"
            } else if is_overwrite {
                "Paste Overwrite"
            } else {
                "Paste Mix"
            };
            self.commit_audio_clip_edit_history(track_id, clip_id, pre, label);
        }
        if active.owns_waveform_key {
            eseqlisp::audio::sample::SampleBuffer::unregister(&active.waveform_key);
        }
        self.audio_clips.staged_rev += 1;
        self.audio_clips.view_revision += 1;
        self.sync_audio_clips();
        Ok(stamp_end)
    }

    /// Cancel the active Wet-Stamp Paste-Mix, restoring any auto-folded Warp
    /// cleanly as if staging never happened.
    pub fn audio_clip_stamp_cancel(&mut self) {
        let Some(active) = self.audio_clips.active_stamp.take() else {
            return;
        };
        self.audio_clips.eval_worker.cancel_live_slice();
        if active.owns_waveform_key {
            eseqlisp::audio::sample::SampleBuffer::unregister(&active.waveform_key);
        }
        let track_id = active.stamp.track;
        let clip_id = active.stamp.clip;
        if let Some(pre) = active.pre_fold_snapshot {
            self.audio_clips.store.edit(track_id, clip_id, |clip| {
                *clip = pre;
            });
            if let Some(track) = self.track_registry.index_of(track_id) {
                let _ = self.audio_clip_refresh_playing(track, clip_id);
            }
        }
        self.audio_clips.staged_rev += 1;
        self.audio_clips.view_revision += 1;
        self.sync_audio_clips();
    }

    /// Split the active Wet-Stamp Paste-Mix or Edit Selection onto a newly
    /// spawned audio track containing ONLY the stamped slice rendered with its
    /// exact gain/pan/pitch/reverse/fade/trim/warp settings at the exact loop
    /// phase of the source clip.
    ///
    /// - For a Paste Mix, the source clip is restored cleanly (without the
    ///   stamp).
    /// - For an Edit Selection (Lift), the lifted range is silenced on the
    ///   source clip so `source + new_track` sums to the exact committed sound.
    /// - When the source clip is currently playing, the new track's clip starts
    ///   immediately in sample-exact phase lock without stopping transport.
    pub fn audio_clip_stamp_to_new_track(&mut self) -> Result<StampToTrackResult, String> {
        let (
            source_track_id,
            source_track,
            source_clip_id,
            clip_now,
            sr,
            total_frames,
            project_bpm,
            canvas_bpm,
            anchor_frame,
        ) = {
            let active = self
                .audio_clips
                .active_stamp
                .as_ref()
                .ok_or("no active stamp")?;
            let source_track_id = active.stamp.track;
            let source_track = self
                .track_registry
                .index_of(source_track_id)
                .ok_or("source track no longer exists")?;
            let source_clip_id = active.stamp.clip;
            let clip_now = self
                .audio_clips
                .store
                .get(source_track_id, source_clip_id)
                .cloned()
                .ok_or("stamped clip no longer exists")?;
            let (sr, frames) = self
                .audio_clip_effective_info(&clip_now)
                .ok_or("clip audio is not loaded yet")?;
            let sr = sr.max(1);
            let total_frames = frames as u64;
            if total_frames == 0 {
                return Err("clip audio is empty".into());
            }
            let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
            let canvas_bpm = clip_now.warp.effective_sample_bpm(project_bpm);
            let anchor_frame = clip_now.warp.anchor_frame as f64;
            (
                source_track_id,
                source_track,
                source_clip_id,
                clip_now,
                sr,
                total_frames,
                project_bpm,
                canvas_bpm,
                anchor_frame,
            )
        };

        // Snapshot live playback and mixer state of the source track before mutating.
        let clock = self.state.audio_player_slots().clock.read();
        let source_status = self
            .graph
            .track_node_ids
            .get(source_track)
            .and_then(|n| n.audio_player)
            .map(|p| self.audio_players.session_status(p.slot))
            .unwrap_or_default();
        let source_launch = self.audio_clips.launches.get(&source_track_id).copied();
        let source_is_current = source_launch.is_some_and(|l| l.clip == source_clip_id.0);
        let source_sounding = clock.playing && source_status.playing_clip == source_clip_id.0;
        let source_armed = clock.playing
            && source_status.armed != 0
            && source_launch.is_some_and(|l| l.token == source_status.armed && l.clip == source_clip_id.0);
        let source_launch_options = self
            .audio_clips
            .launch_options
            .get(&source_track_id)
            .copied()
            .unwrap_or_default();
        let source_volume = self.state.pattern.track_params[source_track].get_volume();
        let source_pan = self.state.pattern.track_params[source_track].get_pan();
        let source_solo = self.state.pattern.track_params[source_track]
            .solo
            .load(Ordering::Relaxed);
        let source_group_id = self
            .groups
            .iter()
            .find(|g| g.rack.is_none() && g.members.contains(&source_track))
            .map(|g| g.id);

        // Active playback window of the source clip: looping clips only ever
        // play [loop_start, loop_end), unlooped clips play [start_frame, loop_end).
        let ls = clip_now.loop_start.min(total_frames.saturating_sub(1));
        let le = if clip_now.loop_end == 0 || clip_now.loop_end > total_frames {
            total_frames
        } else {
            clip_now.loop_end
        };
        let start = clip_now.start_frame.min(total_frames.saturating_sub(1));
        let (win_start, win_end) = if clip_now.looping {
            (ls, le.max(ls + 1).min(total_frames))
        } else {
            (start, le.max(start + 1).min(total_frames))
        };
        let win_len = win_end.saturating_sub(win_start).max(1) as usize;

        // Render ONLY the active stamp onto a silent canvas aligned with [win_start, win_end).
        let (samples, clip_name) = {
            let active = self
                .audio_clips
                .active_stamp
                .as_ref()
                .ok_or("no active stamp")?;
            let at_frame =
                resolve_edit_pos(active.stamp.at, sr, canvas_bpm, anchor_frame).round().max(0.0) as u64;
            let render_start = win_start.min(at_frame);
            let render_len = win_end.saturating_sub(render_start).max(1) as usize;
            let mut buf = vec![0.0f32; render_len * 2];
            let rel_at = (at_frame - render_start) as usize;
            let mut cache = ClipEditCache::default();
            let _ = super::edits::apply_paste_mix(
                &mut buf,
                sr,
                canvas_bpm,
                rel_at,
                &active.stamp.slice_pcm,
                &active.stamp.slice_onsets,
                active.stamp.warp_mode,
                active.stamp.slice_bpm,
                active.stamp.gain_db,
                active.stamp.pan,
                active.stamp.transpose,
                active.stamp.reversed,
                active.stamp.fade_in_ms,
                active.stamp.fade_out_ms,
                active.stamp.trim_start,
                active.stamp.trim_end,
                &mut cache,
                &|| false,
            );
            let crop_offset = (win_start - render_start) as usize * 2;
            let cropped = if crop_offset == 0 {
                buf
            } else {
                buf[crop_offset..crop_offset + win_len * 2].to_vec()
            };
            let raw_label = active.stamp.label.trim();
            let name = if raw_label.is_empty() {
                "Paste Mix".to_string()
            } else {
                raw_label.to_string()
            };
            (cropped, name)
        };

        // Store the isolated slice PCM so it is immediately resident (zero decode latency).
        let source_ref = self.store_clip_pcm(
            samples,
            sr,
            &clip_name,
            &[],
            Some(crate::sample_db::SLICE_METHOD),
            Some(&clip_now.source),
        )?;

        // Spawn the new audio track live without stopping transport.
        let mut new_track = self.add_audio_track()?;
        let new_track_id = self
            .track_registry
            .id_at(new_track)
            .ok_or("new audio track missing identity")?;
        self.normalize_track_name_authorship();
        self.tracks[new_track] = clip_name.clone();
        self.track_name_user_authored[new_track] = true;
        self.state.pattern.track_params[new_track].set_volume(source_volume);
        self.state.pattern.track_params[new_track].set_pan(source_pan);
        self.state.pattern.track_params[new_track]
            .solo
            .store(source_solo, Ordering::Relaxed);
        self.push_track_volume(new_track);
        self.push_track_pan(new_track);
        if let Some(gid) = source_group_id {
            if self.attach_track_to_group(new_track, gid, None).is_ok() {
                self.place_track_last_in_group(new_track, gid);
                if let Some(moved) = self.track_registry.index_of(new_track_id) {
                    new_track = moved;
                }
            }
        }
        self.commit_created_track(new_track, "Send paste mix to audio track")?;

        // Create the new track's clip in the same scene slot with matching
        // loop window, warp grid, gain, and transpose.
        let new_clip_id = self.audio_clip_create(
            new_track,
            &source_ref,
            &clip_name,
            clip_now.slot,
            None,
        )?;
        let new_start = clip_now
            .start_frame
            .saturating_sub(win_start)
            .min((win_len as u64).saturating_sub(1));
        let new_loop_start = clip_now
            .loop_start
            .saturating_sub(win_start)
            .min((win_len as u64).saturating_sub(1));
        let new_loop_end = win_len as u64;
        let mut new_warp = clip_now.warp.clone();
        if new_warp.enabled {
            let eff_bpm = new_warp.effective_sample_bpm(project_bpm).clamp(20.0, 400.0);
            new_warp.sample_bpm = Some(eff_bpm as f32);
            if new_warp.anchor_frame >= win_start {
                new_warp.anchor_frame -= win_start;
            } else {
                let bar_frames = (4.0 * 60.0 / eff_bpm * f64::from(sr)).max(1.0);
                new_warp.anchor_frame =
                    (new_warp.anchor_frame as f64 - win_start as f64).rem_euclid(bar_frames).round() as u64;
            }
            new_warp.markers = new_warp
                .markers
                .into_iter()
                .filter_map(|mut m| {
                    let shifted = m.frame - win_start as f64;
                    (shifted >= 0.0 && shifted <= win_len as f64).then(|| {
                        m.frame = shifted;
                        m
                    })
                })
                .collect();
        }
        self.audio_clip_edit(new_track, new_clip_id, |c| {
            c.start_frame = new_start;
            c.loop_start = new_loop_start;
            c.loop_end = new_loop_end;
            c.looping = clip_now.looping;
            c.warp = new_warp;
            c.gain_db = clip_now.gain_db;
            c.transpose = clip_now.transpose;
        })?;

        // Settle the source clip: consume the active stamp and either restore
        // the clean pre-stamp clip (Paste Mix) or keep only the cut (Edit Selection).
        if let Some(active) = self.audio_clips.active_stamp.take() {
            self.audio_clips.eval_worker.cancel_live_slice();
            if active.owns_waveform_key {
                eseqlisp::audio::sample::SampleBuffer::unregister(&active.waveform_key);
            }
            let editing_id = active.stamp.editing_id;
            let cut_range = active.stamp.cut_range;
            if let Some((range, edge)) = cut_range {
                let silence_op = ClipEditOp::Silence { range, edge, xfade_ms: 3.0 };
                self.audio_clips.store.edit(source_track_id, source_clip_id, |clip| {
                    if let Some(eid) = editing_id {
                        if let Some(existing) = clip.edits.iter_mut().find(|e| e.id == eid) {
                            existing.op = silence_op;
                            existing.bypassed = false;
                        }
                    } else {
                        clip.push_edit(silence_op);
                    }
                });
                if let Some(pre) = active.pre_fold_snapshot {
                    self.commit_audio_clip_edit_history(
                        source_track_id,
                        source_clip_id,
                        pre,
                        "Split selection to new track",
                    );
                }
            } else if let Some(eid) = editing_id {
                self.audio_clips.store.edit(source_track_id, source_clip_id, |clip| {
                    clip.edits.retain(|e| e.id != eid);
                });
                if let Some(pre) = active.pre_fold_snapshot {
                    self.commit_audio_clip_edit_history(
                        source_track_id,
                        source_clip_id,
                        pre,
                        "Move paste mix to new track",
                    );
                }
            } else if let Some(pre) = active.pre_fold_snapshot {
                self.audio_clips.store.edit(source_track_id, source_clip_id, |clip| {
                    *clip = pre;
                });
                if let Some(src_idx) = self.track_registry.index_of(source_track_id) {
                    let _ = self.audio_clip_refresh_playing(src_idx, source_clip_id);
                }
            }
        }

        // Launch the new track's clip in exact phase lock with the source track
        // so playback continues seamlessly without stopping transport.
        if source_sounding {
            self.audio_clip_launch(
                new_track,
                Some(new_clip_id),
                super::ClipLaunchOptions {
                    quantize: Some(crate::quantized_launch::LaunchQuantize::Off),
                    sync_anchor: Some((clock.play_serial, source_status.anchor_beat)),
                    ..super::ClipLaunchOptions::default()
                },
            )?;
        } else if source_armed {
            self.audio_clip_launch(
                new_track,
                Some(new_clip_id),
                super::ClipLaunchOptions {
                    token: 0,
                    legato: false,
                    sync_anchor: None,
                    ..source_launch_options
                },
            )?;
        } else if source_is_current {
            self.audio_clip_launch(
                new_track,
                Some(new_clip_id),
                super::ClipLaunchOptions::now(),
            )?;
        } else {
            self.audio_clip_set_selection(Some((new_track_id, new_clip_id)));
        }

        self.audio_clips.staged_rev += 1;
        self.audio_clips.view_revision += 1;
        self.sync_audio_clips();
        Ok(StampToTrackResult {
            new_track,
            new_clip_id,
            track_name: clip_name,
        })
    }

    /// View data for the active Wet-Stamp Paste-Mix overlay in Clip View
    /// (start/end in rendered source seconds, ghost buffer key, gain, pitch,
    /// reversed, fade_ms, label).
    pub fn audio_clip_stamp_view(&self, clip: &AudioClip) -> Option<StampViewInfo> {
        let active = self.audio_clips.active_stamp.as_ref()?;
        if active.stamp.clip != clip.id {
            return None;
        }
        let sr = self
            .audio_clip_effective_info(clip)
            .map_or(48_000, |(rate, _)| rate.max(1));
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
        let canvas_bpm = clip.warp.effective_sample_bpm(project_bpm);
        let anchor = clip.warp.anchor_frame as f64;
        let start_frame = resolve_edit_pos(active.stamp.at, sr, canvas_bpm, anchor);
        let start_sec = start_frame / f64::from(sr);
        let full_dur_sec = active.stamp.full_duration_seconds(canvas_bpm);
        let dur_sec = active.stamp.duration_seconds(canvas_bpm);
        let in_sec = f64::from(active.stamp.trim_start) * full_dur_sec;
        let slice_bpm = active.stamp.slice_bpm.unwrap_or(canvas_bpm as f32);
        let cut_secs = stamp_cut_range_seconds(&active.stamp, sr, canvas_bpm, anchor);
        let linear_gain = 10f32.powf(active.stamp.gain_db.clamp(-96.0, 36.0) / 20.0);
        let (pan_l, pan_r) = crate::effects::utility::pan_gains(active.stamp.pan);
        Some(StampViewInfo {
            start: start_sec,
            end: start_sec + dur_sec,
            buffer_key: active.waveform_key.clone(),
            gain_db: active.stamp.gain_db,
            gain_l: linear_gain * pan_l,
            gain_r: linear_gain * pan_r,
            pan: active.stamp.pan,
            transpose: active.stamp.transpose,
            reversed: active.stamp.reversed,
            fade_ms: active.stamp.fade_in_ms,
            label: active.stamp.label.clone(),
            is_lift: active.stamp.cut_range.is_some(),
            cut_start: cut_secs.map(|(lo, _)| lo),
            cut_end: cut_secs.map(|(_, hi)| hi),
            overwrite: active.stamp.overwrite,
            live_preview: can_use_live_overlay(clip, &active.stamp),
            trim_start: active.stamp.trim_start,
            trim_end: active.stamp.trim_end,
            in_sec,
            length_sec: dur_sec,
            full_dur_sec,
            warp_mode: active.stamp.warp_mode,
            slice_bpm,
        })
    }

    /// Approximate `[start_sec, end_sec)` footprint of `edit` on `clip` for
    /// hover highlighting in the `Edits` drawer.
    pub fn audio_clip_edit_span_seconds(&self, clip: &AudioClip, edit_id: u64) -> Option<(f64, f64)> {
        let edit = clip.edits.iter().find(|e| e.id == edit_id)?;
        let (sr, frames) = self.audio_clip_effective_info(clip)?;
        let sr = sr.max(1);
        let rate = f64::from(sr);
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
        let canvas_bpm = clip.warp.effective_sample_bpm(project_bpm);
        let anchor = clip.warp.anchor_frame as f64;
        let to_sec = |pos: EditPos| resolve_edit_pos(pos, sr, canvas_bpm, anchor) / rate;
        match &edit.op {
            ClipEditOp::Warp { .. } => Some((0.0, frames as f64 / rate)),
            ClipEditOp::Reverse { range, .. }
            | ClipEditOp::Silence { range, .. }
            | ClipEditOp::Gain { range, .. }
            | ClipEditOp::Fade { range, .. } => {
                let a = to_sec(range.start);
                let b = to_sec(range.end);
                Some((a.min(b), a.max(b)))
            }
            ClipEditOp::Duplicate { range, .. } => {
                let a = to_sec(range.start);
                let b = to_sec(range.end);
                let lo = a.min(b);
                let hi = a.max(b);
                let span = hi - lo;
                let total = frames as f64 / rate;
                Some((hi.min(total), (hi + span).min(total)))
            }
            ClipEditOp::PasteMix { at, slice_source, transpose, trim_start, trim_end, warp_mode, slice_bpm, .. }
            | ClipEditOp::PasteOverwrite { at, slice_source, transpose, trim_start, trim_end, warp_mode, slice_bpm, .. } => {
                let start = to_sec(*at);
                let span = (f64::from(*trim_end) - f64::from(*trim_start)).clamp(1e-4, 1.0);
                let dur = self
                    .audio_clips
                    .resident(slice_source)
                    .map(|p| {
                        effective_slice_duration_seconds(p, canvas_bpm, *warp_mode, *slice_bpm, *transpose) * span
                    })
                    .unwrap_or(0.25);
                Some((start, start + dur))
            }
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct StampUpdate {
    pub at_sec: Option<f64>,
    pub gain_db: Option<f32>,
    pub pan: Option<f32>,
    pub transpose: Option<f32>,
    pub reversed: Option<bool>,
    pub fade_ms: Option<f32>,
    pub trim_start_sec: Option<f64>,
    pub trim_end_sec: Option<f64>,
    pub slip_in_sec: Option<f64>,
    pub length_sec: Option<f64>,
    pub warp_mode: Option<SliceWarpMode>,
    pub slice_bpm: Option<f32>,
}

#[derive(Clone, Debug)]
pub struct StampToTrackResult {
    pub new_track: usize,
    pub new_clip_id: AudioClipId,
    pub track_name: String,
}

#[derive(Clone, Debug)]
pub struct StampViewInfo {
    pub start: f64,
    pub end: f64,
    pub buffer_key: String,
    pub gain_db: f32,
    pub gain_l: f32,
    pub gain_r: f32,
    pub pan: f32,
    pub transpose: f32,
    pub reversed: bool,
    pub fade_ms: f32,
    pub label: String,
    pub is_lift: bool,
    pub cut_start: Option<f64>,
    pub cut_end: Option<f64>,
    pub overwrite: bool,
    pub live_preview: bool,
    pub trim_start: f32,
    pub trim_end: f32,
    pub in_sec: f64,
    pub length_sec: f64,
    pub full_dur_sec: f64,
    pub warp_mode: SliceWarpMode,
    pub slice_bpm: f32,
}
