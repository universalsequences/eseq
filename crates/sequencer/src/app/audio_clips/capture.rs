//! Session clips printed into the arrangement while it records.
//!
//! An arrangement capture (`song_capture`) observes pattern launches at
//! `App::apply_pattern_launch`; audio clips launch on their own path (the
//! session board), so a capture also watches each audio track's board: every
//! launch or stop that fires is stamped with the render-timeline beat it
//! fired on. At Stop each stretch a clip played becomes an audio region on
//! its track, playing what the clip played: from its start frame, looping
//! its loop window, warped at its tempo, with its transpose and gain. The
//! transpose is the one heard: the clip's plus the track's live pitch
//! (`audio-track-pitch!`, how Spores pitches a stem), and a stretch whose
//! pitch moves is printed as a region per pitch.

use std::collections::HashMap;
use std::path::PathBuf;

use crate::audio_track::SessionLaunch;
use crate::sequencer::{AudioClip, AudioClipId, AudioRegion, AudioSourceId, AudioSourceMeta, ClipId, TrackId};

use super::super::App;
use super::clip_source_path;

/// A launch (or stop: `clip` 0) that fired on a track during the capture.
#[derive(Clone, Debug)]
struct Fired {
    track: TrackId,
    /// Raw render-timeline beat (the capture adds its timeline start).
    beat: f64,
    clip: u64,
    /// The launch's overrides; `None` for a stop.
    launch: Option<SessionLaunch>,
    /// Beat its source position counts from: `beat` itself, or the outgoing
    /// clip's anchor for a legato launch.
    anchor_beat: f64,
    /// Source frame it was at when the capture saw it first (a clip already
    /// playing when the capture began), else its launch's start frame.
    from_frame: Option<f64>,
    /// The track's live pitch (`audio-track-pitch!`) from here, semitones.
    pitch: f32,
}

/// A pitch move smaller than this is not a new region.
const PITCH_EPSILON: f32 = 0.005;
/// A playing clip is split for a pitch move at most this often (beats): a
/// sweep prints as steps, not a region a frame.
const PITCH_SPLIT_BEATS: f64 = 0.0625;

#[derive(Debug, Default)]
pub(crate) struct ClipCapture {
    timeline_start_beat: f64,
    /// Each track's last fire seen: its voice's fire count and token. Play
    /// re-fires the current launch under its old token and, from the top,
    /// on its old boundary beat: only the count tells the two apart.
    applied: HashMap<TrackId, (u64, u64)>,
    /// What each track plays now: the clip, the pitch it was printed
    /// from, and the raw beat that stretch began.
    sounding: HashMap<TrackId, (u64, f32, f64)>,
    fired: Vec<Fired>,
}

impl App {
    pub(super) fn audio_clip_tracks(&self) -> Vec<(usize, TrackId)> {
        (0..self.tracks.len())
            .filter_map(|track| Some((track, self.audio_clip_track_id(track)?)))
            .collect()
    }

    /// The capture pass begins: a clip already playing (a punch-in) is
    /// printed from the render beat its position was read at. One merely
    /// armed fires on Play and is seen then.
    pub(crate) fn begin_clip_capture(&mut self, timeline_start_beat: f64) {
        let mut capture = ClipCapture {
            timeline_start_beat,
            ..ClipCapture::default()
        };
        let playing = self.state.is_playing();
        let now = self.state.scheduler_rendered_beats();
        let board = &self.state.audio_player_slots().board;
        for (track, track_id) in self.audio_clip_tracks() {
            let status = board.status(track);
            capture.applied.insert(track_id, (status.fires, status.applied));
            if status.playing_clip != 0 && playing {
                let pitch = board.pitch(track);
                capture.sounding.insert(track_id, (status.playing_clip, pitch, now));
                capture.fired.push(Fired {
                    pitch,
                    track: track_id,
                    beat: now,
                    clip: status.playing_clip,
                    launch: self.audio_clip_current_launch(track),
                    anchor_beat: now,
                    from_frame: Some(status.position_frame),
                });
            }
        }
        self.audio_clips.capture = Some(capture);
    }

    pub(crate) fn discard_clip_capture(&mut self) {
        self.audio_clips.capture = None;
    }

    /// Note every launch or stop that fired since the last look (each
    /// frame, from `sync_audio_clips`).
    pub(crate) fn observe_clip_capture(&mut self) {
        if self.audio_clips.capture.is_none() {
            return;
        }
        let tracks = self.audio_clip_tracks();
        let playing = self.state.is_playing();
        let now = self.state.scheduler_rendered_beats();
        let board = &self.state.audio_player_slots().board;
        let launches = &self.audio_clips.launches;
        let Some(capture) = self.audio_clips.capture.as_mut() else {
            return;
        };
        for (track, track_id) in tracks {
            let status = board.status(track);
            let pitch = board.pitch(track);
            let fire = (status.fires, status.applied);
            let last = capture.applied.insert(track_id, fire);
            if status.applied == 0 || last == Some(fire) {
                // Nothing fired. The pitch of a clip that plays on may
                // have moved: the rest of it is a region at the new pitch,
                // from where the voice is now.
                let Some((clip, printed, since)) = capture.sounding.get(&track_id).copied() else {
                    continue;
                };
                if !playing || status.playing_clip != clip || (pitch - printed).abs() < PITCH_EPSILON {
                    continue;
                }
                if now - since < PITCH_SPLIT_BEATS {
                    // Set right after the stretch began (a launch and its
                    // pitch a frame apart, or a sweep under way): it is
                    // that stretch's pitch.
                    if let Some(last) = capture.fired.iter_mut().rev().find(|fired| fired.track == track_id) {
                        last.pitch = pitch;
                    }
                    capture.sounding.insert(track_id, (clip, pitch, since));
                    continue;
                }
                capture.sounding.insert(track_id, (clip, pitch, now));
                capture.fired.push(Fired {
                    track: track_id,
                    beat: now,
                    clip,
                    launch: launches.get(&track_id).copied().filter(|launch| launch.clip == clip),
                    anchor_beat: now,
                    from_frame: Some(status.position_frame),
                    pitch,
                });
                continue;
            }
            if status.playing_clip != 0 {
                capture.sounding.insert(track_id, (status.playing_clip, pitch, status.boundary_beat));
            } else {
                capture.sounding.remove(&track_id);
            }
            capture.fired.push(Fired {
                pitch,
                track: track_id,
                beat: status.boundary_beat,
                clip: status.playing_clip,
                launch: launches
                    .get(&track_id)
                    .copied()
                    .filter(|launch| launch.token == status.applied),
                anchor_beat: status.anchor_beat,
                from_frame: None,
            });
        }
    }

    /// The pass ends at raw beat `end_raw_beats`: what the clips played
    /// becomes audio regions (one undo step). None when nothing played.
    pub(crate) fn finish_clip_capture(
        &mut self,
        end_raw_beats: f64,
    ) -> Result<Option<String>, String> {
        self.observe_clip_capture();
        let Some(capture) = self.audio_clips.capture.take() else {
            return Ok(None);
        };
        let spans = played_spans(&capture.fired, end_raw_beats);
        if spans.is_empty() {
            return Ok(None);
        }
        let spb = self.seconds_per_beat();
        // Each clip source imported once into the arrangement's store. Keyed by
        // `(clip_id when edited, source)` so an edited clip never collides with
        // an unedited clip sharing the same raw source file.
        let mut metas: HashMap<(Option<AudioClipId>, String), AudioSourceMeta> = HashMap::new();
        let mut planned: Vec<(usize, AudioRegion, AudioSourceMeta)> = Vec::new();
        for (fired, end) in spans {
            let Some(track) = self.track_registry.index_of(fired.track) else {
                continue;
            };
            let Some(clip) = self
                .audio_clips
                .store
                .get(fired.track, AudioClipId(fired.clip))
                .cloned()
            else {
                continue;
            };
            let cache_key = (
                clip.has_active_edits().then_some(clip.id),
                clip.source.clone(),
            );
            let meta = match metas.get(&cache_key) {
                Some(meta) => meta.clone(),
                None => {
                    let meta = self.import_session_clip_source(&clip)?;
                    metas.insert(cache_key, meta.clone());
                    meta
                }
            };
            let frames = meta.frames as f64;
            let (start, looping, loop_window) = match fired.launch {
                Some(launch) => (launch.start_frame, launch.looping, launch.loop_window),
                None => (
                    clip.start_frame as f64,
                    clip.looping,
                    (clip.loop_start as f64, clip.loop_end as f64),
                ),
            };
            let loop_end = if loop_window.1 <= 0.0 || loop_window.1 > frames {
                frames
            } else {
                loop_window.1
            };
            let loop_start = loop_window.0.clamp(0.0, (loop_end - 1.0).max(0.0));
            let sample_bpm = fired
                .launch
                .map(|launch| launch.sample_bpm as f32)
                .filter(|bpm| *bpm > 0.0)
                .or(clip.warp.sample_bpm);
            let start_beat = capture.timeline_start_beat + fired.beat.max(0.0);
            let mut region = AudioRegion::new(
                ClipId(0),
                AudioSourceId(0),
                start_beat,
                capture.timeline_start_beat + end,
            );
            region.loop_enabled = looping;
            region.loop_end = loop_end as u64;
            region.loop_start = loop_start as u64;
            region.warp = clip.warp.clone();
            region.warp.sample_bpm = sample_bpm;
            if let Some(launch) = fired.launch {
                region.warp.anchor_frame = launch.anchor_frame.max(0.0) as u64;
            }
            // As heard: the launch's transpose (the clip's, when it
            // fired) plus the track's live pitch.
            region.transpose = fired.launch.map_or(clip.transpose, |launch| launch.transpose) + fired.pitch;
            // Where the voice was at the start: as read (a punch-in), else
            // the launch's start, run on from a legato launch's anchor,
            // wrapped into the loop as the session plays it.
            let mut start_frame = match fired.from_frame {
                Some(frame) => frame,
                None => {
                    let start = if looping {
                        start.clamp(loop_start, (loop_end - 1.0).max(loop_start))
                    } else {
                        start
                    };
                    region.source_frame_after(
                        start,
                        (fired.beat - fired.anchor_beat).max(0.0),
                        spb,
                        meta.sample_rate,
                    )
                }
            };
            if looping && start_frame >= loop_end && loop_end > loop_start {
                start_frame = loop_start + (start_frame - loop_start) % (loop_end - loop_start);
            }
            region.source_offset = start_frame.max(0.0) as u64;
            region.gain_db = clip.gain_db;
            region.name = (!clip.name.is_empty()).then(|| clip.name.clone());
            if !looping {
                // A one-shot ends at its end, as the region plays it.
                let length = region
                    .beats_between(start_frame, loop_end, spb, meta.sample_rate)
                    .max(0.0);
                region.end_beat = region.end_beat.min(start_beat + length);
            }
            if !(region.end_beat > region.start_beat) {
                continue;
            }
            planned.push((track, region, meta));
        }
        if planned.is_empty() {
            return Ok(None);
        }
        let count = planned.len();
        self.edit_arrangement("Record clips", |arrangement, _scenes| {
            for (track, mut region, meta) in planned {
                region.source = arrangement.add_audio_source(meta)?;
                region.id = arrangement.allocate_clip_id()?;
                arrangement.occlude_audio_span(track, region.start_beat, region.end_beat, spb)?;
                arrangement.end_beat = arrangement.end_beat.max(region.end_beat);
                arrangement.insert_audio_region_sorted(track, region);
            }
            Ok(())
        })?;
        self.sync_audio_track_playback();
        Ok(Some(format!(
            "Recorded {count} clip{} into the arrangement",
            if count == 1 { "" } else { "s" }
        )))
    }

    /// Import `clip`'s audible audio into the arrangement's content-addressed
    /// audio store. When the clip has active non-destructive waveform edits
    /// (paste-mix, reverse, gain, fade, silence, etc.) or an active staged
    /// stamp, evaluate and persist the post-edit PCM so the arrangement plays
    /// the exact edited clip rather than the raw unedited base file.
    fn import_session_clip_source(&mut self, clip: &AudioClip) -> Result<AudioSourceMeta, String> {
        let has_staged = self
            .audio_clips
            .active_stamp
            .as_ref()
            .is_some_and(|s| s.stamp.clip == clip.id);
        if clip.has_active_edits() || has_staged {
            self.audio_clip_preload(&clip.source);
            let slice_sources: Vec<String> = clip.slice_sources().map(str::to_string).collect();
            for slice in &slice_sources {
                self.audio_clip_preload(slice);
            }
            self.wait_for_audio_clip_decodes();
            self.sync_audio_clips();
            let rendered = self
                .audio_clip_effective_pcm(clip)
                .ok_or_else(|| "clip edits are not decoded yet".to_string())?;
            let display_name = if !clip.name.is_empty() {
                clip.name.clone()
            } else {
                clip_source_path(&clip.source)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("clip")
                    .to_string()
            };
            return self.import_audio_pcm(
                display_name,
                rendered.samples.to_vec(),
                rendered.sample_rate,
            );
        }
        let path: PathBuf = clip_source_path(&clip.source);
        self.import_audio_file(&path)
    }

    /// Lift session audio clip `id` of `track` into an `ArrangementClipboard`
    /// so copying a clip in session/mixer view pastes directly into the
    /// arrangement timeline with its edited audio, start, loop window, warp,
    /// pitch, gain, and name preserved.
    pub fn session_audio_clip_to_clipboard(
        &mut self,
        track: usize,
        id: AudioClipId,
    ) -> Result<crate::app::song_region::ArrangementClipboard, String> {
        let track_id = self.require_clip_track(track)?;
        let clip = self
            .audio_clips
            .store
            .get(track_id, id)
            .ok_or_else(|| format!("no audio clip {} on track {track}", id.0))?
            .clone();
        let meta = self.import_session_clip_source(&clip)?;
        let frames = meta.frames as f64;
        if !(frames > 0.0) {
            return Err("The audio clip has no audio frames".to_string());
        }
        let spb = self.seconds_per_beat();
        let loop_end = if clip.loop_end == 0 || (clip.loop_end as f64) > frames {
            frames
        } else {
            clip.loop_end as f64
        };
        let loop_start = (clip.loop_start as f64).clamp(0.0, (loop_end - 1.0).max(0.0));
        let start_frame = if clip.looping {
            (clip.start_frame as f64).clamp(loop_start, (loop_end - 1.0).max(loop_start))
        } else {
            (clip.start_frame as f64).clamp(0.0, (frames - 1.0).max(0.0))
        };
        let placeholder_source = AudioSourceId(1);
        let mut region = AudioRegion::new(ClipId(0), placeholder_source, 0.0, 1.0);
        region.loop_enabled = clip.looping;
        region.loop_start = loop_start as u64;
        region.loop_end = loop_end as u64;
        region.warp = clip.warp.clone();
        region.transpose = clip.transpose;
        region.source_offset = start_frame as u64;
        region.gain_db = clip.gain_db;
        region.name = (!clip.name.is_empty()).then(|| clip.name.clone());
        let len_beats = if clip.looping {
            region
                .beats_between(loop_start, loop_end, spb, meta.sample_rate)
                .max(0.25)
        } else {
            region
                .beats_between(start_frame, frames, spb, meta.sample_rate)
                .max(0.25)
        };
        region.end_beat = len_beats;
        Ok(crate::app::song_region::ArrangementClipboard {
            len_beats,
            snap_beats: 0.0,
            audio: vec![(track, vec![region])],
            audio_sources: vec![(placeholder_source, meta)],
            ..crate::app::song_region::ArrangementClipboard::default()
        })
    }
}

/// Each clip launch with the raw beat its stretch ends (the track's next
/// launch or stop, else the pass's end).
fn played_spans(fired: &[Fired], end_raw_beats: f64) -> Vec<(Fired, f64)> {
    let mut by_track: HashMap<TrackId, Vec<&Fired>> = HashMap::new();
    for event in fired {
        by_track.entry(event.track).or_default().push(event);
    }
    let mut spans = Vec::new();
    for (_, mut events) in by_track {
        events.sort_by(|a, b| a.beat.total_cmp(&b.beat));
        for (i, event) in events.iter().enumerate() {
            if event.clip == 0 {
                continue;
            }
            let end = events.get(i + 1).map_or(end_raw_beats, |next| next.beat);
            if end > event.beat {
                spans.push(((*event).clone(), end));
            }
        }
    }
    spans.sort_by(|a, b| a.0.beat.total_cmp(&b.0.beat));
    spans
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::app::test_rig::Rig;

    fn write_wav(dir: &std::path::Path, name: &str, frames: usize) -> String {
        let path = dir.join(name);
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for n in 0..frames {
            writer.write_sample(((n % 1000) as i16 - 500) * 20).unwrap();
        }
        writer.finalize().unwrap();
        path.display().to_string()
    }

    /// A looping clip launched in the pass prints from its launch beat to
    /// the track's stop, looping its window; a one-shot launched later
    /// prints only as long as it plays; both land on the timeline offset
    /// by the pass's start.
    #[test]
    fn clips_launched_while_recording_print_as_regions() {
        let mut rig = Rig::new();
        let dir = tempfile::tempdir().unwrap();
        let app = rig.app();
        app.set_audio_store_dir(dir.path().join("store"));
        app.state.transport.bpm.store(120, Ordering::Relaxed);
        let track = app.add_audio_track().unwrap();
        let track_id = app.audio_clip_track_id(track).unwrap();
        let wav = write_wav(dir.path(), "one-second.wav", 48_000);
        let looped = app
            .audio_clip_create(track, &wav, "Loop", Some(0), None)
            .unwrap();
        let shot = app
            .audio_clip_create(track, &wav, "Shot", Some(1), None)
            .unwrap();
        app.audio_clip_edit(track, shot, |clip| {
            clip.looping = false;
            clip.warp.enabled = false;
        })
        .unwrap();
        app.audio_clip_edit(track, looped, |clip| clip.loop_end = 24_000)
            .unwrap();

        app.begin_clip_capture(8.0);
        let fire = |beat: f64, clip: u64| Fired {
            track: track_id,
            beat,
            clip,
            launch: None,
            anchor_beat: beat,
            from_frame: None,
            pitch: 0.0,
        };
        let capture = app.audio_clips.capture.as_mut().unwrap();
        capture
            .fired
            .extend([fire(1.0, looped.0), fire(5.0, 0), fire(6.0, shot.0)]);
        let message = app.finish_clip_capture(20.0).unwrap();
        assert_eq!(
            message.as_deref(),
            Some("Recorded 2 clips into the arrangement")
        );

        let lane = app
            .state
            .with_committed_arrangement(|arr| arr.map(|arr| arr.audio_lane(track).to_vec()))
            .unwrap();
        let spans: Vec<_> = lane
            .iter()
            .map(|r| (r.start_beat, r.end_beat, r.loop_enabled, r.loop_end))
            .collect();
        // 9..13: the loop until the stop; 14..16: the one-second one-shot
        // (two beats at 120 BPM), not the pass's end.
        assert_eq!(
            spans,
            vec![(9.0, 13.0, true, 24_000), (14.0, 16.0, false, 48_000)]
        );
        assert_eq!(lane[0].name.as_deref(), Some("Loop"));
        assert!(app.audio_clips.capture.is_none());
    }

    /// The clips standing on the tracks when Record + Play is pressed print
    /// from the pass's first beat, on every pass: Play fires the current
    /// launch again under its old token, and from the top on its old
    /// boundary beat, which the capture used to take for nothing new.
    #[test]
    fn clips_standing_at_play_print_from_the_start_on_every_pass() {
        use crate::audio_track::SessionStatus;
        let mut rig = Rig::new();
        let dir = tempfile::tempdir().unwrap();
        let app = rig.app();
        app.set_audio_store_dir(dir.path().join("store"));
        app.state.transport.bpm.store(120, Ordering::Relaxed);
        let track = app.add_audio_track().unwrap();
        let wav = write_wav(dir.path(), "one-second.wav", 48_000);
        let clip = app.audio_clip_create(track, &wav, "Stem", Some(0), None).unwrap();
        let state = std::sync::Arc::clone(&app.state);
        let board = &state.audio_player_slots().board;
        // An earlier pass played the clip from the top and was stopped.
        let stopped = SessionStatus { applied: 7, fires: 1, playing_clip: 0, boundary_beat: 0.0, ..SessionStatus::default() };
        board.publish(track, &stopped, 0, false);

        for pass in 2..4 {
            app.begin_clip_capture(0.0);
            // Play: the voice fires the launch it has, as it did before.
            board.publish(track, &SessionStatus { fires: pass, playing_clip: clip.0, ..stopped }, 0, false);
            app.observe_clip_capture();
            board.publish(track, &SessionStatus { fires: pass, ..stopped }, 0, false);
            let message = app.finish_clip_capture(4.0).unwrap();
            assert_eq!(message.as_deref(), Some("Recorded 1 clip into the arrangement"), "pass {pass}");
        }
        let lane = app.state.with_committed_arrangement(|arr| arr.map(|arr| arr.audio_lane(track).to_vec())).unwrap();
        assert_eq!(lane.iter().map(|r| (r.start_beat, r.end_beat)).collect::<Vec<_>>(), vec![(0.0, 4.0)]);
    }

    /// A region plays at the pitch that was heard: the clip's transpose
    /// plus the track's live pitch (`audio-track-pitch!`, how Spores
    /// pitches a stem). A pitch moved while the clip plays starts a new
    /// region there, from where the voice was.
    #[test]
    fn the_tracks_live_pitch_is_printed_into_the_regions() {
        use crate::audio_track::SessionStatus;
        let mut rig = Rig::new();
        let dir = tempfile::tempdir().unwrap();
        let app = rig.app();
        app.set_audio_store_dir(dir.path().join("store"));
        app.state.transport.bpm.store(120, Ordering::Relaxed);
        let track = app.add_audio_track().unwrap();
        let wav = write_wav(dir.path(), "four-seconds.wav", 192_000);
        let clip = app.audio_clip_create(track, &wav, "Stem", Some(0), None).unwrap();
        app.audio_clip_edit(track, clip, |clip| clip.transpose = -1.0).unwrap();
        let state = std::sync::Arc::clone(&app.state);
        let board = &state.audio_player_slots().board;

        board.set_pitch(track, 3.0);
        app.begin_clip_capture(0.0);
        app.state.transport.playing.store(true, Ordering::Relaxed);
        let playing = SessionStatus { applied: 7, fires: 1, playing_clip: clip.0, ..SessionStatus::default() };
        board.publish(track, &playing, 0, false);
        app.observe_clip_capture();
        // Two beats in, the stem is pitched up: the voice is a second in.
        app.state.set_scheduler_rendered_beats(2.0);
        board.set_pitch(track, 5.0);
        board.publish(track, &SessionStatus { position_frame: 48_000.0, ..playing }, 0, false);
        app.observe_clip_capture();
        // The same pitch a frame later is not another region, and a nudge
        // right after the move corrects the region it began.
        app.observe_clip_capture();
        app.state.set_scheduler_rendered_beats(2.01);
        board.set_pitch(track, 6.0);
        app.observe_clip_capture();
        app.state.transport.playing.store(false, Ordering::Relaxed);
        let message = app.finish_clip_capture(4.0).unwrap();
        assert_eq!(message.as_deref(), Some("Recorded 2 clips into the arrangement"));

        let lane = app.state.with_committed_arrangement(|arr| arr.map(|arr| arr.audio_lane(track).to_vec())).unwrap();
        let printed: Vec<_> = lane.iter().map(|r| (r.start_beat, r.end_beat, r.transpose, r.source_offset)).collect();
        assert_eq!(printed, vec![(0.0, 2.0, 2.0, 0), (2.0, 4.0, 5.0, 48_000)]);
    }

    #[test]
    fn copied_edited_session_audio_clip_pastes_post_edit_audio_into_arrangement() {
        let mut rig = Rig::new();
        let dir = tempfile::tempdir().unwrap();
        let app = rig.app();
        app.set_audio_store_dir(dir.path().join("store"));
        app.state.transport.bpm.store(120, Ordering::Relaxed);
        let track = app.add_audio_track().unwrap();

        // Base clip: silent (0.0) for 1 second.
        let write_const = |name: &str, value: f32| {
            let path = dir.path().join(name);
            let spec = hound::WavSpec {
                channels: 2,
                sample_rate: 48_000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            let mut writer = hound::WavWriter::create(&path, spec).unwrap();
            for _ in 0..48_000 {
                writer.write_sample(value).unwrap();
                writer.write_sample(value).unwrap();
            }
            writer.finalize().unwrap();
            path.display().to_string()
        };
        let silent_wav = write_const("silent.wav", 0.0);
        let tone_wav = write_const("tone.wav", 0.5);

        let clip = app
            .audio_clip_create(track, &silent_wav, "Edited Stem", Some(0), None)
            .unwrap();
        let donor = app
            .audio_clip_create(track, &tone_wav, "Donor", Some(1), None)
            .unwrap();
        app.audio_clip_preload(&silent_wav);
        app.audio_clip_preload(&tone_wav);
        app.wait_for_audio_clip_decodes();
        app.sync_audio_clips();

        // Copy a slice from donor and paste-mix it into the silent clip at 0.25s,
        // then commit the stamp.
        app.audio_clip_copy_slice(track, donor, 0.0, 0.5).unwrap();
        app.audio_clip_stamp_begin(track, clip, 0.25, None, false).unwrap();
        app.audio_clip_stamp_commit().unwrap();
        app.sync_audio_clips();

        // Now copy the edited session clip and paste into the arrangement.
        app.audio_clip_copy(track, clip).unwrap();
        let clipboard = app.session_audio_clip_to_clipboard(track, clip).unwrap();
        app.song_region_paste(&clipboard, 0.0).unwrap();

        let arrangement = app.state.committed_arrangement().expect("arrangement");
        let regions = arrangement.audio_lane(track);
        assert_eq!(regions.len(), 1);
        let source_meta = arrangement
            .audio_source(regions[0].source)
            .expect("source meta");
        let stored_path = app.audio_tracks.store_dir().join(&source_meta.file);
        let decoded = eseqlisp::audio::sample::decode_wav_bytes(
            &std::fs::read(&stored_path).expect("read persisted edited wav"),
        )
        .expect("decode persisted edited wav");
        // At 0.5s (frame 24_000, inside the [0.25s, 0.75s] paste-mix), the
        // arrangement audio must carry the ~0.5 mixed tone rather than 0.0.
        let mid_sample = decoded.samples[24_000 * decoded.channels as usize];
        assert!(
            mid_sample > 0.4,
            "arrangement region must contain committed paste-mix edit, got {mid_sample}"
        );
        // At 0.05s (before the paste-mix), it stays silent.
        let early_sample = decoded.samples[2_400 * decoded.channels as usize];
        assert!(
            early_sample.abs() < 1e-3,
            "unmodified prefix should stay silent, got {early_sample}"
        );
    }
}
