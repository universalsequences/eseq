//! Arrangement automation (docs/arrangement-automation-spec.md): curves that
//! drive one parameter over spans of the timeline.
//!
//! Automation is stored beside the clip lanes in `ProjectArrangement`, like
//! recorded scene pushes, and is never compiled into song rows. Outside its
//! spans the pattern's own value plays, so editing a pattern still changes
//! every place it is used. Playback is `app::automation`.

use super::*;
use crate::macro_engine::ParamScope;
use crate::process::ParamTarget;

/// One stretch of the timeline `[start_beat, end_beat)` a curve drives a
/// parameter over. Values are in the parameter's own units.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AutomationSpan {
    /// Drawn from `ProjectArrangement::next_clip_id`.
    pub id: ClipId,
    pub start_beat: f64,
    /// Exclusive; must be `> start_beat`.
    pub end_beat: f64,
    /// Sorted by `beat`, offsets from `start_beat`.
    pub points: Vec<ScenePushPoint>,
    #[serde(default, skip_serializing_if = "AutomationShape::is_linear")]
    pub shape: AutomationShape,
}

/// How a curve gets from one point to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationShape {
    #[default]
    Linear,
    /// Even steps in pitch, as a frequency knob turns: straight on the
    /// knob's own scale. Values are above zero.
    Exponential,
    /// Fine near zero and coarse above, for a time that starts at zero:
    /// straight in the value's cube root.
    Cubic,
    /// A switch or a list of options: each value holds until the next.
    Stepped,
}

impl AutomationShape {
    fn is_linear(&self) -> bool {
        *self == Self::Linear
    }

    /// `points` without those the curve reproduces to within what a knob of
    /// `range` can show.
    pub fn thin(self, points: &[ScenePushPoint], range: (f32, f32)) -> Vec<ScenePushPoint> {
        const TOLERANCE: f32 = 0.002;
        let on_knob = |value: f32| match self {
            Self::Exponential => (value / range.0).ln() / (range.1 / range.0).ln(),
            Self::Cubic => (value / range.1).cbrt(),
            _ => (value - range.0) / (range.1 - range.0),
        };
        if self == Self::Stepped || !(range.1 > range.0) {
            let mut kept: Vec<ScenePushPoint> = Vec::new();
            for point in points {
                if kept.last().is_none_or(|last| last.value != point.value) {
                    kept.push(*point);
                }
            }
            return kept;
        }
        let shown: Vec<_> = (points.iter())
            .map(|point| ScenePushPoint { beat: point.beat, value: on_knob(point.value) })
            .collect();
        // Thinning keeps points as they are, in order: match them back up.
        let mut kept = thin_scene_push_points(&shown, TOLERANCE).into_iter().peekable();
        (shown.iter().zip(points))
            .filter(|(shown, _)| kept.next_if(|kept| kept == *shown).is_some())
            .map(|(_, point)| *point)
            .collect()
    }
}

impl AutomationSpan {
    fn is_stepped(&self) -> bool {
        self.shape == AutomationShape::Stepped
    }

    fn between(&self, from: f32, to: f32, t: f32) -> f32 {
        if self.shape == AutomationShape::Exponential && from > 0.0 && to > 0.0 {
            from * (to / from).powf(t)
        } else if self.shape == AutomationShape::Cubic {
            (from.cbrt() + (to.cbrt() - from.cbrt()) * t).powi(3)
        } else {
            from + (to - from) * t
        }
    }
}
scene_push_lane::curve_region!(AutomationSpan);

/// Every automated span of one parameter of one track, or of one group's bus.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AutomationLane {
    /// Saved as `"track": <position>` or `"bus": <id>`.
    #[serde(flatten, with = "saved_scope")]
    pub scope: ParamScope,
    /// Names the device and parameter. Its `param_id` is a live node id and
    /// is never stored ([`automation_target`]).
    pub target: ParamTarget,
    /// Sorted and non-overlapping.
    pub spans: Vec<AutomationSpan>,
}

mod saved_scope {
    use super::{BusId, ParamScope};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Saved {
        Track(usize),
        Bus(u64),
    }

    pub fn serialize<S: Serializer>(scope: &ParamScope, serializer: S) -> Result<S::Ok, S::Error> {
        match *scope {
            ParamScope::Track(track) => Saved::Track(track),
            ParamScope::Bus(bus) => Saved::Bus(bus.0),
        }
        .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<ParamScope, D::Error> {
        Ok(match Saved::deserialize(deserializer)? {
            Saved::Track(track) => ParamScope::Track(track),
            Saved::Bus(bus) => ParamScope::Bus(BusId(bus)),
        })
    }
}

impl AutomationLane {
    pub fn span_at(&self, beat: f64) -> Option<&AutomationSpan> {
        let after = self.spans.partition_point(|span| span.start_beat <= beat);
        let span = self.spans.get(after.checked_sub(1)?)?;
        span.contains(beat).then_some(span)
    }

    /// The automated value at `beat`; `None` where the pattern's plays.
    pub fn value_at(&self, beat: f64) -> Option<f32> {
        self.span_at(beat).map(|span| span.value_at(beat))
    }
}

/// `target` as automation stores it: without the live node id, which changes
/// every time the project loads.
pub fn automation_target(target: &ParamTarget) -> ParamTarget {
    let mut target = target.clone();
    match &mut target {
        ParamTarget::InstrumentParam { param_id, .. }
        | ParamTarget::EffectParam { param_id, .. }
        | ParamTarget::RackSlotInstrumentParam { param_id, .. } => *param_id = None,
        _ => {}
    }
    target
}

/// One automated parameter the scheduler is about to play through
/// ([`ScenePushSchedule::automation`]).
#[derive(Clone, Debug, PartialEq)]
pub struct ScheduledAutomation {
    pub key: crate::macro_engine::MacroParamKey,
    /// The parameter's range: a device edited since may have narrowed it.
    pub range: (f32, f32),
    pub spans: Vec<AutomationSpan>,
}

impl ScheduledAutomation {
    pub fn value_at(&self, beat: f64) -> Option<f32> {
        let span = self.spans.iter().find(|span| span.contains(beat))?;
        Some(span.value_at(beat).clamp(self.range.0, self.range.1))
    }
}

impl ProjectArrangement {
    pub fn automation_lane(
        &self,
        scope: impl Into<ParamScope>,
        target: &ParamTarget,
    ) -> Option<&AutomationLane> {
        let scope = scope.into();
        let target = automation_target(target);
        self.automation.iter().find(|lane| lane.scope == scope && lane.target == target)
    }

    /// Clear `[start, end)` of one parameter's automation: covered spans go,
    /// straddling ones are trimmed or split.
    pub fn occlude_automation_span(
        &mut self,
        scope: impl Into<ParamScope>,
        target: &ParamTarget,
        start: f64,
        end: f64,
    ) -> Result<(), String> {
        let scope = scope.into();
        let target = automation_target(target);
        let Some(index) =
            (self.automation.iter()).position(|lane| lane.scope == scope && lane.target == target)
        else {
            return Ok(());
        };
        let spans = std::mem::take(&mut self.automation[index].spans);
        let kept = occlude_lane(
            spans,
            start,
            end,
            |span, beat| span.tail_from(beat),
            || self.allocate_clip_id(),
        )?;
        if kept.is_empty() {
            self.automation.remove(index);
        } else {
            self.automation[index].spans = kept;
        }
        Ok(())
    }

    /// Automate `target` of `scope` over `[start, end)` with `points`
    /// (offsets from `start`), replacing that parameter's automation there.
    /// The arrangement grows to hold it.
    pub fn write_automation(
        &mut self,
        scope: impl Into<ParamScope>,
        target: &ParamTarget,
        (start, end): (f64, f64),
        points: Vec<ScenePushPoint>,
        shape: AutomationShape,
    ) -> Result<ClipId, String> {
        let scope = scope.into();
        self.occlude_automation_span(scope, target, start, end)?;
        let id = self.allocate_clip_id()?;
        let span = AutomationSpan { id, start_beat: start, end_beat: end, points, shape };
        let target = automation_target(target);
        match (self.automation.iter_mut())
            .find(|lane| lane.scope == scope && lane.target == target)
        {
            Some(lane) => insert_sorted(&mut lane.spans, span),
            None => self.automation.push(AutomationLane { scope, target, spans: vec![span] }),
        }
        self.end_beat = self.end_beat.max(end);
        Ok(id)
    }

    /// `scope`'s automation inside `[start, end)`, cut at its edges, beats
    /// relative to `start`: what a clip or region over that stretch takes
    /// along. Ids are reassigned on paste.
    pub fn automation_in(&self, scope: impl Into<ParamScope>, start: f64, end: f64) -> Vec<AutomationLane> {
        let scope = scope.into();
        (self.automation.iter())
            .filter(|lane| lane.scope == scope)
            .filter_map(|lane| {
                let spans: Vec<_> = (lane.spans.iter())
                    .filter(|span| span.start_beat < end && span.end_beat > start)
                    .map(|span| {
                        let part = span.resized(span.start_beat.max(start), span.end_beat.min(end));
                        part.moved_to(part.start_beat - start)
                    })
                    .collect();
                let target = lane.target.clone();
                (!spans.is_empty()).then_some(AutomationLane { scope, target, spans })
            })
            .collect()
    }

    /// Clear `[start, end)` of all of `scope`'s automation.
    pub fn occlude_automation(
        &mut self,
        scope: impl Into<ParamScope>,
        start: f64,
        end: f64,
    ) -> Result<(), String> {
        let scope = scope.into();
        let targets: Vec<_> = (self.automation.iter())
            .filter(|lane| lane.scope == scope)
            .map(|lane| lane.target.clone())
            .collect();
        for target in &targets {
            self.occlude_automation_span(scope, target, start, end)?;
        }
        Ok(())
    }

    /// Replace `scope`'s automation over `[dest, dest + len)` with `lanes`
    /// (from [`Self::automation_in`]).
    pub fn paste_automation(
        &mut self,
        scope: impl Into<ParamScope>,
        lanes: &[AutomationLane],
        dest: f64,
        len: f64,
    ) -> Result<(), String> {
        let scope = scope.into();
        self.occlude_automation(scope, dest, dest + len)?;
        for lane in lanes {
            for span in &lane.spans {
                let (start, end) = (dest + span.start_beat, dest + span.end_beat);
                self.write_automation(scope, &lane.target, (start, end), span.points.clone(), span.shape)?;
            }
        }
        Ok(())
    }

    /// A clip over `[start, end)` of `scope` lands at `dest`, taking the
    /// automation under it along; `copy` leaves the original there too.
    pub fn carry_automation(
        &mut self,
        scope: impl Into<ParamScope>,
        (start, end): (f64, f64),
        dest: f64,
        copy: bool,
    ) -> Result<(), String> {
        let scope = scope.into();
        let lanes = self.automation_in(scope, start, end);
        if !copy {
            self.occlude_automation(scope, start, end)?;
        }
        self.paste_automation(scope, &lanes, dest, end - start)
    }

    /// Open `[insert, insert + len)` on `scope`'s automation: what is from
    /// `insert` on slides right, a span across it is split there.
    pub fn ripple_automation_right(
        &mut self,
        scope: impl Into<ParamScope>,
        insert: f64,
        len: f64,
    ) -> Result<(), String> {
        let scope = scope.into();
        // Splits a straddling span, giving its tail an id of its own.
        self.occlude_automation(scope, insert, insert)?;
        for lane in self.automation.iter_mut().filter(|lane| lane.scope == scope) {
            for span in &mut lane.spans {
                if span.start_beat >= insert {
                    *span = span.moved_to(span.start_beat + len);
                }
            }
        }
        Ok(())
    }

    pub(super) fn validate_automation(
        &self,
        track_count: usize,
        seen_ids: &mut HashSet<ClipId>,
    ) -> Result<(), String> {
        for (index, lane) in self.automation.iter().enumerate() {
            let name = format!("Automation lane {}", index + 1);
            // A bus that is gone (its group was dissolved) keeps its lanes,
            // unheard: undo brings both back.
            if let ParamScope::Track(track) = lane.scope {
                if track >= track_count {
                    return Err(format!(
                        "{name} is on track {} but the project has {track_count} track(s)",
                        track + 1
                    ));
                }
            }
            if lane.spans.is_empty() {
                return Err(format!("{name} has no automation"));
            }
            if (self.automation[..index].iter())
                .any(|other| other.scope == lane.scope && other.target == lane.target)
            {
                return Err(format!("{name} repeats a parameter that already has a lane"));
            }
            self.validate_lane_spans(&lane.spans, &name, seen_ids)?;
            for span in &lane.spans {
                let length = span.end_beat - span.start_beat;
                let sorted = span.points.windows(2).all(|pair| pair[0].beat <= pair[1].beat);
                let inside = span.points.iter().all(|point| {
                    point.value.is_finite()
                        && (0.0..=length + scene_push_lane::POINT_ROUNDING).contains(&point.beat)
                });
                if span.points.is_empty() || !sorted || !inside {
                    return Err(format!(
                        "{name} has an invalid curve at beat {}: points must be finite, in \
                         order and inside the span",
                        span.start_beat
                    ));
                }
            }
        }
        Ok(())
    }
}

/// A deleted track takes its automation along; later tracks shift down.
pub(super) fn remap_automation_after_track_delete(
    arrangement: &mut ProjectArrangement,
    deleted_track: usize,
) {
    arrangement.automation.retain(|lane| lane.scope != ParamScope::Track(deleted_track));
    for lane in &mut arrangement.automation {
        if let ParamScope::Track(track) = &mut lane.scope {
            if *track > deleted_track {
                *track -= 1;
            }
        }
    }
}

/// Automation moves with its track.
pub(super) fn remap_automation_after_track_move(
    arrangement: &mut ProjectArrangement,
    from: usize,
    to: usize,
) {
    for lane in &mut arrangement.automation {
        if let ParamScope::Track(track) = &mut lane.scope {
            *track = remap_scene_index_after_move(*track, from, to);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cutoff() -> ParamTarget {
        ParamTarget::InstrumentParam { param: "cutoff".into(), param_id: None }
    }

    fn ramp(from: f32, to: f32, length: f64) -> Vec<ScenePushPoint> {
        vec![
            ScenePushPoint { beat: 0.0, value: from },
            ScenePushPoint { beat: length, value: to },
        ]
    }

    fn check(arrangement: &ProjectArrangement) {
        arrangement.validate_automation(2, &mut HashSet::new()).unwrap();
    }

    #[test]
    fn a_later_pass_replaces_only_what_it_covers() {
        let mut arr = ProjectArrangement::empty(2);
        arr.write_automation(1, &cutoff(), (0.0, 16.0), ramp(0.0, 1600.0, 16.0), AutomationShape::Linear).unwrap();
        arr.write_automation(1, &cutoff(), (4.0, 8.0), ramp(5.0, 5.0, 4.0), AutomationShape::Linear).unwrap();
        check(&arr);
        assert_eq!(arr.automation.len(), 1);
        let lane = arr.automation_lane(1, &cutoff()).unwrap();
        for (beat, value) in [(2.0, 200.0), (6.0, 5.0), (8.0, 800.0), (12.0, 1200.0)] {
            assert_eq!(lane.value_at(beat), Some(value), "beat {beat}");
        }
        assert_eq!(lane.value_at(16.0), None, "past its end the pattern's value plays");
        assert!(arr.automation_lane(0, &cutoff()).is_none());

        arr.occlude_automation_span(1, &cutoff(), 0.0, 16.0).unwrap();
        assert!(arr.automation.is_empty(), "a cleared parameter keeps no empty lane");
    }

    #[test]
    fn a_time_from_zero_moves_evenly_in_its_cube_root() {
        let mut arr = ProjectArrangement::empty(1);
        arr.write_automation(0, &cutoff(), (0.0, 4.0), ramp(0.0, 1000.0, 4.0), AutomationShape::Cubic).unwrap();
        let value = arr.automation[0].value_at(2.0).unwrap();
        assert!((value - 125.0).abs() < 0.01, "{value}");
        let points: Vec<_> = (0..=8)
            .map(|step| ScenePushPoint { beat: step as f64, value: (step as f32 / 8.0).powi(3) * 1000.0 })
            .collect();
        assert_eq!(AutomationShape::Cubic.thin(&points, (0.0, 1000.0)).len(), 2);
    }

    /// Cutting a switch's span keeps the value it held there, never one
    /// halfway between two options.
    #[test]
    fn a_stepped_curve_holds_through_trims() {
        let mut arr = ProjectArrangement::empty(1);
        arr.write_automation(0, &cutoff(), (0.0, 8.0), ramp(1.0, 3.0, 4.0), AutomationShape::Stepped).unwrap();
        arr.occlude_automation_span(0, &cutoff(), 1.0, 2.0).unwrap();
        let lane = &arr.automation[0];
        assert_eq!(lane.value_at(0.5), Some(1.0));
        assert_eq!(lane.value_at(3.0), Some(1.0));
        assert_eq!(lane.value_at(4.0), Some(3.0));
        check(&arr);
    }

    #[test]
    fn a_clip_carries_the_automation_under_it() {
        let mut arrangement = ProjectArrangement::empty(2);
        let linear = AutomationShape::Linear;
        arrangement
            .write_automation(0, &cutoff(), (0.0, 16.0), ramp(0.0, 16.0, 16.0), linear)
            .unwrap();
        let read = |arrangement: &ProjectArrangement, beat| {
            arrangement.automation_lane(0, &cutoff()).and_then(|lane| lane.value_at(beat))
        };
        // Beats 4 to 8 move to 20, whatever else the curve covers.
        arrangement.carry_automation(0, (4.0, 8.0), 20.0, false).unwrap();
        check(&arrangement);
        assert_eq!(read(&arrangement, 2.0), Some(2.0));
        assert_eq!(read(&arrangement, 6.0), None);
        assert_eq!(read(&arrangement, 9.0), Some(9.0));
        assert_eq!(read(&arrangement, 22.0), Some(6.0));
        // A move onto part of itself loses nothing.
        arrangement.carry_automation(0, (20.0, 24.0), 22.0, false).unwrap();
        check(&arrangement);
        assert_eq!([21.0, 22.0, 25.0].map(|beat| read(&arrangement, beat)), [None, Some(4.0), Some(7.0)]);
        // A copy leaves the original; a clip without any clears what it covers.
        arrangement.carry_automation(0, (8.0, 16.0), 0.0, true).unwrap();
        assert_eq!([1.0, 9.0].map(|beat| read(&arrangement, beat)), [Some(9.0), Some(9.0)]);
        arrangement.carry_automation(0, (28.0, 30.0), 0.0, false).unwrap();
        assert_eq!([1.0, 3.0].map(|beat| read(&arrangement, beat)), [None, Some(11.0)]);
        // Opening a gap in the middle of a curve.
        arrangement.ripple_automation_right(0, 12.0, 4.0).unwrap();
        check(&arrangement);
        assert_eq!([11.0, 13.0, 17.0].map(|beat| read(&arrangement, beat)), [Some(11.0), None, Some(13.0)]);
    }

    #[test]
    fn automation_follows_its_track_and_survives_a_save() {
        let mut arr = ProjectArrangement::empty(3);
        let live = ParamTarget::InstrumentParam {
            param: "cutoff".into(),
            param_id: crate::neural::ParamNodeId::from_slot_param(9, 0, 1),
        };
        arr.write_automation(0, &live, (0.0, 4.0), ramp(1.0, 2.0, 4.0), AutomationShape::Linear).unwrap();
        arr.write_automation(2, &live, (0.0, 4.0), ramp(3.0, 4.0, 4.0), AutomationShape::Linear).unwrap();
        remap_automation_after_track_move(&mut arr, 2, 1);
        remap_automation_after_track_delete(&mut arr, 0);
        assert_eq!(arr.automation.len(), 1);
        assert_eq!((arr.automation[0].scope, &arr.automation[0].target), (ParamScope::Track(0), &cutoff()));

        let saved = serde_json::to_string(&arr).unwrap();
        assert_eq!(serde_json::from_str::<ProjectArrangement>(&saved).unwrap(), arr);
        let plain = serde_json::to_string(&ProjectArrangement::empty(1)).unwrap();
        assert!(!plain.contains("automation"), "projects without any stay as they were");
    }

    /// A lane says whose parameter it drives; a track's is written as it was
    /// before buses had any.
    #[test]
    fn a_bus_lane_is_apart_from_the_tracks_and_survives_a_save() {
        let mut arr = ProjectArrangement::empty(2);
        let (bus, volume) = (BusId(1), ParamTarget::TrackVolume);
        arr.write_automation(1, &volume, (0.0, 4.0), ramp(0.1, 0.2, 4.0), AutomationShape::Linear).unwrap();
        arr.write_automation(bus, &volume, (0.0, 4.0), ramp(0.8, 0.9, 4.0), AutomationShape::Linear).unwrap();
        check(&arr);
        assert_eq!(arr.automation_lane(bus, &volume).unwrap().value_at(0.0), Some(0.8));
        let saved = serde_json::to_value(&arr).unwrap();
        assert_eq!((&saved["automation"][0]["track"], &saved["automation"][1]["bus"]), (&1.into(), &1.into()));
        assert_eq!(serde_json::from_value::<ProjectArrangement>(saved).unwrap(), arr);
        remap_automation_after_track_delete(&mut arr, 1);
        assert_eq!(arr.automation.len(), 1);
        assert_eq!(arr.automation[0].scope, ParamScope::Bus(bus));
    }
}
