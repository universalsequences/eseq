//! Arrangement-capture staging take (docs/song-mode-spec.md 7.4, 8, 10.3,
//! 10.4).
//!
//! While `ArrangementCapture` is active the control thread accumulates one
//! lightweight `CaptureLaunchEvent` per audible launch, observed at the
//! central `App::apply_pattern_launch` seam so UI, Lisp, MIDI, and keyboard
//! launches capture identically (spec 8.1). Every event carries the
//! authoritative audible beat: the scheduler-stamped grid deadline for
//! quantized launches (spec 8.3) or the scheduler's rendered-beat clock read
//! at application time for immediate ones (spec 8.2, never snapped) — both in
//! the same `rendered_beats` clock domain `quantized_launch::launch_deadline`
//! uses. The transport's selected arrangement start is added to those raw
//! clock beats, so events are stored directly in the authored song timeline.
//!
//! Stop consolidates the take per spec 10.4 (sort by audible beat, group per
//! boundary with scene-clears-overrides, drop adjacent identical states) and
//! commits it onto the stored **arrangement**
//! (docs/arrangement-lane-model-spec.md 9): scene launches become scene
//! events, per-track launches become clips, and the punch region is spliced
//! by ordinary clip trimming (`occlude_span`). One project mutation, one undo
//! entry. Overflow or any validation/compile failure leaves the previous
//! committed arrangement intact and surfaces an actionable error.

use std::collections::BTreeMap;

use crate::quantized_launch::PatternLaunchTarget;
use std::collections::BTreeSet;

use crate::sequencer::{
    insert_clip_sorted, insert_rack_clip_sorted, occlude_rack_span, occlude_span,
    stamped_clip_override, ArrClip, ClipId, PatternId, ProjectArrangement, ProjectScenes,
    ProjectSongTrackOverride, RackArrClip, RackClipId, SceneEvent, ScenePushPoint,
    ScenePushRegion, thin_scene_push_points,
};

use super::edit::finish_active_gesture;
use super::automation_record::AutomationPass;
use super::App;

/// One complete consolidated session state at a capture boundary
/// (spec 10.3). Overrides are kept sorted by track (BTreeMap iteration
/// order at construction), so duplicates are structurally impossible.
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedSongState {
    pub start_beat: f64,
    pub scene: usize,
    pub overrides: Vec<(usize, PatternId)>,
    /// Tracks the performer has launch authority over at this boundary
    /// (takes spec 9.4/10): a scene launch touches every track, a track
    /// launch adds its tracks. Lanes NOT here inherit the pre-existing
    /// arrangement's resolution at commit (capture runs on top of song
    /// playback, spec 9.3). All tracks when capturing from an empty song
    /// (the performer is the sole authority there).
    pub touched: std::collections::BTreeSet<usize>,
    /// The rack clip every clip-bearing rack played from this boundary
    /// (docs/arrangement-rack-lanes-spec.md §4), resolved when the launch
    /// became audible, never at Stop. `None` = the rack was silent.
    pub rack_clips: BTreeMap<u64, Option<RackClipId>>,
    /// Racks the performer has launch authority over, as `touched` is for
    /// tracks: a scene launch claims every rack it resolved.
    pub touched_racks: BTreeSet<u64>,
    /// The scene lane is the arrangement's again from this boundary (Back to
    /// Arrangement during the take), until the next scene launch.
    pub scene_released: bool,
}

/// The resolved launch identity of one captured event.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CaptureLaunchKind {
    /// A scene launch: sets the base scene and clears every override. It
    /// claims every lane, takes included (takes spec 10, rev 5) — pressing
    /// a scene stops whatever take the arrangement was playing there and
    /// plays the scene instead, from the launch beat onward.
    ///
    /// `rack_clips` is every clip-bearing rack's pointer in that scene at
    /// the moment the launch became audible. A rack clip launch repoints
    /// the scene and relaunches it, so it arrives here too, carrying the
    /// clip that was actually heard.
    ///
    /// `except` is the tracks the launch left alone: those held on the
    /// arrangement when Play launched the scene itself. It claims no lane
    /// there, so the capture writes the scene but none of their patterns.
    Scene {
        scene: usize,
        rack_clips: Vec<(u64, Option<RackClipId>)>,
        except: Vec<usize>,
    },
    /// A masked track-pattern launch: installs these per-track overrides.
    Tracks { overrides: Vec<(usize, PatternId)> },
    /// The performer handed these tracks (and racks) back to the
    /// arrangement: from here the capture writes nothing on their lanes, so
    /// what was arranged there, or silence, stays. `scene`: the scene lane
    /// too (the global Back to Arrangement).
    Release { tracks: Vec<usize>, racks: Vec<u64>, scene: bool },
}

/// One audible launch observed at the central seam, with its authoritative
/// absolute beat on the arrangement timeline.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CaptureLaunchEvent {
    pub(crate) beat: f64,
    pub(crate) kind: CaptureLaunchKind,
}

/// The control-side staging take (spec 10.3). The committed song is never
/// touched while this exists; Stop consolidates and commits it, Cancel
/// discards it.
pub struct SongCaptureTake {
    /// Arrangement beat corresponding to scheduler/record-clock beat zero.
    /// Adding this offset to recorded raw beats keeps a mid-song capture on
    /// the authored timeline.
    timeline_start_beat: f64,
    /// The resolved session state at capture start: the beat-zero row
    /// (spec 7.4.3).
    initial: CapturedSongState,
    /// True when capture began with NO committed song. The stop-commit then
    /// takes the `(None, _)` arm and splices from beat ZERO, so the initial
    /// state really does become arrangement content from bar 1 — which is
    /// what the provisional surface has to show
    /// (docs/realtime-arrangement-feedback-spec.md 3.2). With a committed
    /// song the splice starts at the first captured launch and everything
    /// before it is the pre-existing arrangement, already drawn as committed
    /// clips.
    whole_song: bool,
    events: Vec<CaptureLaunchEvent>,
    /// Scene push gestures performed during the take (epic eseq-vum0), in
    /// order; the last one is still open while the gesture is held.
    pushes: Vec<CapturedPush>,
    /// Moves whenever `pushes` changes, so the provisional push lane is
    /// republished only then.
    pushes_revision: u64,
    /// Knobs moved during the take, in order (`automation_record`).
    pub(super) automation: Vec<AutomationPass>,
    /// Moves whenever `automation` changes.
    pub(super) automation_revision: u64,
}

/// One scene push gesture as performed: absolute arrangement beats, the
/// value the gesture sent at each update, and its end once released.
#[derive(Clone, Debug, PartialEq)]
pub struct CapturedPush {
    pub target_scene: usize,
    pub points: Vec<ScenePushPoint>,
    pub end_beat: Option<f64>,
}

impl CapturedPush {
    /// The gesture's curve as a region over `[start, start + length)`:
    /// beats rebased to `start` and clamped inside, thinned to `tolerance`.
    /// Shared by the stop-commit and the live push lane, so what is shown
    /// while recording is what gets committed.
    pub fn region_curve(&self, start: f64, length: f64, tolerance: f32) -> Vec<ScenePushPoint> {
        let points: Vec<ScenePushPoint> = (self.points.iter())
            .map(|point| ScenePushPoint {
                beat: (point.beat - start).clamp(0.0, length),
                value: point.value,
            })
            .collect();
        thin_scene_push_points(&points, tolerance)
    }
}

/// One step of a performed scene push gesture, as the capture records it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ScenePushStep {
    Begin { target_scene: usize, value: f32 },
    Value(f32),
    End,
}

/// Curve thinning tolerance for recorded pushes, in push amount (0..1).
const PUSH_THIN_TOLERANCE: f32 = 0.002;

impl SongCaptureTake {
    #[cfg(test)]
    pub(crate) fn push_event(&mut self, event: CaptureLaunchEvent) {
        self.events.push(event);
    }

    pub(crate) fn event_count(&self) -> usize {
        self.events.len()
    }

    pub(crate) fn timeline_start_beat(&self) -> f64 {
        self.timeline_start_beat
    }

    pub(crate) fn initial(&self) -> &CapturedSongState {
        &self.initial
    }

    pub(crate) fn whole_song(&self) -> bool {
        self.whole_song
    }

    /// The launches captured so far, for the provisional read surface
    /// (docs/realtime-arrangement-feedback-spec.md 3.2).
    pub(crate) fn events(&self) -> &[CaptureLaunchEvent] {
        &self.events
    }
}

/// Consolidate a take into the final row states (spec 10.4): stable-sort by
/// audible beat, group events sharing one boundary (scene launch clears
/// overrides before that boundary's track launches consolidate, regardless
/// of input order), then drop adjacent identical states keeping the earlier
/// row.
fn consolidate(initial: &CapturedSongState, events: &[CaptureLaunchEvent]) -> Vec<CapturedSongState> {
    let mut sorted: Vec<&CaptureLaunchEvent> = events.iter().collect();
    // Stable: events at the same boundary keep their application order.
    sorted.sort_by(|a, b| a.beat.partial_cmp(&b.beat).expect("capture beats are finite"));

    let mut rows: Vec<CapturedSongState> = vec![initial.clone()];
    let mut idx = 0;
    while idx < sorted.len() {
        let boundary = sorted[idx].beat;
        let mut end = idx;
        while end < sorted.len() && sorted[end].beat == boundary {
            end += 1;
        }
        let group = &sorted[idx..end];
        idx = end;

        let previous = rows.last().expect("rows always holds the initial state");
        // Spec 10.4: an audible scene launch clears all overrides before the
        // boundary's track launches consolidate — the LAST scene launch in
        // the group provides the base, and every track launch in the group
        // applies on top, regardless of input-event ordering.
        let last_scene = group
            .iter()
            .rev()
            .find_map(|event| match &event.kind {
                CaptureLaunchKind::Scene { scene, rack_clips, except } => Some((*scene, rack_clips, except)),
                CaptureLaunchKind::Tracks { .. } | CaptureLaunchKind::Release { .. } => None,
            });
        let mut scene_released = previous.scene_released && last_scene.is_none();
        let mut touched = previous.touched.clone();
        let mut touched_racks = previous.touched_racks.clone();
        let rack_clips = match last_scene {
            Some((_, launched, _)) => {
                touched_racks.extend(launched.iter().map(|(group_id, _)| *group_id));
                launched.iter().copied().collect()
            }
            None => previous.rack_clips.clone(),
        };
        let (scene, mut overrides) = match last_scene.map(|(scene, _, except)| (scene, except)) {
            Some((scene, except)) => {
                // A scene launch claims EVERY lane (takes spec 10, rev 5),
                // takes included: the launch stops the take and the scene
                // plays. Only lanes from the launch beat ONWARD are
                // affected — the splice's left edge is the launch, so the
                // part of a take before it is untouched.
                touched.extend((0..crate::sequencer::MAX_TRACKS).filter(|track| !except.contains(track)));
                (scene, BTreeMap::new())
            }
            None => (
                previous.scene,
                previous.overrides.iter().copied().collect::<BTreeMap<_, _>>(),
            ),
        };
        for event in group {
            match &event.kind {
                CaptureLaunchKind::Tracks { overrides: pairs } => {
                    for (track, pattern) in pairs {
                        overrides.insert(*track, *pattern);
                        touched.insert(*track);
                    }
                }
                CaptureLaunchKind::Release { tracks, racks, scene } => {
                    for track in tracks {
                        overrides.remove(track);
                        touched.remove(track);
                    }
                    for rack in racks {
                        touched_racks.remove(rack);
                    }
                    scene_released |= scene;
                }
                CaptureLaunchKind::Scene { .. } => {}
            }
        }
        let state = CapturedSongState {
            start_beat: boundary,
            scene,
            overrides: overrides.into_iter().collect(),
            touched,
            rack_clips,
            touched_racks,
            scene_released,
        };
        if boundary <= 0.0 {
            // A launch audible exactly at the capture start replaces the
            // beat-zero row's state.
            *rows.last_mut().expect("rows is non-empty") = CapturedSongState {
                start_beat: 0.0,
                ..state
            };
        } else {
            rows.push(state);
        }
    }

    // Spec 7.4.6/10.4.4: repeated identical states produce no row. The
    // earlier row survives, mirroring `ProjectSong::normalize`. Authority
    // (`touched`) participates in identity: relaunching the current scene
    // during capture-on-playback audibly takes the lanes over (takes spec
    // 9.3/10) even though scene+overrides look unchanged.
    rows.dedup_by(|later, earlier| {
        earlier.scene == later.scene
            && earlier.overrides == later.overrides
            && earlier.touched == later.touched
            && earlier.rack_clips == later.rack_clips
            && earlier.touched_racks == later.touched_racks
            && earlier.scene_released == later.scene_released
    });
    rows
}

impl App {
    /// Begin the staging take at capture start (spec 7.4.1-7.4.3): clear any
    /// previous failure state, establish which arrangement beat corresponds
    /// to scheduler beat zero, and record the current RESOLVED session state
    /// (current scene plus current track overrides) as the baseline row.
    /// The committed song is untouched.
    pub(crate) fn begin_song_capture_take(&mut self, timeline_start_beat: f64) {
        self.song_capture_failed = false;
        self.song_capture_error = None;
        // A stale overflow left over from earlier song playback must not
        // fail this capture: the flag is sticky, so drain it now.
        let _ = self.state.song_playback().take_notice_overflow();
        let scenes = self.state.capture_project_scenes();
        let overrides = scenes
            .track_overrides
            .iter()
            .enumerate()
            .filter_map(|(track, over)| over.map(|id| (track, id)))
            .collect();
        debug_assert!(timeline_start_beat.is_finite() && timeline_start_beat >= 0.0);
        // With a committed song, capture runs ON TOP of song playback
        // (takes spec 9.3): the song keeps launch authority until the
        // performer touches a lane, so the initial state starts untouched.
        // Recording from an empty song keeps the performer as sole
        // authority (every lane touched — the pre-spec whole-song capture).
        let whole_song = self.state.committed_song().is_none();
        let touched: std::collections::BTreeSet<usize> = if whole_song {
            (0..self.tracks.len()).collect()
        } else {
            std::collections::BTreeSet::new()
        };
        let rack_clips: BTreeMap<u64, Option<RackClipId>> =
            scene_rack_pointers(&scenes, scenes.current_scene).into_iter().collect();
        let touched_racks = if whole_song {
            rack_clips.keys().copied().collect()
        } else {
            BTreeSet::new()
        };
        self.song_capture_take = Some(SongCaptureTake {
            timeline_start_beat,
            whole_song,
            initial: CapturedSongState {
                start_beat: 0.0,
                scene: scenes.current_scene,
                overrides,
                touched,
                rack_clips,
                touched_racks,
                scene_released: false,
            },
            events: Vec::new(),
            pushes: Vec::new(),
            // Seeded apart per take (`pending_revision` moves when one
            // begins), so a take started inside one UI tick of the last
            // never matches its published revision.
            pushes_revision: self.pending_revision << 32,
            automation: Vec::new(),
            automation_revision: self.pending_revision << 32,
        });
        // Take recording rides the same capture pass (takes spec 8.2): one
        // transport gesture, two streams, one commit. Same timeline offset.
        self.take_recording = Some(super::take_recording::TakeRecordingSession::new(
            timeline_start_beat,
            self.tracks.len(),
        ));
        // Armed audio tracks record their inputs over the same pass
        // (audio-tracks spec §12.7).
        self.begin_audio_takes();
        // Session audio clips launched over the pass print as regions.
        self.begin_clip_capture(timeline_start_beat);
        // So do combos launched and recalled, and the slices sequencers
        // fire (docs/combo-recording-spec.md).
        self.begin_combo_capture();
        // A new take is new provisional content: a capture started in the
        // same tick another ended must not show the old one's.
        self.pending_revision = self.pending_revision.wrapping_add(1);
    }

    /// Discard the staging take (Cancel, spec 7.4.8). The committed song is
    /// preserved by construction: the take never touched it.
    pub(crate) fn discard_song_capture_take(&mut self) {
        self.song_capture_take = None;
        // Pending take content lives in detached buffers (takes spec 8.5
        // Cancel): dropping it touches neither the pattern pool nor the song.
        self.take_recording = None;
        self.discard_audio_takes();
        self.discard_clip_capture();
        self.discard_combo_capture();
        self.pending_revision = self.pending_revision.wrapping_add(1);
    }

    /// Record one successful audible launch. Called from
    /// `App::apply_pattern_launch` only (the central seam, spec 8.1/14.4);
    /// no-op unless a take is active. `audible_beats` is in the scheduler's
    /// rendered-beat clock domain; the capture's timeline offset translates
    /// it to an absolute arrangement beat.
    pub(crate) fn record_song_capture_launch(
        &mut self,
        target: &PatternLaunchTarget,
        audible_beats: f64,
    ) {
        // Resolve the launch identity before mutably borrowing the take:
        // a SceneTracks launch installs the target scene's cell patterns as
        // overrides (see `ProjectScenes::launch_scene_tracks`).
        let kind = match target {
            PatternLaunchTarget::Scene { scene } => CaptureLaunchKind::Scene {
                scene: *scene,
                rack_clips: self
                    .state
                    .with_scenes(|scenes| scene_rack_pointers(scenes, *scene)),
                except: Vec::new(),
            },
            PatternLaunchTarget::SceneTracks { scene, tracks } => CaptureLaunchKind::Tracks {
                overrides: tracks
                    .iter()
                    .filter_map(|track| {
                        self.state
                            .scene_track_pattern_id(*scene, *track)
                            .map(|id| (*track, id))
                    })
                    .collect(),
            },
            // An override launch names its pattern directly — no cell
            // resolution (the cell was deliberately left untouched).
            PatternLaunchTarget::TrackPattern { track, pattern } => CaptureLaunchKind::Tracks {
                overrides: vec![(*track, PatternId(*pattern))],
            },
            // A capture has no "lane stops here" event, so the clip stop is
            // refused while a take is active (`clear-scene-cell :stop`); one
            // queued before the take began applies unrecorded.
            PatternLaunchTarget::TrackStop { .. } => return,
        };
        let Some(take) = self.song_capture_take.as_mut() else {
            return;
        };
        take.events.push(CaptureLaunchEvent {
            beat: (take.timeline_start_beat + audible_beats).max(0.0),
            kind,
        });
        // The second writer of provisional content (spec 3.3).
        self.pending_revision = self.pending_revision.wrapping_add(1);
    }

    /// Record what the performer had launched before the capture began, from
    /// the capture's start: those lanes play the launches, not the
    /// arrangement, so the pass has to write them. A no-op once Play's own
    /// scene launch has been recorded, which claims the same lanes.
    pub(crate) fn capture_standing_launches(&mut self, raw_beats: f64) {
        let Some(take) = self.song_capture_take.as_ref() else {
            return;
        };
        if take.event_count() > 0 {
            return;
        }
        let beat = (take.timeline_start_beat + raw_beats).max(0.0);
        let latched = self.state.song_manual_latch_mask();
        let scene = self.state.song_scene_latch().then(|| self.state.current_scene_index());
        let mut except = Vec::new();
        let mut overrides = Vec::new();
        for track in 0..self.tracks.len() {
            if track >= 64 || latched >> track & 1 == 0 {
                except.push(track);
                continue;
            }
            // Its rack's clip carries a member, as for any launch.
            if self.state.with_scenes(|scenes| scenes.rack_member_slot(track).is_some()) {
                continue;
            }
            let cell = scene.and_then(|scene| self.state.scene_track_pattern_id(scene, track));
            match self.state.effective_track_pattern_id(track) {
                Some(pattern) if Some(pattern) != cell => overrides.push((track, pattern)),
                // Stopped by hand: the scene's pattern is not what sounds.
                None if cell.is_some() => except.push(track),
                _ => {}
            }
        }
        let mut kinds = Vec::new();
        if let Some(scene) = scene {
            let rack_clips = self.launched_rack_clips(scene, &except);
            kinds.push(CaptureLaunchKind::Scene { scene, rack_clips, except });
        }
        if !overrides.is_empty() {
            kinds.push(CaptureLaunchKind::Tracks { overrides });
        }
        if kinds.is_empty() {
            return;
        }
        if let Some(take) = self.song_capture_take.as_mut() {
            take.events.extend(kinds.into_iter().map(|kind| CaptureLaunchEvent { beat, kind }));
        }
        self.pending_revision = self.pending_revision.wrapping_add(1);
    }

    /// Scene `scene`'s rack clips, without the racks whose members are all
    /// in `except`.
    fn launched_rack_clips(&self, scene: usize, except: &[usize]) -> Vec<(u64, Option<RackClipId>)> {
        let mut rack_clips = self.state.with_scenes(|scenes| scene_rack_pointers(scenes, scene));
        rack_clips.retain(|(group_id, _)| {
            !self.groups.iter().any(|group| {
                group.id == *group_id
                    && !group.members.is_empty()
                    && group.members.iter().all(|member| except.contains(member))
            })
        });
        rack_clips
    }

    /// Record Play's own launch of `scene` with the `held` tracks left out,
    /// in place of the events past `events_before` (the track launches that
    /// made it audible). A rack held as a whole keeps its lane too.
    pub(crate) fn capture_scene_launch_except(&mut self, scene: usize, held: Vec<usize>, events_before: usize) {
        let rack_clips = self.launched_rack_clips(scene, &held);
        let Some(take) = self.song_capture_take.as_mut() else {
            return;
        };
        take.events.truncate(events_before);
        take.events.push(CaptureLaunchEvent {
            beat: take.timeline_start_beat,
            kind: CaptureLaunchKind::Scene { scene, rack_clips, except: held },
        });
        self.pending_revision = self.pending_revision.wrapping_add(1);
    }

    /// Observe a scene push gesture step (epic eseq-vum0) at the record
    /// clock's "now". No-op unless a capture take is active.
    pub(crate) fn observe_scene_push(&mut self, step: ScenePushStep) {
        let Some(take) = self.song_capture_take.as_ref() else {
            return;
        };
        // A repeated value adds nothing to the curve: skip it before reading
        // the clock.
        if let ScenePushStep::Value(value) = step {
            let last = take.pushes.last().filter(|push| push.end_beat.is_none());
            let last_value = last.and_then(|push| push.points.last()).map(|point| point.value);
            if last_value == Some(value.clamp(0.0, 1.0)) {
                return;
            }
        }
        let raw = self.state.record_beats_now();
        self.record_scene_push_at(step, raw);
    }

    /// The take's scene pushes so far with their revision (`None` with no
    /// capture take): what the push lane shows while the take records.
    pub fn pending_scene_pushes(&self) -> Option<(u64, &[CapturedPush])> {
        let take = self.song_capture_take.as_ref()?;
        Some((take.pushes_revision, &take.pushes))
    }

    /// Record `step` at record-clock beat `raw_beats`. A begin closes an
    /// unreleased earlier gesture; a value or end without an open gesture
    /// (one begun before the take) is ignored.
    pub(crate) fn record_scene_push_at(&mut self, step: ScenePushStep, raw_beats: f64) {
        let Some(take) = self.song_capture_take.as_mut() else {
            return;
        };
        let beat = (take.timeline_start_beat + raw_beats.max(0.0)).max(0.0);
        let open = take.pushes.last_mut().filter(|push| push.end_beat.is_none());
        // Only a step that changes `pushes` moves the revision: a value or
        // end for a gesture begun before the take is ignored outright.
        if open.is_none() && !matches!(step, ScenePushStep::Begin { .. }) {
            return;
        }
        take.pushes_revision = take.pushes_revision.wrapping_add(1);
        // The record clock is re-anchored by every audio callback, so a step
        // can read slightly earlier than the one before it. A curve must run
        // forward (the arrangement refuses it otherwise), so hold it there.
        let beat = (open.as_ref())
            .and_then(|push| push.points.last())
            .map_or(beat, |last| beat.max(last.beat));
        match step {
            ScenePushStep::Begin { target_scene, value } => {
                if let Some(open) = open {
                    open.end_beat = Some(beat);
                }
                take.pushes.push(CapturedPush {
                    target_scene,
                    points: vec![ScenePushPoint { beat, value: value.clamp(0.0, 1.0) }],
                    end_beat: None,
                });
            }
            ScenePushStep::Value(value) => {
                if let Some(open) = open {
                    open.points.push(ScenePushPoint { beat, value: value.clamp(0.0, 1.0) });
                }
            }
            ScenePushStep::End => {
                if let Some(open) = open {
                    open.end_beat = Some(beat);
                }
            }
        }
    }

    /// Observe a manual CLIP launch (the mixer clip grid's per-track
    /// pattern launch, which does not route through `apply_pattern_launch`):
    /// latch the lane (takes spec 10) and record the capture event. A clip
    /// launch is the intentional way to take a lane over — it claims the
    /// lane even when it is playing a take.
    pub fn observe_manual_clip_launch(&mut self, track: usize, pattern_id: PatternId) {
        // A launch ends the track's hold on the arrangement.
        self.clear_arrangement_hold(track);
        if self.song_playback_authority_active() {
            self.state.latch_song_manual_override([track]);
        }
        let Some(take) = self.song_capture_take.as_mut() else {
            return;
        };
        let beat = self.state.record_beats_now();
        take.events.push(CaptureLaunchEvent {
            beat: (take.timeline_start_beat + beat).max(0.0),
            kind: CaptureLaunchKind::Tracks {
                overrides: vec![(track, pattern_id)],
            },
        });
        // Same event list as `record_song_capture_launch`, so the same
        // counter: leaving it out would freeze the provisional surface after
        // a manual clip launch.
        self.pending_revision = self.pending_revision.wrapping_add(1);
    }

    /// Record that the performer handed `tracks` back to the arrangement
    /// (their lit override tile, or Back to Arrangement for all of them and
    /// the `scene`): what the capture was writing there ends now, as what
    /// was sounding does. Call once their latch is cleared. No-op unless a
    /// capture take is active.
    pub(crate) fn observe_arrangement_release(&mut self, tracks: Vec<usize>, scene: bool) {
        if self.song_capture_take.is_none() || tracks.is_empty() && !scene {
            return;
        }
        // A rack's lane plays all its members: it ends with the last one.
        let latched = self.state.song_manual_latch_mask();
        let racks = (self.groups.iter())
            .filter(|group| {
                group.members.iter().any(|member| tracks.contains(member))
                    && (group.members.iter()).all(|&member| member >= 64 || latched >> member & 1 == 0)
            })
            .map(|group| group.id)
            .collect();
        let raw_beats = self.state.record_beats_now();
        let Some(take) = self.song_capture_take.as_mut() else {
            return;
        };
        take.events.push(CaptureLaunchEvent {
            beat: (take.timeline_start_beat + raw_beats).max(0.0),
            kind: CaptureLaunchKind::Release { tracks, racks, scene },
        });
        self.pending_revision = self.pending_revision.wrapping_add(1);
    }

    /// Stop-commit (spec 7.4.7/10.4, lane spec 9): decompose the consolidated
    /// take into scene events and clips and splice them into the committed
    /// **arrangement** (one project mutation, one undo entry).
    /// `end_raw_beats` is the record-clock beat at Stop — the same clock the
    /// events were recorded against. On any failure the previous committed
    /// arrangement is intact, the failure state is latched for the
    /// `song-capture-failed` / `song-capture-error` bindings, and the launch
    /// take is discarded. Any RECORDED take content survives a failed commit:
    /// the pending session stays in `take_recording` (a failed Stop must not
    /// silently destroy the performance) until it is explicitly discarded
    /// (Cancel) or replaced by the next capture.
    pub(crate) fn finish_song_capture_take(
        &mut self,
        end_raw_beats: f64,
    ) -> Result<String, String> {
        let take_timeline_start =
            self.song_capture_take.as_ref().map_or(0.0, |take| take.timeline_start_beat);
        // Knobs still held are let go at Stop.
        if let Some(take) = self.song_capture_take.as_ref() {
            let end = take.timeline_start_beat + end_raw_beats;
            self.release_automation_at(true, end);
        }
        // Audio takes stop with the pass whatever becomes of its launches
        // and notes; their regions land as their own edit once written.
        self.finish_audio_takes();
        let mut result = self.try_finish_song_capture_take(end_raw_beats);
        // What the session clips played lands as its own edit.
        let printed = match self.finish_clip_capture(end_raw_beats) {
            Ok(message) => message,
            Err(error) => Some(format!("Clips were not recorded: {error}")),
        };
        if let Some(message) = printed {
            self.set_status(message);
        }
        // So does what was played through combos: references, not audio.
        let combo_end = take_timeline_start + end_raw_beats;
        match self.finish_combo_capture(combo_end) {
            // The pass's own report is the status the caller shows: a
            // pass of combos alone did change the arrangement.
            Ok(Some(message)) => {
                result = result.map(|status| {
                    if status.contains("no launches captured") { message } else { format!("{status}; {message}") }
                });
            }
            Ok(None) => {}
            Err(error) => self.set_status(format!("Combos were not recorded: {error}")),
        }
        self.song_capture_take = None;
        if result.is_ok() {
            self.take_recording = None;
        }
        self.pending_revision = self.pending_revision.wrapping_add(1);
        if let Err(error) = &result {
            self.song_capture_failed = true;
            self.song_capture_error = Some(error.clone());
        }
        result
    }

    fn try_finish_song_capture_take(&mut self, end_raw_beats: f64) -> Result<String, String> {
        let Some(take) = self.song_capture_take.take() else {
            return Err("no arrangement-capture take is active".to_string());
        };
        // Pending take-recording lanes commit together with the launch
        // splice as one undo entry (takes spec 8.2/8.5). The session itself
        // stays in `self.take_recording` until the commit is certain: draining
        // it up front would destroy the recorded performance on every failure
        // path below.
        let has_pending_takes = self
            .take_recording
            .as_ref()
            .is_some_and(|session| session.has_pending_content());
        // Spec 10.3: a lost notice means the take may be incomplete; it must
        // never be committed.
        if self.state.song_playback().take_notice_overflow() {
            return Err(
                "capture events were lost (notice channel overflow); the take was not \
                 committed, the previous song is unchanged and any recorded notes are \
                 kept pending"
                    .to_string(),
            );
        }
        let end_beat = (take.timeline_start_beat + end_raw_beats).max(0.0);
        let previous = self.state.committed_arrangement();
        let scenes = self.state.capture_project_scenes();
        // Capture is one code path (empty-arrangement spec 6): a [P, Q)
        // splice into the arrangement that exists — including the empty one,
        // where the splice lands on a blank timeline. A capture running past
        // the end auto-extends it (spec 5.6).
        let base = previous
            .clone()
            .unwrap_or_else(|| self.empty_arrangement());
        let mut push_error: Option<String> = None;
        let arrangement = match self.splice_capture(&take, &base, &scenes, end_beat)? {
            None => {
                // No launches performed: nothing to splice; the committed
                // arrangement is untouched (spec 9.1) — unless takes were
                // recorded, in which case they paint onto it unchanged.
                if !has_pending_takes && take.automation.is_empty() {
                    return Ok(
                        "Arrangement capture ended: no launches captured; the committed \
                         song is unchanged"
                            .to_string(),
                    );
                }
                base
            }
            Some((punch_in, mut arrangement)) => {
                // Pushes the arrangement would refuse are dropped on their
                // own: they must not take the recording down with them.
                let mut pushed = arrangement.clone();
                match splice_captured_pushes(&mut pushed, &take.pushes, punch_in, end_beat)
                    .and_then(|()| pushed.validate_scene_pushes(scenes.scenes.len()))
                {
                    Ok(()) => arrangement = pushed,
                    Err(error) => push_error = Some(error),
                }
                arrangement
            }
        };

        if !has_pending_takes {
            let before = previous;
            let mut arrangement = arrangement;
            self.commit_automation(&mut arrangement, &take.automation, end_beat, &mut push_error);
            self.commit_arrangement_edit("Capture arrangement", before, Some(arrangement))
                .map_err(|error| format!("the captured take could not be committed: {error}"))?;
            let row_count = self
                .state
                .committed_song()
                .map(|song| song.rows.len())
                .unwrap_or(0);
            let end = self
                .state
                .committed_arrangement()
                .map(|arrangement| arrangement.end_beat)
                .unwrap_or(0.0);
            return Ok(with_push_error(
                format!("Arrangement capture committed: {row_count} row(s), end beat {end:.3}"),
                push_error,
            ));
        }
        // Everything fallible that does NOT need the recorded notes is done:
        // drain the session only now, and hand it back if the commit fails.
        let Some(session) = self.take_recording.take() else {
            return Err("the recorded takes are no longer available".to_string());
        };
        // `register_pending_takes` moves the chunks into the pattern pool and
        // the commit's rollback drops them again, so hold a restore copy: a
        // failed commit rolls the project back, and the performance has to
        // survive with it (takes spec 8.5 — only Cancel discards notes).
        let restore = session.clone();
        let pending = session.into_pending();
        match self.commit_capture_with_takes(
            arrangement,
            previous,
            pending,
            (&take.automation, end_beat),
            &mut push_error,
        ) {
            Ok(status) => Ok(with_push_error(status, push_error)),
            Err(error) => {
                self.take_recording = Some(restore);
                Err(error)
            }
        }
    }

    /// `base` with `take`'s launches spliced in up to `end_beat`, and the beat
    /// the splice starts at; `None` when nothing was launched or pushed before
    /// then. Shared by the stop-commit and the overdub preview.
    pub(super) fn splice_capture(
        &self,
        take: &SongCaptureTake,
        base: &ProjectArrangement,
        scenes: &ProjectScenes,
        end_beat: f64,
    ) -> Result<Option<(f64, ProjectArrangement)>, String> {
        let captured = consolidate(&take.initial, &take.events);

        // Punch region (takes spec 9.1): `P` is the first captured launch —
        // hitting record and listening before the first launch must not erase
        // the head of the song — and `Q` is the Stop beat. Recording over an
        // empty project keeps the whole-song commit (spec 9.3: "record from an
        // empty song"), which is the same splice over `[0, Q)` onto an empty
        // arrangement.
        // A scene push is performance too: a take of nothing but pushes
        // punches in at the first one.
        let punch_in = take
            .events
            .iter()
            // Handing a lane back before launching anything writes nothing.
            .filter(|event| !matches!(event.kind, CaptureLaunchKind::Release { .. }))
            .map(|event| event.beat)
            .chain(take.pushes.iter().filter_map(|push| push.points.first().map(|point| point.beat)))
            .min_by(|a, b| a.partial_cmp(b).expect("capture beats are finite"));

        // The beats the performer changed SCENE at. Consolidated states carry
        // a scene at every boundary (a track launch inherits the previous
        // one), so only the launch stream can say where a scene *event*
        // belongs — writing one at a track launch would move the backdrop
        // under every lane the performer never touched.
        let scene_launch_beats: Vec<f64> = take
            .events
            .iter()
            .filter(|event| matches!(event.kind, CaptureLaunchKind::Scene { .. }))
            .map(|event| event.beat)
            .collect();

        // A zero-length punch region (`Q <= P` — Stop on the very beat of
        // the first launch) captures nothing splicable; committing it would
        // write a stray scene event with no audible span behind it.
        let punch_in = punch_in.filter(|punch_in| end_beat > *punch_in);
        let Some(punch_in) = punch_in else {
            return Ok(None);
        };
        let arrangement = self.spliced_arrangement(
            base,
            scenes,
            &captured,
            &scene_launch_beats,
            punch_in,
            end_beat,
        )?;
        Ok(Some((punch_in, arrangement)))
    }

    /// Splice the consolidated capture into `previous` over `[P, Q)` (lane
    /// spec 9, takes spec 9.2).
    ///
    /// The region boundaries are the punch region: `P` is the first captured
    /// launch's audible beat, `Q` the Stop beat (never before `P`). Everything
    /// outside `[P, Q)` is left untouched — including clips the region only
    /// clips into, which `occlude_span` trims and re-stamps exactly as any
    /// other write op does, so the pre-existing arrangement resumes at `Q`
    /// with its phase intact. No restore rows are constructed.
    fn spliced_arrangement(
        &self,
        previous: &ProjectArrangement,
        scenes: &ProjectScenes,
        captured: &[CapturedSongState],
        scene_launch_beats: &[f64],
        punch_in: f64,
        stop_beat: f64,
    ) -> Result<ProjectArrangement, String> {
        let punch_out = stop_beat.max(punch_in);
        // The captured state governing `P`, re-based to start exactly there,
        // plus every later captured state inside the region. Row zero of
        // `captured` always exists, so a governing state is guaranteed.
        let governing = captured
            .iter()
            .rposition(|state| state.start_beat <= punch_in)
            .expect("captured states always include a beat-zero state");
        let mut states: Vec<CapturedSongState> = Vec::new();
        for (idx, state) in captured.iter().enumerate().skip(governing) {
            let start_beat = if idx == governing {
                punch_in
            } else {
                state.start_beat
            };
            if start_beat > 0.0 && start_beat >= punch_out {
                // A launch audible at or after the Stop boundary was never
                // part of the audible performance: drop it.
                continue;
            }
            states.push(CapturedSongState {
                start_beat,
                ..state.clone()
            });
        }
        let mut arrangement = previous.clone();
        arrangement.end_beat = previous.end_beat.max(punch_out);
        Self::splice_scene_lane(
            &mut arrangement,
            previous,
            &states,
            scene_launch_beats,
            punch_out,
        );
        for track in 0..arrangement.track_lanes.len() {
            self.splice_captured_lane(
                &mut arrangement,
                scenes,
                track,
                &states,
                punch_out,
            )?;
        }
        let racks: BTreeSet<u64> = states
            .iter()
            .flat_map(|state| state.touched_racks.iter().copied())
            .collect();
        for group_id in racks {
            splice_captured_rack_lane(
                &mut arrangement,
                group_id,
                &states,
                punch_out,
            )?;
        }
        Ok(arrangement)
    }

    /// Write the captured scene *changes* onto the scene lane.
    ///
    /// A scene event is emitted only where the performance actually changed
    /// scene, so a capture of nothing but track launches leaves the scene lane
    /// alone. Pre-existing scene events are removed only from the first
    /// captured change onward: a scene launch claims every lane (takes spec
    /// 10), so from there the performance owns the backdrop, while before it
    /// the lanes the performer never touched must keep the scene changes they
    /// were playing. The performance owns it until `Q`, or until the
    /// performer hands the scene back (`scene_released`); there the
    /// pre-existing scene resumes.
    fn splice_scene_lane(
        arrangement: &mut ProjectArrangement,
        previous: &ProjectArrangement,
        states: &[CapturedSongState],
        scene_launch_beats: &[f64],
        punch_out: f64,
    ) {
        // Each span the performance owns: its scene changes, and its end.
        let mut spans: Vec<(Vec<SceneEvent>, f64)> = Vec::new();
        let mut owned = false;
        // The scene the ARRANGEMENT marks as the region opens — the baseline
        // the captured scene changes are measured against. `None` when the
        // region opens on an unscened span (empty-arrangement spec 4.1), so
        // the performance's first scene launch always differs and writes its
        // marker.
        let mut effective = states.first().and_then(|state| previous.scene_at_beat(state.start_beat));
        for state in states {
            if state.scene_released {
                if let Some((_, end)) = spans.last_mut().filter(|_| owned) {
                    *end = state.start_beat;
                }
                owned = false;
                effective = previous.scene_at_beat(state.start_beat);
                continue;
            }
            let launched = scene_launch_beats
                .iter()
                .any(|beat| *beat == state.start_beat);
            if launched && Some(state.scene) != effective {
                let event = SceneEvent {
                    start_beat: state.start_beat,
                    scene: state.scene,
                };
                match spans.last_mut().filter(|_| owned) {
                    Some((events, _)) => events.push(event),
                    None => spans.push((vec![event], punch_out)),
                }
                owned = true;
                effective = Some(state.scene);
            }
        }
        for (events, end) in spans {
            let start = events[0].start_beat;
            let last = events.last().map(|event| event.scene);
            let lane = &mut arrangement.scene_lane;
            lane.retain(|event| event.start_beat < start || event.start_beat >= end);
            lane.extend(events);
            // Restore event at the span's end: the pre-existing scene
            // resumes. It is omitted when the performance left that very
            // scene in effect — the lane holds changes only, and a redundant
            // event would re-anchor every backdrop lane's phase there (an
            // event's beat IS its phase anchor, spec 7). Resolved against
            // the ORIGINAL lane.
            if end < arrangement.end_beat {
                if let Some(scene) = previous.scene_at_beat(end) {
                    if Some(scene) != last && !lane.iter().any(|event| event.start_beat == end) {
                        lane.push(SceneEvent { start_beat: end, scene });
                    }
                }
            }
            lane.sort_by(|a, b| {
                a.start_beat
                    .partial_cmp(&b.start_beat)
                    .expect("scene event beats are finite")
            });
        }
    }

    /// Decompose one lane's captured launches into clips over `[T, Q)`, where
    /// `T` is the beat the performer first took the lane over (takes spec
    /// 9.2's "touched").
    ///
    /// An **untouched** lane is not written at all — no clip, no trim — so its
    /// pre-existing clips keep playing straight through the region. That is
    /// the whole inheritance rule, and under the clip-only model it needs no
    /// machinery at all: the clips that covered the region still cover it.
    ///
    /// A touched lane's launches become clips: each state's resolved source
    /// (the explicit launch else the captured scene's cell — a scene launch
    /// stamps every lane it claims) with the free-run offset
    /// `steps(beat) mod L` stamped (takes spec 7.2), opened where it first
    /// differs and closed where the lane changes again or at `Q`. The beat
    /// is the arrangement's own, wherever the capture started: launched
    /// lanes play anchored to song beat zero
    /// (`SongPlaybackRuntime::song_zero_clock_anchor`), and any other origin
    /// would play the recording back rotated. A state resolving to nothing (an empty scene cell) opens no clip: the
    /// lane is genuinely silent there. At `Q` the pre-existing clips resume
    /// — `occlude_span` left-trimmed and re-stamped whatever the region cut
    /// into, so nothing has to be materialized to restore them.
    fn splice_captured_lane(
        &self,
        arrangement: &mut ProjectArrangement,
        scenes: &ProjectScenes,
        track: usize,
        states: &[CapturedSongState],
        punch_out: f64,
    ) -> Result<bool, String> {
        let spans = claimed_spans(states, punch_out, |state| state.touched.contains(&track));
        for (first, last, end) in &spans {
            self.splice_captured_span(
                arrangement,
                scenes,
                track,
                &states[*first..*last],
                *end,
            )?;
        }
        Ok(!spans.is_empty())
    }

    /// One stretch of `track`'s lane the performer held without a break:
    /// `states` are the captured states inside it, `end` where it was handed
    /// back (or `Q`).
    fn splice_captured_span(
        &self,
        arrangement: &mut ProjectArrangement,
        scenes: &ProjectScenes,
        track: usize,
        states: &[CapturedSongState],
        punch_out: f64,
    ) -> Result<(), String> {
        occlude_span(arrangement, scenes, track, states[0].start_beat, punch_out)?;

        let mut clips: Vec<ArrClip> = Vec::new();
        let mut open: Option<ArrClip> = None;
        for state in states {
            let beat = state.start_beat;
            if beat >= punch_out {
                break;
            }
            let desired =
                self.captured_lane_resolution(scenes, track, state, beat);
            if let Some(clip) = open.as_ref() {
                if lane_resolution_matches(&stamped_clip_override(scenes, track, clip, beat), desired)
                {
                    // The open clip already plays exactly this here.
                    continue;
                }
            }
            if let Some(mut clip) = open.take() {
                clip.end_beat = beat;
                clips.push(clip);
            }
            let Some((pattern_id, offset_steps)) = desired else {
                continue;
            };
            open = Some(ArrClip {
                id: ClipId(0), // assigned once the lane's clips are inserted
                start_beat: beat,
                end_beat: punch_out,
                pattern_id: Some(pattern_id),
                take_id: None,
                offset_steps,
            });
        }
        if let Some(mut clip) = open.take() {
            clip.end_beat = punch_out;
            clips.push(clip);
        }
        for mut clip in clips {
            if clip.end_beat <= clip.start_beat {
                continue;
            }
            clip.id = arrangement.allocate_clip_id()?;
            insert_clip_sorted(arrangement, track, clip);
        }
        Ok(())
    }

    /// What `track` played at `beat` during the performance: the explicit
    /// launch if the performer made one, else the captured scene's cell, with
    /// the free-run phase stamped (takes spec 7.2 — every audible launched
    /// pattern is anchored to song beat zero, so its position is
    /// `steps(beat) mod L`). `None` when the lane
    /// resolved to nothing, and for a member of a clip-bearing rack with no
    /// explicit launch: its rack lane carries it
    /// (docs/arrangement-rack-lanes-spec.md §4).
    fn captured_lane_resolution(
        &self,
        scenes: &ProjectScenes,
        track: usize,
        state: &CapturedSongState,
        beat: f64,
    ) -> Option<(u64, f64)> {
        let pattern_id = match state
            .overrides
            .iter()
            .find(|(over_track, _)| *over_track == track)
        {
            Some((_, pattern)) => pattern.0,
            None if scenes.rack_member_slot(track).is_some() => return None,
            None => crate::sequencer::SongCompileContext::song_scene_cell(
                scenes,
                state.scene,
                track,
            )?,
        };
        Some((
            pattern_id,
            self.advanced_offset(track, pattern_id, 0.0, beat),
        ))
    }

    /// Paint one take clip per recorded lane over its punch region (takes spec
    /// 8.5, lane spec 9): `offset 0` by construction — recording writes
    /// clip-relative positions, so take step 0 IS the punch-in — truncating
    /// whatever it lands on like any other clip write.
    fn paint_take_clips(
        &self,
        arrangement: &mut ProjectArrangement,
        scenes: &ProjectScenes,
        lanes: &[super::take_recording::CommittedTakeLane],
    ) -> Result<(), String> {
        // A take running past the song end extends it (spec 8.5).
        for lane in lanes {
            arrangement.end_beat = arrangement.end_beat.max(lane.punch_out_beat);
        }
        for lane in lanes {
            if lane.track >= arrangement.track_lanes.len() {
                return Err(format!("Track {} has no arrangement lane", lane.track + 1));
            }
            let end_beat = lane.punch_out_beat.min(arrangement.end_beat);
            if end_beat <= lane.punch_in_beat {
                continue;
            }
            self.paint_take_clip(
                arrangement,
                scenes,
                lane.track,
                lane.punch_in_beat,
                end_beat,
                lane.take_id,
            )?;
        }
        Ok(())
    }

    /// Write the take's knob moves onto `arrangement`. Like its pushes, they
    /// must not take the recording down with them: what cannot be written is
    /// left out and named in `dropped`.
    fn commit_automation(
        &self,
        arrangement: &mut ProjectArrangement,
        passes: &[AutomationPass],
        stop: f64,
        dropped: &mut Option<String>,
    ) {
        let mut automated = arrangement.clone();
        match self.splice_automation(&mut automated, passes, stop) {
            Ok(()) => *arrangement = automated,
            Err(error) => *dropped = Some(format!("knob moves: {error}")),
        }
    }

    /// With the transport's `+` on (`take_overdub`), each recorded lane mixed
    /// with what `arrangement` plays under it; otherwise the lanes as they
    /// are, which replace it.
    fn overdub_pending_takes(
        &self,
        arrangement: &ProjectArrangement,
        scenes: &ProjectScenes,
        pending: Vec<(usize, super::take_recording::PendingTakeLane)>,
    ) -> Result<Vec<(usize, super::take_recording::PendingTakeLane)>, String> {
        if !self.state.transport.take_overdub.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(pending);
        }
        let lanes = super::take_overdub::playing_lanes(arrangement, scenes)?;
        Ok(pending
            .into_iter()
            .map(|(track, lane)| {
                let clips = lanes.get(track).map_or(&[][..], Vec::as_slice);
                (track, super::take_overdub::overdub_lane(arrangement, scenes, clips, track, &lane))
            })
            .collect())
    }

    /// Atomic commit of the launch splice PLUS the recorded takes (takes
    /// spec 8.5): register every pending take, paint one take clip per
    /// recorded lane onto the spliced arrangement, and commit ONE composite
    /// undo entry (scenes + arrangement). Any failure rolls both back.
    fn commit_capture_with_takes(
        &mut self,
        arrangement: ProjectArrangement,
        arrangement_before: Option<ProjectArrangement>,
        pending: Vec<(usize, super::take_recording::PendingTakeLane)>,
        (automation, stop): (&[AutomationPass], f64),
        dropped: &mut Option<String>,
    ) -> Result<String, String> {
        use super::history::{ArrangementStructurePatch, EditPatch, SceneStructurePatch};

        let scenes_before = self.capture_synchronized_scene_structure_state()?;
        let pending = self.overdub_pending_takes(&arrangement, &scenes_before, pending)?;
        let lanes = match self.register_pending_takes(pending) {
            Ok(lanes) => lanes,
            Err(error) => {
                self.restore_scene_structure_state(&scenes_before)?;
                return Err(format!("recorded takes could not be registered: {error}"));
            }
        };
        let rollback = |app: &mut App,
                        lanes: &[super::take_recording::CommittedTakeLane]|
         -> Result<(), String> {
            for lane in lanes {
                app.state.remove_track_take(lane.track, lane.take_id)?;
            }
            app.restore_scene_structure_state(&scenes_before)
        };

        // The take pool changed, so the paint runs against the POST-register
        // scenes: the clips reference takes that only exist now.
        let scenes = self.state.capture_project_scenes();
        let mut arrangement = arrangement;
        if let Err(error) = self.paint_take_clips(&mut arrangement, &scenes, &lanes) {
            rollback(self, &lanes)?;
            return Err(format!("recorded takes could not be committed: {error}"));
        }
        self.commit_automation(&mut arrangement, automation, stop, dropped);
        if let Err(error) = self
            .state
            .set_committed_arrangement(Some(arrangement.clone()))
        {
            rollback(self, &lanes)?;
            return Err(format!("the captured take could not be committed: {error}"));
        }
        let scenes_after = self.state.capture_project_scenes();
        finish_active_gesture(self);
        let scene_patch = SceneStructurePatch::new(
            scenes_before,
            scenes_after,
        );
        let arrangement_patch = ArrangementStructurePatch {
            before: arrangement_before,
            after: Some(arrangement.clone()),
        };
        let retained_bytes = scene_patch.retained_bytes() + arrangement_patch.retained_bytes();
        // Scenes first: redo restores the takes before the arrangement
        // referencing them; undo removes the references before the takes (see
        // take_edit.rs for the same ordering rationale).
        self.history.commit(
            "Record arrangement takes",
            None,
            EditPatch::Composite(vec![
                EditPatch::SceneStructure(scene_patch),
                EditPatch::Arrangement(arrangement_patch),
            ]),
            retained_bytes,
        );
        // Recording auto-selects (takes spec 16.3): post-record tweaks bind
        // to the take the performer just played. With several lanes recorded
        // the lowest track wins — the binding selection is a single clip.
        if let Some(lane) = lanes.iter().min_by_key(|lane| lane.track) {
            self.select_committed_take(lane.track, lane.take_id);
        }
        let row_count = self
            .state
            .committed_song()
            .map(|song| song.rows.len())
            .unwrap_or(0);
        Ok(format!(
            "Arrangement capture committed: {row_count} row(s), {} take(s), end beat {:.3}",
            lanes.len(),
            arrangement.end_beat
        ))
    }
}

/// The commit's status, saying so when scene pushes or knob moves were left
/// out.
fn with_push_error(status: String, push_error: Option<String>) -> String {
    match push_error {
        Some(error) => format!("{status}; not everything was recorded: {error}"),
        None => status,
    }
}

/// Write the take's scene pushes onto the push lane (epic eseq-vum0): each
/// captured gesture becomes one region, its curve thinned to its shape, and
/// replaces only what it covers. Recorded pushes keep replaying during the
/// take wherever the performer is not pushing, so leaving the rest of the
/// lane alone commits exactly what was heard. A gesture still held at Stop
/// ends there.
fn splice_captured_pushes(
    arrangement: &mut ProjectArrangement,
    pushes: &[CapturedPush],
    punch_in: f64,
    stop: f64,
) -> Result<(), String> {
    if pushes.is_empty() || stop <= punch_in {
        return Ok(());
    }
    for push in pushes {
        let Some(first) = push.points.first() else {
            continue;
        };
        let start_beat = first.beat.max(punch_in);
        let end_beat = push.end_beat.unwrap_or(stop).min(stop);
        if end_beat <= start_beat {
            continue;
        }
        let points = push.region_curve(start_beat, end_beat - start_beat, PUSH_THIN_TOLERANCE);
        arrangement.occlude_scene_push_span(start_beat, end_beat)?;
        let region = ScenePushRegion {
            id: arrangement.allocate_clip_id()?,
            start_beat,
            end_beat,
            target_scene: push.target_scene,
            points,
        };
        arrangement.insert_scene_push_sorted(region);
    }
    Ok(())
}

/// Every clip-bearing rack's pointer in scene `scene`, by group id.
fn scene_rack_pointers(scenes: &ProjectScenes, scene: usize) -> Vec<(u64, Option<RackClipId>)> {
    crate::sequencer::SongCompileContext::song_scene_rack_clips(scenes, scene)
}

/// Write one rack's captured clips onto its rack lane over `[T, Q)`, where
/// `T` is the first boundary the performer had authority over the rack
/// (docs/arrangement-rack-lanes-spec.md §4). The rack lane's analogue of
/// `splice_captured_lane`: each change of the rack's clip opens a rack-lane
/// clip anchored on song beat zero, the same phase every captured pattern
/// lane is stamped with, and a silent rack opens none.
/// The lane is created when the rack has none, which hands its members to
/// it wherever their own lanes are empty.
fn splice_captured_rack_lane(
    arrangement: &mut ProjectArrangement,
    group_id: u64,
    states: &[CapturedSongState],
    punch_out: f64,
) -> Result<(), String> {
    let claimed = |state: &CapturedSongState| state.touched_racks.contains(&group_id);
    for (first, last, end) in claimed_spans(states, punch_out, claimed) {
        splice_captured_rack_span(arrangement, group_id, &states[first..last], end)?;
    }
    Ok(())
}

/// The stretches of a lane the performer held without a break, as (first
/// state, one past the last, end beat): each from the state that claimed it
/// to the one that handed it back, or to `punch_out`.
fn claimed_spans(
    states: &[CapturedSongState],
    punch_out: f64,
    claimed: impl Fn(&CapturedSongState) -> bool,
) -> Vec<(usize, usize, f64)> {
    let mut spans = Vec::new();
    let mut first = None;
    for (index, state) in states.iter().enumerate() {
        match (first, claimed(state)) {
            (None, true) if state.start_beat < punch_out => first = Some(index),
            (Some(from), false) => {
                spans.push((from, index, state.start_beat.min(punch_out)));
                first = None;
            }
            _ => {}
        }
    }
    spans.extend(first.map(|from| (from, states.len(), punch_out)));
    spans
}

/// [`splice_captured_rack_lane`] over one unbroken claim of the rack.
fn splice_captured_rack_span(
    arrangement: &mut ProjectArrangement,
    group_id: u64,
    states: &[CapturedSongState],
    punch_out: f64,
) -> Result<(), String> {
    occlude_rack_span(arrangement, group_id, states[0].start_beat, punch_out)?;
    let mut clips: Vec<RackArrClip> = Vec::new();
    let mut open: Option<RackArrClip> = None;
    for state in states {
        let beat = state.start_beat;
        if beat >= punch_out {
            break;
        }
        let desired = state.rack_clips.get(&group_id).copied().flatten();
        if open.is_some() && open.map(|clip| clip.rack_clip) == desired {
            // The open clip already plays this rack clip, at the same anchor.
            continue;
        }
        if let Some(mut clip) = open.take() {
            clip.end_beat = beat;
            clips.push(clip);
        }
        open = desired.map(|rack_clip| RackArrClip {
            id: ClipId(0), // assigned on insert
            start_beat: beat,
            end_beat: punch_out,
            rack_clip,
            anchor_beat: 0.0,
        });
    }
    clips.extend(open);
    for mut clip in clips {
        if clip.end_beat <= clip.start_beat {
            continue;
        }
        clip.id = arrangement.allocate_clip_id()?;
        insert_rack_clip_sorted(arrangement, group_id, clip);
    }
    Ok(())
}

/// Two lane resolutions (source pool id + phase in steps) are the same launch
/// when they name the same pattern at the same phase. Offsets are compared
/// with the stamping epsilon: the free-run and scene-anchored derivations of
/// one phase are algebraically equal but not bit-identical.
fn lane_resolutions_equal(a: Option<(u64, f64)>, b: Option<(u64, f64)>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some((pattern_a, offset_a)), Some((pattern_b, offset_b))) => {
            pattern_a == pattern_b && (offset_a - offset_b).abs() < 1e-9
        }
        _ => false,
    }
}

/// Whether the override a clip compiles to at some beat is the same launch as
/// the captured resolution there — i.e. whether the clip plays it already.
fn lane_resolution_matches(
    over: &ProjectSongTrackOverride,
    resolution: Option<(u64, f64)>,
) -> bool {
    if over.take_id.is_some() {
        return false;
    }
    lane_resolutions_equal(over.pattern_id.map(|id| (id, over.offset_steps)), resolution)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(start_beat: f64, scene: usize, overrides: Vec<(usize, PatternId)>) -> CapturedSongState {
        CapturedSongState {
            start_beat,
            scene,
            overrides,
            touched: std::collections::BTreeSet::new(),
            rack_clips: BTreeMap::new(),
            touched_racks: BTreeSet::new(),
            scene_released: false,
        }
    }

    /// A scene launch latches every lane (takes spec 10).
    fn all_touched(mut state: CapturedSongState) -> CapturedSongState {
        state.touched = (0..crate::sequencer::MAX_TRACKS).collect();
        state
    }

    /// A track launch latches its tracks.
    fn touched(mut state: CapturedSongState, tracks: &[usize]) -> CapturedSongState {
        state.touched = tracks.iter().copied().collect();
        state
    }

    fn scene_event(beat: f64, scene: usize) -> CaptureLaunchEvent {
        CaptureLaunchEvent {
            beat,
            kind: CaptureLaunchKind::Scene {
                scene,
                rack_clips: Vec::new(),
                except: Vec::new(),
            },
        }
    }

    /// Takes spec 10 rev 5 (eseq-ut5j): a scene launch claims EVERY lane,
    /// including one playing a take — pressing a scene stops the take and
    /// plays the scene. The claim starts at the launch beat, so the row
    /// before it (and the take material it resolves) is untouched.
    #[test]
    fn scene_launch_claims_take_lanes_from_the_launch_beat_on() {
        let initial = state(0.0, 0, vec![]);
        let rows = consolidate(&initial, &[scene_event(4.0, 1)]);
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0], initial,
            "the row before the launch is left exactly as it was"
        );
        for track in [0usize, 1, 2] {
            assert!(
                rows[1].touched.contains(&track),
                "the scene claims track {track}, take lane or not"
            );
        }
    }

    fn tracks_event(beat: f64, overrides: Vec<(usize, PatternId)>) -> CaptureLaunchEvent {
        CaptureLaunchEvent {
            beat,
            kind: CaptureLaunchKind::Tracks { overrides },
        }
    }

    #[test]
    fn consolidate_keeps_initial_row_and_orders_by_beat() {
        let initial = state(0.0, 0, vec![(1, PatternId(2))]);
        // Recorded out of order: a quantized deadline (4.0) can be drained
        // after an immediate launch at 4.7 was applied.
        let rows = consolidate(
            &initial,
            &[scene_event(4.7, 2), scene_event(4.0, 1)],
        );
        assert_eq!(
            rows,
            vec![
                state(0.0, 0, vec![(1, PatternId(2))]),
                all_touched(state(4.0, 1, Vec::new())),
                all_touched(state(4.7, 2, Vec::new())),
            ]
        );
    }

    #[test]
    fn same_boundary_scene_clears_overrides_regardless_of_event_order() {
        let initial = state(0.0, 0, Vec::new());
        let launches = [
            tracks_event(4.0, vec![(0, PatternId(3))]),
            scene_event(4.0, 2),
            tracks_event(4.0, vec![(1, PatternId(5))]),
        ];
        let rows = consolidate(&initial, &launches);
        let expected = all_touched(state(4.0, 2, vec![(0, PatternId(3)), (1, PatternId(5))]));
        assert_eq!(rows, vec![initial.clone(), expected.clone()]);

        // Reversed input order: identical result (spec 10.4).
        let mut reversed = launches.to_vec();
        reversed.reverse();
        let rows = consolidate(&initial, &reversed);
        assert_eq!(rows, vec![initial, expected]);
    }

    #[test]
    fn same_boundary_track_launch_updates_previous_state_without_scene() {
        let initial = state(0.0, 1, vec![(0, PatternId(9))]);
        let rows = consolidate(
            &initial,
            &[tracks_event(2.5, vec![(1, PatternId(4))])],
        );
        assert_eq!(
            rows,
            vec![
                initial,
                touched(state(2.5, 1, vec![(0, PatternId(9)), (1, PatternId(4))]), &[1]),
            ]
        );
    }

    #[test]
    fn repeated_identical_state_produces_no_row() {
        let initial = state(0.0, 0, Vec::new());
        let rows = consolidate(
            &initial,
            &[scene_event(2.0, 1), scene_event(4.0, 1), scene_event(6.0, 0)],
        );
        assert_eq!(
            rows,
            vec![
                state(0.0, 0, Vec::new()),
                all_touched(state(2.0, 1, Vec::new())),
                all_touched(state(6.0, 0, Vec::new())),
            ]
        );
    }

    #[test]
    fn launch_at_beat_zero_replaces_the_initial_row() {
        let initial = state(0.0, 0, vec![(0, PatternId(1))]);
        let rows = consolidate(&initial, &[scene_event(0.0, 2)]);
        assert_eq!(rows, vec![all_touched(state(0.0, 2, Vec::new()))]);
    }

    #[test]
    fn later_track_launch_for_same_track_wins_within_a_boundary() {
        let initial = state(0.0, 0, Vec::new());
        let rows = consolidate(
            &initial,
            &[
                tracks_event(4.0, vec![(0, PatternId(1))]),
                tracks_event(4.0, vec![(0, PatternId(3))]),
            ],
        );
        assert_eq!(
            rows,
            vec![initial, touched(state(4.0, 0, vec![(0, PatternId(3))]), &[0])]
        );
    }
}
