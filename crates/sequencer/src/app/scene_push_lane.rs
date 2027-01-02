//! Arrangement replay of recorded scene pushes (epic eseq-vum0).
//!
//! The push lane's regions are played back at control rate through the same
//! `apply_scene_push_*` entry points the live transport gesture uses, so a
//! replayed push morphs exactly what the performed one did. The driver runs
//! once per control frame — the UI event loop live, every render block in an
//! offline bounce — after the frame's song rows were mirrored, so a push that
//! starts on a scene change morphs from the new scene. A live gesture always
//! wins: while one is held the driver leaves the push alone.

use std::sync::atomic::Ordering;

use crate::sequencer::ClipId;

use super::App;
use super::automation_lane::CurveEdit;

/// Who drives the macro engine's single scene push slot.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ScenePushOwner {
    #[default]
    Idle,
    /// The performer's transport gesture.
    Live,
    /// Arrangement replay of push region `region`, last sent `value`.
    Replay { region: ClipId, value: f32 },
}

impl ScenePushOwner {
    pub fn is_live(self) -> bool {
        self == Self::Live
    }
}

impl App {
    /// Drive the scene push from the committed push lane at song beat
    /// `beat` (`None`: no arrangement playback, so any replayed push ends).
    /// Suspended while a manual scene launch holds the session
    /// (`song_scene_latch`), matching the arrangement's scene lane.
    pub fn drive_arrangement_scene_push(&mut self, beat: Option<f64>) {
        if self.scene_push_owner.is_live() {
            return;
        }
        let wanted = beat
            .filter(|_| !self.state.song_scene_latch())
            .and_then(|beat| {
                self.state.with_committed_arrangement(|arrangement| {
                    let region = arrangement?.scene_push_at(beat)?;
                    Some((region.id, region.target_scene, region.value_at(beat)))
                })
            });
        match (self.scene_push_owner, wanted) {
            (ScenePushOwner::Replay { region, value }, Some((id, _, wanted_value))) if region == id => {
                if wanted_value != value {
                    self.apply_scene_push_value(wanted_value);
                    self.scene_push_owner = ScenePushOwner::Replay { region, value: wanted_value };
                }
            }
            // Beginning a push ends the one before it in the engine.
            (_, Some((id, target_scene, value))) => {
                self.apply_scene_push_begin(target_scene, value);
                self.scene_push_owner = ScenePushOwner::Replay { region: id, value };
            }
            (ScenePushOwner::Replay { .. }, None) => {
                self.apply_scene_push_end();
                self.scene_push_owner = ScenePushOwner::Idle;
            }
            (_, None) => {}
        }
    }

    /// Play the recorded pushes and the automation at rendered sample
    /// `rendered_sample` of the song clock, then schedule what the scheduler
    /// is about to stamp note-ons through
    /// ([`Self::schedule_arrangement_params`]).
    pub fn drive_arrangement_params_at_sample(&mut self, rendered_sample: u64) {
        let beat = self.arrangement_window(rendered_sample).map(|(now, _)| now);
        self.drive_arrangement_scene_push(beat);
        self.drive_arrangement_automation(beat);
        self.sync_combo_lane();
        self.drive_combo_lane(beat);
        self.schedule_arrangement_params(rendered_sample);
    }
}

/// How far past the scheduler's lookahead the schedule reaches: the
/// frames between two passes of the UI loop.
const SCHEDULE_SLACK_LOOKAHEADS: f64 = 0.5;

impl App {
    /// The song beats at `rendered_sample` and at the end of what the
    /// scheduler may schedule before the next pass; `None` while the
    /// arrangement is not playing. Between Play and the scheduler's first
    /// pass, which starts the song clock, they run from the beat playback
    /// starts at, so the first notes find their values already scheduled.
    fn arrangement_window(&self, rendered_sample: u64) -> Option<(f64, f64)> {
        let ahead = self.state.scheduler_lookahead_samples() as f64
            * (1.0 + SCHEDULE_SLACK_LOOKAHEADS);
        let shared = self.state.song_playback().shared();
        if let Some(now) = shared.position_beats(rendered_sample) {
            return Some((now, shared.position_beats(rendered_sample + ahead as u64)?));
        }
        let start = self.active_song_start_beat.filter(|_| self.song_playback_authority_active())?;
        let bpm = f64::from(self.state.transport.bpm.load(Ordering::Relaxed));
        Some((start, start + ahead / f64::from(self.graph.sample_rate) * bpm / 60.0))
    }

    /// Hand the scheduler the recorded pushes and automation it is about to
    /// schedule through: every region overlapping song time from rendered
    /// sample `rendered_sample` to the scheduler's lookahead past it (plus
    /// slack). Republished only when that set, the song or the playing scene
    /// (what a push morphs from) changes; empty while a scene launch holds
    /// the session or the song is stopped. A held push gesture keeps the
    /// recorded pushes out, and the automation of what it moves.
    pub fn schedule_arrangement_params(&mut self, rendered_sample: u64) {
        let window = self.arrangement_window(rendered_sample);
        let scene_latched = self.state.song_scene_latch();
        let live_push = self.scene_push_owner.is_live();
        let (regions, lanes) = window.map_or_else(Default::default, |(now, frontier)| {
            self.state.with_committed_arrangement(|arrangement| {
                let Some(arrangement) = arrangement else {
                    return Default::default();
                };
                // A loop wrap inside the window: it runs to the loop end,
                // then on from the loop start.
                let (loop_start, loop_end) = arrangement.loop_window();
                let (first, wrapped) = if frontier >= now {
                    ((now, frontier), None)
                } else {
                    ((now, loop_end), Some((loop_start, frontier)))
                };
                let plays = |start: f64, end: f64| {
                    std::iter::once(first).chain(wrapped).any(|(a, b)| start <= b && end > a)
                };
                let regions: Vec<_> = (arrangement.push_lane.iter())
                    .filter(|region| !live_push && !scene_latched && plays(region.start_beat, region.end_beat))
                    .cloned()
                    .collect();
                let lanes: Vec<_> = (arrangement.automation.iter())
                    .filter_map(|lane| {
                        let spans: Vec<_> = (lane.spans.iter())
                            .filter(|span| plays(span.start_beat, span.end_beat))
                            .cloned()
                            .collect();
                        (!spans.is_empty()).then(|| (lane.scope, lane.target.clone(), spans))
                    })
                    .collect();
                (regions, lanes)
            })
        });
        let held = if window.is_some() { self.held_automation() } else { Vec::new() };
        let automation: Vec<_> = self
            .automation_heard(lanes, held)
            .into_iter()
            .filter_map(|(scope, target, spans)| {
                let param = self.automatable_param(scope, &target)?;
                let outranked = self.macro_engine.macro_holds(&param.key)
                    || (live_push && self.macro_engine.scene_push_holds(&param.key));
                (!outranked).then(|| crate::sequencer::ScheduledAutomation {
                    key: param.key,
                    range: param.range,
                    spans,
                })
            })
            .collect();
        let key = ScheduledParamsKey {
            revision: self.state.committed_song_revision(),
            scene: self.state.current_scene_index(),
            pushes: regions.iter().map(|region| region.id).collect(),
            automation,
        };
        if self.scheduled_arrangement_params == key {
            return;
        }
        let regions: Vec<_> = regions
            .into_iter()
            .filter_map(|region| {
                let mappings = self.scene_push_mappings(region.target_scene)?;
                let params = self.macro_engine.scene_push_params(&mappings);
                Some(crate::sequencer::ScheduledScenePush { region, params })
            })
            .collect();
        let automation = key.automation.clone();
        let schedule = (!regions.is_empty() || !automation.is_empty())
            .then(|| std::sync::Arc::new(crate::sequencer::ScenePushSchedule { regions, automation }));
        self.state.publish_scene_push_schedule(schedule);
        self.scheduled_arrangement_params = key;
    }
}

/// What the published schedule was built from: the push params' `from`
/// values are the playing scene's, so a scene change rebuilds it.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct ScheduledParamsKey {
    revision: u64,
    scene: usize,
    pushes: Vec<ClipId>,
    automation: Vec<crate::sequencer::ScheduledAutomation>,
}

impl App {
    /// Delete push regions `ids` (one undo step).
    pub fn scene_pushes_delete(&mut self, ids: &[ClipId]) -> Result<(), String> {
        let ids = ids.to_vec();
        self.edit_arrangement("Delete scene push", move |arrangement, _scenes| {
            for id in &ids {
                arrangement
                    .take_scene_push(*id)
                    .ok_or_else(|| format!("Scene push {} does not exist", id.0))?;
            }
            Ok(())
        })
    }

    /// Move push region `id` to start at `start_beat`, curve and length
    /// kept; what it lands on is trimmed, as a clip move truncates.
    pub fn scene_push_move(&mut self, id: ClipId, start_beat: f64) -> Result<(), String> {
        if !start_beat.is_finite() || start_beat < 0.0 {
            return Err(format!("Scene push start {start_beat} must be a non-negative beat"));
        }
        self.replace_scene_push("Move scene push", id, move |region| region.moved_to(start_beat))
    }

    /// Clear `[start, end)` of the push lane (a range swept on the lane):
    /// pushes inside go, ones it cuts keep the parts outside.
    pub fn scene_pushes_clear_span(&mut self, start: f64, end: f64) -> Result<(), String> {
        let (start, end) = (start.min(end).max(0.0), start.max(end));
        if !(start.is_finite() && end.is_finite()) || end <= start {
            return Err(format!("Scene push range {start}..{end} is empty"));
        }
        self.edit_arrangement("Clear scene pushes", move |arrangement, _scenes| {
            arrangement.occlude_scene_push_span(start, end)
        })
    }

    /// Resize push region `id` to `[start_beat, end_beat)`. Cutting an edge
    /// in trims the curve there; pulling one out holds the curve's value at
    /// that edge. What the new span covers is trimmed, as a clip resize
    /// truncates its neighbour.
    pub fn scene_push_resize(&mut self, id: ClipId, start_beat: f64, end_beat: f64) -> Result<(), String> {
        if !(start_beat.is_finite() && end_beat.is_finite()) || start_beat < 0.0 || end_beat <= start_beat {
            return Err(format!("Scene push span {start_beat}..{end_beat} is not a valid span"));
        }
        self.replace_scene_push("Resize scene push", id, move |region| {
            region.resized(start_beat, end_beat)
        })
    }

    /// Edit the curves of the recorded pushes, as [`App::edit_shown_automation`]
    /// does automation's. Outside a push there is nothing to add a point to:
    /// only a push has a scene to go to.
    pub fn edit_scene_push_curve(&mut self, edit: CurveEdit) -> Result<(), String> {
        let gone = || "That scene push is no longer there".to_string();
        let (span, index) = match edit {
            CurveEdit::Clear { start, end } => return self.scene_pushes_clear_span(start, end),
            CurveEdit::AddPoint { beat, value } => {
                return self.edit_arrangement("Edit scene push", move |arrangement, _scenes| {
                    (arrangement.push_lane.iter_mut())
                        .find(|region| region.start_beat <= beat && beat < region.end_beat)
                        .ok_or("There is no scene push there")?
                        .insert_point(beat, value.clamp(0.0, 1.0));
                    Ok(())
                });
            }
            CurveEdit::MovePoint { span, index, .. } | CurveEdit::DeletePoint { span, index } => (span, index),
        };
        self.edit_arrangement("Edit scene push", move |arrangement, _scenes| {
            let region = (arrangement.push_lane.iter_mut())
                .find(|region| region.id == span && index < region.points.len())
                .ok_or_else(gone)?;
            if let CurveEdit::MovePoint { beat, value, .. } = edit {
                region.move_point(index, beat, value.clamp(0.0, 1.0));
            } else if region.points.len() > 1 {
                region.points.remove(index);
            } else {
                // The last point takes the push along.
                arrangement.take_scene_push(span);
            }
            Ok(())
        })
    }

    /// Replace push region `id` with `edit` of it (one undo step): what the
    /// new span lands on is trimmed, as a clip edit truncates its
    /// neighbour, and the song grows to hold it.
    fn replace_scene_push(
        &mut self,
        label: &'static str,
        id: ClipId,
        edit: impl FnOnce(&crate::sequencer::ScenePushRegion) -> crate::sequencer::ScenePushRegion,
    ) -> Result<(), String> {
        self.edit_arrangement(label, move |arrangement, _scenes| {
            let region = arrangement
                .take_scene_push(id)
                .ok_or_else(|| format!("Scene push {} does not exist", id.0))?;
            let edited = edit(&region);
            arrangement.occlude_scene_push_span(edited.start_beat, edited.end_beat)?;
            arrangement.end_beat = arrangement.end_beat.max(edited.end_beat);
            arrangement.insert_scene_push_sorted(edited);
            Ok(())
        })
    }
}
