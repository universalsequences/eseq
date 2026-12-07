//! Session audio clip waveform sculpting, Slice Clipboard, Wet-Stamp Paste-Mix
//! staging, and atomic clip-edit Undo/Redo (`docs/audio-clip-sculpting-spec.md`).

use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::analysis::AnalysisEntry;
use crate::audio_track::SourcePcm;
use crate::instruments::warp_map::markers_key;
use crate::sequencer::{
    AudioClip, AudioClipId, ClipEditOp, EdgeMode, EditPos, EditRange, FadeDirection, TrackId, WarpMode,
};

use super::super::App;
use super::edits::{
    evaluate_clip_stack, fold_warp_if_needed, frame_to_edit_pos, is_identity_warp, region_peak,
    render_warp_offline, resolve_edit_pos, StagedStamp,
};
use super::{
    clip_channel_first_bucket, ActiveStampState, RenderedClip, SliceClipboard,
    CLIP_WAVEFORM_FIRST_BUCKET,
};

fn register_rendered_waveform(key: &str, pcm: &SourcePcm) {
    let path = PathBuf::from(key);
    let sample_rate = pcm.sample_rate.max(1);
    eseqlisp::audio::sample::SampleBuffer::unregister(key);
    let fine = clip_channel_first_bucket(pcm.frames());
    eseqlisp::audio::sample::SampleBuffer::register_coarse(
        &path,
        sample_rate,
        2,
        &pcm.samples,
        CLIP_WAVEFORM_FIRST_BUCKET,
    );
    eseqlisp::audio::sample::SampleBuffer::register_channels_from(
        &path,
        sample_rate,
        2,
        &pcm.samples,
        fine,
    );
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
    slice_ptrs.hash(&mut h);
    h.finish()
}

impl App {
    pub(crate) fn invalidate_clip_rendered(&mut self, id: AudioClipId) {
        if let Some(old) = self.audio_clips.rendered.remove(&id) {
            eseqlisp::audio::sample::SampleBuffer::unregister(&old.waveform_key);
        }
        self.audio_clips.edit_cache.invalidate(id);
        self.audio_clips.view_revision += 1;
    }

    /// Persist interleaved stereo PCM to the content-addressed sample store
    /// (or the test audio store override when configured), making it
    /// immediately resident in `self.audio_clips.pcm` with zero decode latency.
    pub(crate) fn store_clip_pcm(
        &mut self,
        samples: Vec<f32>,
        sample_rate: u32,
        title: &str,
        tags: &[String],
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
            let stored = crate::sample_import::import_pcm_sample(
                samples.clone(),
                sample_rate,
                2,
                title,
                tags,
                &paths.samples_dir(),
                &mut db,
            )?;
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

        for (_, clip) in clips {
            live_ids.insert(clip.id);
            let staged_for_clip = self
                .audio_clips
                .active_stamp
                .as_ref()
                .filter(|s| s.stamp.clip == clip.id)
                .map(|s| s.stamp.clone());

            if !clip.has_active_edits() && staged_for_clip.is_none() {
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
            let eval_key = eval_state_hash(&base_pcm, &clip, project_bpm, staged_rev, &slice_ptrs);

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
                let pcm_map = &self.audio_clips.pcm;
                let rendered_pcm = evaluate_clip_stack(
                    clip.id,
                    &base_pcm,
                    &base_onsets,
                    initial_bpm,
                    initial_anchor,
                    &clip.edits,
                    staged_for_clip.as_ref(),
                    &|s| pcm_map.get(s).cloned(),
                    &mut self.audio_clips.edit_cache,
                );
                let prev_rev = self.audio_clips.rendered.get(&clip.id).map_or(0, |r| r.edit_rev);
                let prev_key = self.audio_clips.rendered.get(&clip.id).map(|r| r.waveform_key.clone());
                let prev_onsets = self
                    .audio_clips
                    .rendered
                    .get(&clip.id)
                    .map(|r| Arc::clone(&r.onsets))
                    .unwrap_or_else(|| Arc::from([]));
                let next_rev = prev_rev + 1;
                let wf_key = format!("clip-edit:{}:{next_rev}", clip.id.0);
                register_rendered_waveform(&wf_key, &rendered_pcm);
                if let Some(old_key) = prev_key {
                    eseqlisp::audio::sample::SampleBuffer::unregister(&old_key);
                }

                // Queue fresh onset detection on committed edits (skip during live drag scrubbing).
                let analyzing_key = if staged_for_clip.is_none() {
                    let key = format!("clip-edit-analysis:{}:{next_rev}", clip.id.0);
                    let mono = Arc::new(super::super::audio_tracks::stereo_to_mono(&rendered_pcm.samples));
                    self.submit_audio_source_mono(&key, mono, rendered_pcm.sample_rate);
                    Some(key)
                } else {
                    None
                };

                self.audio_clips.rendered.insert(
                    clip.id,
                    RenderedClip {
                        eval_key,
                        edit_rev: next_rev,
                        pcm: rendered_pcm,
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
            transpose: 0.0,
            reversed: false,
            fade_in_ms: 3.0,
            fade_out_ms: 3.0,
            trim_start: 0.0,
            trim_end: 1.0,
        });
        Ok((duration, label))
    }

    /// Copy the currently active Wet Stamp — preserving its live gain, pitch,
    /// reverse, fade, and trim (`In`/`Len`) edits — into the Slice Clipboard
    /// without committing or cancelling the active stamp.
    pub fn audio_clip_stamp_copy(&mut self) -> Result<(f64, String), String> {
        let stamp = self
            .audio_clips
            .active_stamp
            .as_ref()
            .ok_or("no active stamp")?
            .stamp
            .clone();
        let duration = stamp.duration_seconds();
        let label = stamp.label.clone();
        let wf_key = self.next_buffer_key("clip-slice");
        register_rendered_waveform(&wf_key, &stamp.slice_pcm);
        self.replace_slice_clipboard(SliceClipboard {
            pcm: stamp.slice_pcm,
            label: label.clone(),
            stored_ref: stamp.slice_source,
            waveform_key: wf_key,
            gain_db: stamp.gain_db,
            transpose: stamp.transpose,
            reversed: stamp.reversed,
            fade_in_ms: stamp.fade_in_ms,
            fade_out_ms: stamp.fade_out_ms,
            trim_start: stamp.trim_start,
            trim_end: stamp.trim_end,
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
            &["Slice".into()],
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
            &["Slice".into()],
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
    ) -> Result<(), String> {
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
                transpose: clipboard.transpose,
                reversed: clipboard.reversed,
                edge: EdgeMode::MicroFade,
                xfade_ms: clipboard.fade_in_ms,
                trim_start: clipboard.trim_start,
                trim_end: clipboard.trim_end,
            });
        })?;
        self.commit_audio_clip_edit_history(track_id, id, clip_before, "Paste Overwrite");
        self.finish_clip_edit(track, id, folded)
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
            let (at, slice_source, label, gain_db, transpose, reversed, fade_in_ms, fade_out_ms, cut_range, trim_start, trim_end, is_over) = match op {
                ClipEditOp::PasteMix {
                    at, slice_source, label, gain_db, transpose, reversed, fade_in_ms, fade_out_ms, cut_range, cut_edge, trim_start, trim_end,
                } => (
                    at,
                    slice_source,
                    label,
                    gain_db,
                    transpose,
                    reversed,
                    fade_in_ms,
                    fade_out_ms,
                    cut_range.map(|r| (r, cut_edge.unwrap_or(EdgeMode::MicroFade))),
                    trim_start,
                    trim_end,
                    false,
                ),
                ClipEditOp::PasteOverwrite {
                    at, slice_source, label, gain_db, transpose, reversed, xfade_ms, trim_start, trim_end, ..
                } => (at, slice_source, label, gain_db, transpose, reversed, xfade_ms, xfade_ms, None, trim_start, trim_end, true),
                _ => return Err("edit is not a paste op".into()),
            };
            let slice_pcm = self
                .audio_clips
                .resident(&slice_source)
                .cloned()
                .ok_or("pasted slice audio is still loading")?;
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
                    transpose,
                    reversed,
                    fade_in_ms,
                    fade_out_ms,
                    cut_range,
                    trim_start,
                    trim_end,
                },
                pre_fold_snapshot: Some(clip_before),
                waveform_key: wf_key,
                owns_waveform_key: false,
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
                transpose: clipboard.transpose,
                reversed: clipboard.reversed,
                fade_in_ms: clipboard.fade_in_ms,
                fade_out_ms: clipboard.fade_out_ms,
                cut_range: None,
                trim_start: clipboard.trim_start,
                trim_end: clipboard.trim_end,
            },
            pre_fold_snapshot: Some(clip_before),
            waveform_key: clipboard.waveform_key,
            owns_waveform_key: false,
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
                transpose: 0.0,
                reversed: false,
                fade_in_ms: 3.0,
                fade_out_ms: 3.0,
                cut_range: Some((cut_range, edge)),
                trim_start: 0.0,
                trim_end: 1.0,
            },
            pre_fold_snapshot: Some(clip_before),
            waveform_key: wf_key,
            owns_waveform_key: true,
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
        let full_dur = slice_pcm.frames() as f64 / f64::from(slice_pcm.sample_rate.max(1));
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
                transpose: 0.0,
                reversed: false,
                fade_in_ms: 3.0,
                fade_out_ms: 3.0,
                cut_range: None,
                trim_start: 0.0,
                trim_end: initial_trim_end,
            },
            pre_fold_snapshot: Some(clip_before),
            waveform_key: wf_key,
            owns_waveform_key: true,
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
        self.audio_clip_stamp_update_ext(at_sec, gain_db, transpose, reversed, fade_ms, None, None, None, None)
    }

    /// Extended live Wet-Stamp update supporting left/right edge trimming
    /// (`trim_start_sec` / `trim_end_sec`) and toolbar numeric offset/length
    /// (`slip_in_sec` slips sample content inside the window; `length_sec`
    /// sets active length directly).
    #[allow(clippy::too_many_arguments)]
    pub fn audio_clip_stamp_update_ext(
        &mut self,
        at_sec: Option<f64>,
        gain_db: Option<f32>,
        transpose: Option<f32>,
        reversed: Option<bool>,
        fade_ms: Option<f32>,
        trim_start_sec: Option<f64>,
        trim_end_sec: Option<f64>,
        slip_in_sec: Option<f64>,
        length_sec: Option<f64>,
    ) -> Result<(), String> {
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
            .audio_clip_effective_pcm(&clip)
            .map_or(48_000, |p| p.sample_rate.max(1));
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
        let canvas_bpm = clip.warp.effective_sample_bpm(project_bpm);
        let anchor = clip.warp.anchor_frame as f64;

        let Some(active) = self.audio_clips.active_stamp.as_mut() else {
            return Ok(());
        };
        if let Some(sec) = at_sec {
            let frame = (sec.max(0.0) * f64::from(sr)).round();
            active.stamp.at = frame_to_edit_pos(frame, clip.warp.enabled, sr, canvas_bpm, anchor);
        }
        if let Some(g) = gain_db {
            active.stamp.gain_db = g.clamp(-36.0, 12.0);
        }
        if let Some(t) = transpose {
            active.stamp.transpose = t.clamp(-24.0, 24.0);
        }
        if let Some(r) = reversed {
            active.stamp.reversed = r;
        }
        if let Some(f) = fade_ms {
            let clamped = f.clamp(0.0, 50.0);
            active.stamp.fade_in_ms = clamped;
            active.stamp.fade_out_ms = clamped;
        }
        let full_dur = active.stamp.full_duration_seconds().max(1e-4);
        let min_dur = (0.01f64).min(full_dur * 0.5);
        let min_frac = (min_dur / full_dur).clamp(1e-4, 0.5);
        if let Some(new_end_sec) = trim_end_sec {
            let start_sec = resolve_edit_pos(active.stamp.at, sr, canvas_bpm, anchor) / f64::from(sr);
            let t0 = f64::from(active.stamp.trim_start);
            let t1 = (t0 + (new_end_sec - start_sec) / full_dur).clamp(t0 + min_frac, 1.0);
            active.stamp.trim_end = t1 as f32;
        }
        if let Some(new_start_sec) = trim_start_sec {
            let old_start_sec = resolve_edit_pos(active.stamp.at, sr, canvas_bpm, anchor) / f64::from(sr);
            let t1 = f64::from(active.stamp.trim_end);
            let end_sec = old_start_sec + active.stamp.duration_seconds();
            let min_start = (end_sec - t1 * full_dur).max(0.0);
            let max_start = (end_sec - min_dur).max(min_start);
            let clamped_start = new_start_sec.clamp(min_start, max_start);
            let t0 = (t1 - (end_sec - clamped_start) / full_dur).clamp(0.0, t1 - min_frac);
            active.stamp.trim_start = t0 as f32;
            let frame = (clamped_start * f64::from(sr)).round();
            active.stamp.at = frame_to_edit_pos(frame, clip.warp.enabled, sr, canvas_bpm, anchor);
        }
        if let Some(in_sec) = slip_in_sec {
            let cur_span = (f64::from(active.stamp.trim_end) - f64::from(active.stamp.trim_start)).clamp(min_frac, 1.0);
            let max_t0 = (1.0 - cur_span).max(0.0);
            let t0 = (in_sec / full_dur).clamp(0.0, max_t0);
            active.stamp.trim_start = t0 as f32;
            active.stamp.trim_end = (t0 + cur_span).clamp(t0 + min_frac, 1.0) as f32;
        }
        if let Some(len_sec) = length_sec {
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
    /// slice snapshot to the content-addressed sample store.
    pub fn audio_clip_stamp_commit(&mut self) -> Result<(), String> {
        let Some(active) = self.audio_clips.active_stamp.take() else {
            return Ok(());
        };
        let track_id = active.stamp.track;
        let clip_id = active.stamp.clip;
        let source_ref = match active.stamp.slice_source.clone() {
            Some(existing) => existing,
            None => {
                let title = format!("{} slice", active.stamp.label);
                let stored = self.store_clip_pcm(
                    active.stamp.slice_pcm.samples.to_vec(),
                    active.stamp.slice_pcm.sample_rate,
                    &title,
                    &["Slice".into()],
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
                "Lift clip range"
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
        Ok(())
    }

    /// Cancel the active Wet-Stamp Paste-Mix, restoring any auto-folded Warp
    /// cleanly as if staging never happened.
    pub fn audio_clip_stamp_cancel(&mut self) {
        let Some(active) = self.audio_clips.active_stamp.take() else {
            return;
        };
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

    /// View data for the active Wet-Stamp Paste-Mix overlay in Clip View
    /// (start/end in rendered source seconds, ghost buffer key, gain, pitch,
    /// reversed, fade_ms, label).
    pub fn audio_clip_stamp_view(&self, clip: &AudioClip) -> Option<StampViewInfo> {
        let active = self.audio_clips.active_stamp.as_ref()?;
        if active.stamp.clip != clip.id {
            return None;
        }
        let sr = self
            .audio_clip_effective_pcm(clip)
            .map_or(48_000, |p| p.sample_rate.max(1));
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
        let canvas_bpm = clip.warp.effective_sample_bpm(project_bpm);
        let anchor = clip.warp.anchor_frame as f64;
        let start_frame = resolve_edit_pos(active.stamp.at, sr, canvas_bpm, anchor);
        let start_sec = start_frame / f64::from(sr);
        let full_dur_sec = active.stamp.full_duration_seconds();
        let dur_sec = active.stamp.duration_seconds();
        let in_sec = f64::from(active.stamp.trim_start) * full_dur_sec;
        Some(StampViewInfo {
            start: start_sec,
            end: start_sec + dur_sec,
            buffer_key: active.waveform_key.clone(),
            gain_db: active.stamp.gain_db,
            transpose: active.stamp.transpose,
            reversed: active.stamp.reversed,
            fade_ms: active.stamp.fade_in_ms,
            label: active.stamp.label.clone(),
            is_lift: active.stamp.cut_range.is_some(),
            trim_start: active.stamp.trim_start,
            trim_end: active.stamp.trim_end,
            in_sec,
            length_sec: dur_sec,
            full_dur_sec,
        })
    }

    /// Approximate `[start_sec, end_sec)` footprint of `edit` on `clip` for
    /// hover highlighting in the `Edits` drawer.
    pub fn audio_clip_edit_span_seconds(&self, clip: &AudioClip, edit_id: u64) -> Option<(f64, f64)> {
        let edit = clip.edits.iter().find(|e| e.id == edit_id)?;
        let pcm = self.audio_clip_effective_pcm(clip)?;
        let sr = pcm.sample_rate.max(1);
        let rate = f64::from(sr);
        let project_bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed).max(1));
        let canvas_bpm = clip.warp.effective_sample_bpm(project_bpm);
        let anchor = clip.warp.anchor_frame as f64;
        let to_sec = |pos: EditPos| resolve_edit_pos(pos, sr, canvas_bpm, anchor) / rate;
        match &edit.op {
            ClipEditOp::Warp { .. } => Some((0.0, pcm.frames() as f64 / rate)),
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
                let total = pcm.frames() as f64 / rate;
                Some((hi.min(total), (hi + span).min(total)))
            }
            ClipEditOp::PasteMix { at, slice_source, transpose, trim_start, trim_end, .. }
            | ClipEditOp::PasteOverwrite { at, slice_source, transpose, trim_start, trim_end, .. } => {
                let start = to_sec(*at);
                let span = (f64::from(*trim_end) - f64::from(*trim_start)).clamp(1e-4, 1.0);
                let dur = self
                    .audio_clips
                    .resident(slice_source)
                    .map(|p| {
                        let speed = 2f64.powf(f64::from(*transpose) / 12.0);
                        ((p.frames() as f64 / f64::from(p.sample_rate.max(1))) / speed) * span
                    })
                    .unwrap_or(0.25);
                Some((start, start + dur))
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct StampViewInfo {
    pub start: f64,
    pub end: f64,
    pub buffer_key: String,
    pub gain_db: f32,
    pub transpose: f32,
    pub reversed: bool,
    pub fade_ms: f32,
    pub label: String,
    pub is_lift: bool,
    pub trim_start: f32,
    pub trim_end: f32,
    pub in_sec: f64,
    pub length_sec: f64,
    pub full_dur_sec: f64,
}
