//! Provisional (uncommitted) arrangement-capture content, read-only
//! (docs/realtime-arrangement-feedback-spec.md 3).
//!
//! While `ArrangementCapture` runs, the pending takes
//! (`take_recording::PendingTakeLane`) and the captured launches
//! (`song_capture::CaptureLaunchEvent`) live on the control thread and are
//! invisible to every reactive surface — the arrangement lanes stay empty
//! until Stop. This module is the read side that lets the UI draw them as
//! they grow: a borrowing view, except that with overdub on each take is the
//! merge the stop-commit would write, built on every read. So readers rebuild
//! only when `pending_content_key` moves, never per frame.
//!
//! Everything here is INERT (spec 7): the content has no `ClipId` yet, so it
//! is drawn and never addressed by a gesture. The view carries no ids for
//! exactly that reason.

use std::sync::atomic::Ordering;

use crate::sequencer::{PatternId, RackClipId, TrackPatternData};

use super::song_capture::{CaptureLaunchKind, SongCaptureTake};
use super::take_overdub;
use super::take_recording::PendingTakeLane;
use super::App;

/// One in-flight take, borrowed from its `PendingTakeLane` (or from the
/// overdub merge of it).
pub struct PendingCaptureLane<'a> {
    pub track: usize,
    /// Punch-in beat `P` on the arrangement timeline.
    pub punch_in_beat: f64,
    /// Beats per chunk-domain step; chunks are `MAX_STEPS`-long patterns.
    pub step_beats: f64,
    /// Furthest written step end in take steps — the same quantity the
    /// stop-commit rounds up into `total_len_steps`, so the drawn span and
    /// the committed clip's span agree (spec 6 item 1, round trip).
    pub max_end_steps: f64,
    /// The detached chunks under construction, in take order.
    pub chunks: &'a [TrackPatternData],
    /// The take runs on to the record head. Not when a later launch (or a
    /// hand-back to the arrangement) took the lane, nor when it overdubs what
    /// the lane plays: what follows its notes is then not its to cover.
    pub growing: bool,
}

/// The provisional state of the running capture (spec 3.2), borrowed.
pub struct PendingCapture<'a> {
    /// Arrangement beat corresponding to scheduler/record-clock beat zero.
    pub origin_beat: f64,
    pub lanes: Vec<PendingCaptureLane<'a>>,
    /// Captured SCENE launches as `(start-beat, scene)`, beat-ordered; no
    /// scene where the performer handed the lane back to the arrangement.
    pub scene_events: Vec<(f64, Option<usize>)>,
    /// What each captured launch put on each TRACK lane, as
    /// `(start-beat, track, pattern)`, beat-ordered. A track launch
    /// contributes its own overrides; a scene launch expands to the scene's
    /// cell pattern on every lane it claims — the clips underneath a
    /// captured scene change are what the splice will actually write, so
    /// they are what the feedback has to show. No pattern where the lane
    /// went back to the arrangement: it only ends the launch before it.
    pub track_events: Vec<(f64, usize, Option<PatternId>)>,
    /// What each captured scene launch put on each clip-bearing rack's lane,
    /// as `(start-beat, group id, rack clip)`, beat-ordered: the pointer read
    /// when the launch became audible (None: the rack is silent there).
    /// These are the rack-lane clips the stop-commit will write
    /// (docs/arrangement-rack-lanes-spec.md §4).
    pub rack_events: Vec<(f64, u64, Option<RackClipId>)>,
}

impl App {
    /// Whether a capture take is staging provisional content. The one
    /// boolean an idle frame pays (spec 3.3).
    pub fn pending_capture_active(&self) -> bool {
        self.song_capture_take.is_some()
    }

    /// The record head in the capture's beat domain: the latency-compensated
    /// record clock (the same clock take notes and immediate launches are
    /// stamped on), clamped to the published song position so a provisional
    /// clip never draws ahead of the playhead the lanes render (spec 3.2).
    /// `None` when the record clock has no anchor yet.
    pub fn pending_capture_head_beat(&self) -> Option<f64> {
        let timeline_start = self.song_capture_take.as_ref()?.timeline_start_beat();
        let head = self
            .state
            .record_beats_at_instant(std::time::Instant::now())
            .map(|raw| (timeline_start + raw).max(0.0))
            .or_else(|| self.state.song_position_beats())?;
        Some(match self.state.song_position_beats() {
            Some(position) => head.min(position),
            None => head,
        })
    }

    /// Run `f` against the provisional capture state, cloning it only to
    /// merge an overdub (see the module docs).
    /// `None` — and `f` never runs — unless a capture take is active, so the
    /// common path pays one boolean (spec 3.3) and every capture exit path
    /// (stop, cancel, failure) clears the surface by construction: all three
    /// drop `song_capture_take`.
    pub fn with_pending_capture<R>(&self, f: impl FnOnce(PendingCapture<'_>) -> R) -> Option<R> {
        let take = self.song_capture_take.as_ref()?;
        let mut ordered: Vec<&super::song_capture::CaptureLaunchEvent> =
            take.events().iter().collect();
        // Stable, so launches sharing a boundary keep their application
        // order — the same tie-break the stop-commit's `consolidate` uses.
        ordered.sort_by(|a, b| {
            a.beat
                .partial_cmp(&b.beat)
                .expect("capture beats are finite")
        });
        let mut scene_events = Vec::new();
        let mut track_events = Vec::new();
        let mut rack_events = Vec::new();
        // The state capture STARTED in. It only becomes arrangement content
        // when there is no committed song — the stop-commit then splices
        // from beat zero rather than from the first launch — so drawing it
        // otherwise would paint over the pre-existing arrangement with
        // something the commit will never write.
        if take.whole_song() {
            let initial = take.initial();
            scene_events.push((0.0, Some(initial.scene)));
            for (group_id, rack_clip) in &initial.rack_clips {
                rack_events.push((0.0, *group_id, *rack_clip));
            }
            for track in 0..self.tracks.len() {
                let pattern = initial
                    .overrides
                    .iter()
                    .find(|(over, _)| *over == track)
                    .map(|(_, pattern)| *pattern)
                    .or_else(|| self.state.scene_track_pattern_id(initial.scene, track));
                if let Some(pattern) = pattern {
                    track_events.push((0.0, track, Some(pattern)));
                }
            }
        }
        // Which lanes each event took, and when.
        let mut claims: Vec<(f64, Vec<usize>)> = Vec::new();
        for event in ordered {
            match &event.kind {
                CaptureLaunchKind::Scene { scene, rack_clips, except } => {
                    scene_events.push((event.beat, Some(*scene)));
                    for (group_id, rack_clip) in rack_clips {
                        rack_events.push((event.beat, *group_id, *rack_clip));
                    }
                    // A scene launch claims every lane, takes included
                    // (song_capture.rs `consolidate`), so the provisional
                    // overlay paints the scene over a take lane too — what
                    // the performer hears from the launch beat onward.
                    for track in (0..self.tracks.len()).filter(|track| !except.contains(track)) {
                        if let Some(pattern) = self.state.scene_track_pattern_id(*scene, track) {
                            track_events.push((event.beat, track, Some(pattern)));
                        }
                    }
                    claims.push((event.beat, (0..self.tracks.len())
                        .filter(|track| !except.contains(track))
                        .collect()));
                }
                CaptureLaunchKind::Tracks { overrides } => {
                    for (track, pattern) in overrides {
                        track_events.push((event.beat, *track, Some(*pattern)));
                    }
                    claims.push((event.beat, overrides.iter().map(|(track, _)| *track).collect()));
                }
                CaptureLaunchKind::Release { tracks, racks, scene } => {
                    if *scene {
                        scene_events.push((event.beat, None));
                    }
                    track_events.extend(tracks.iter().map(|track| (event.beat, *track, None)));
                    rack_events.extend(racks.iter().map(|group_id| (event.beat, *group_id, None)));
                    claims.push((event.beat, tracks.clone()));
                }
            }
        }
        let recorded: Vec<(usize, &PendingTakeLane)> = self
            .take_recording
            .as_ref()
            .map(|session| session.pending_lanes().collect())
            .unwrap_or_default();
        let overdubbed = self.overdub_preview(take, &recorded);
        let lanes = recorded
            .iter()
            .enumerate()
            .map(|(index, &(track, lane))| {
                let superseded = claims
                    .iter()
                    .any(|(beat, tracks)| *beat > lane.punch_in_beat && tracks.contains(&track));
                let merged = overdubbed.get(index).and_then(Option::as_ref);
                let drawn = merged.unwrap_or(lane);
                PendingCaptureLane {
                    track,
                    punch_in_beat: drawn.punch_in_beat,
                    step_beats: drawn.step_beats,
                    max_end_steps: drawn.max_end_steps,
                    chunks: &drawn.chunks,
                    growing: !superseded && merged.is_none(),
                }
            })
            .collect();
        Some(f(PendingCapture {
            origin_beat: take.timeline_start_beat(),
            lanes,
            scene_events,
            track_events,
            rack_events,
        }))
    }

    /// With the transport's `+` on, each of `recorded` as the stop-commit
    /// will write it were the capture to stop after the last note and launch:
    /// mixed with the notes its lane plays. `None` for a lane with nothing to mix with
    /// from its punch-in on. Empty when nothing is mixed: overdub is off, or
    /// the arrangement does not compile (the commit reports that).
    fn overdub_preview(
        &self,
        take: &SongCaptureTake,
        recorded: &[(usize, &PendingTakeLane)],
    ) -> Vec<Option<PendingTakeLane>> {
        if recorded.is_empty() || !self.state.transport.take_overdub.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let scenes = self.state.capture_project_scenes();
        let base = self.state.committed_arrangement().unwrap_or_else(|| self.empty_arrangement());
        // Past the last launch too: one at the very end is not spliced in.
        let end_beat = recorded
            .iter()
            .map(|(_, lane)| lane.punch_out_beat())
            .chain(take.events().iter().map(|event| event.beat + 1.0))
            .fold(0.0, f64::max);
        let arrangement = match self.splice_capture(take, &base, &scenes, end_beat) {
            Ok(Some((_, spliced))) => spliced,
            Ok(None) => base,
            Err(_) => return Vec::new(),
        };
        let Ok(lanes) = take_overdub::playing_lanes(&arrangement, &scenes) else {
            return Vec::new();
        };
        recorded
            .iter()
            .map(|&(track, lane)| {
                let clips = lanes.get(track)?;
                clips
                    .iter()
                    .any(|clip| !clip.source.is_empty() && clip.end_beat > lane.punch_in_beat)
                    .then(|| take_overdub::overdub_lane(&arrangement, &scenes, clips, track, lane))
            })
            .collect()
    }
}
