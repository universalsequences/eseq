//! Recording knob moves as automation
//! (docs/arrangement-automation-spec.md §4, §5).
//!
//! While an arrangement take records, moving a parameter opens a *pass* in
//! the capture take instead of writing the pattern. The pass follows the
//! knob, then holds its last value from clip to clip, until one whose own
//! value for the parameter differs ([`App::held_until`]), both in what is
//! heard and in what Stop commits. Outside a take, moving a knob its
//! automation is driving overrides that automation until Back to Arrangement.

use std::time::{Duration, Instant};

use super::song_capture::{CaptureLaunchEvent, CaptureLaunchKind};
use super::App;
use crate::macro_engine::ParamScope;
use crate::process::ParamTarget;
use crate::sequencer::{
    AutomationShape, LaneSpan, ProjectArrangement, ProjectScenes, RackMacroId,
    ScenePushPoint,
};

/// A hardware knob sends no release: it counts as let go this long after its
/// last message.
const CONTROLLER_RELEASE: Duration = Duration::from_millis(500);
/// A knob still for this many beats was held, not ramping to its next value.
const STILL_BEATS: f64 = 0.12;
/// How far before the next value a held one ends.
const STEP_BEATS: f64 = 0.01;

/// One knob gesture of a take.
#[derive(Clone, Debug, PartialEq)]
pub struct AutomationPass {
    pub scope: ParamScope,
    /// As automation stores it (no live node id).
    pub target: ParamTarget,
    pub shape: AutomationShape,
    pub range: (f32, f32),
    /// The knob's moves, at arrangement beats.
    pub points: Vec<ScenePushPoint>,
    last_touch: Instant,
    /// Where the knob was let go.
    pub released: Option<f64>,
    /// Where the held value ends, once let go; `None` while that is not
    /// known (the clip under it is still being recorded).
    pub hold_end: Option<f64>,
    /// Let go while its track recorded audio, whose region is written after
    /// the take: that region ends at Stop.
    until_stop: bool,
    /// Still heard.
    holding: bool,
}

impl AutomationPass {
    fn start(&self) -> f64 {
        self.points[0].beat
    }

    fn value(&self) -> f32 {
        self.points[self.points.len() - 1].value
    }

    /// The pass as a curve from its start, ending at `end`.
    pub(super) fn curve(&self, end: f64) -> Vec<ScenePushPoint> {
        let start = self.start();
        let points: Vec<_> = (self.points.iter())
            .map(|point| ScenePushPoint {
                beat: (point.beat - start).clamp(0.0, end - start),
                value: point.value,
            })
            .collect();
        self.shape.thin(&points, self.range)
    }
}

/// Whether `event` changes what `scope` plays. A group plays on through a
/// launch on one of its tracks.
fn launches_on(event: &CaptureLaunchEvent, scope: ParamScope) -> bool {
    let ParamScope::Track(track) = scope else {
        return match event.kind {
            CaptureLaunchKind::Scene { .. } => true,
            CaptureLaunchKind::Tracks { .. } => false,
            CaptureLaunchKind::Release { scene, .. } => scene,
        };
    };
    match &event.kind {
        CaptureLaunchKind::Scene { except, .. } => !except.contains(&track),
        CaptureLaunchKind::Tracks { overrides } => overrides.iter().any(|(on, _)| *on == track),
        CaptureLaunchKind::Release { tracks, .. } => tracks.contains(&track),
    }
}

/// The spans arranged on `track`: its own clips' and regions', and its
/// rack's.
fn arranged_lanes(
    arrangement: &ProjectArrangement,
    scenes: &ProjectScenes,
    track: usize,
) -> [Vec<(f64, f64)>; 2] {
    let spans = |start: f64, end: f64| (start, end);
    let own = (arrangement.track_lanes.get(track).into_iter().flatten())
        .map(|clip| spans(clip.start_beat(), clip.end_beat()))
        .chain(
            (arrangement.audio_lanes.get(track).into_iter().flatten())
                .map(|region| spans(region.start_beat(), region.end_beat())),
        )
        .collect::<Vec<_>>();
    let rack = scenes.rack_member_slot(track).and_then(|(id, _)| arrangement.rack_lanes.get(&id));
    let rack: Vec<_> =
        rack.into_iter().flatten().map(|clip| spans(clip.start_beat(), clip.end_beat())).collect();
    [own, rack]
}

fn arranged_spans(arrangement: &ProjectArrangement, scenes: &ProjectScenes, track: usize) -> Vec<(f64, f64)> {
    arranged_lanes(arrangement, scenes, track).concat()
}

/// What is arranged on `track` at `beat`: the end of the
/// clip playing there, else the span of the next one.
enum Arranged {
    Until(f64),
    Next(f64, f64),
    Nothing,
}

fn arranged_at(
    arrangement: &ProjectArrangement,
    scenes: &ProjectScenes,
    track: usize,
    beat: f64,
) -> Arranged {
    let [own, rack] = arranged_lanes(arrangement, scenes, track);
    let playing = |lane: &[(f64, f64)]| {
        lane.iter().find(|(start, end)| *start <= beat && beat < *end).copied()
    };
    let next = |lane: &[(f64, f64)]| {
        (lane.iter().filter(|(start, _)| *start > beat).copied())
            .min_by(|a, b| a.0.total_cmp(&b.0))
    };
    if let Some((_, end)) = playing(&own) {
        return Arranged::Until(end);
    }
    if let Some((_, end)) = playing(&rack) {
        // The track's own clips play over its rack's.
        return Arranged::Until(next(&own).map_or(end, |(start, _)| start.min(end)));
    }
    let lanes = [own, rack].concat();
    next(&lanes).map_or(Arranged::Nothing, |(start, end)| Arranged::Next(start, end))
}

/// [`arranged_at`] for `tracks` heard together: until the last clip playing
/// on any of them ends, else the first to start.
fn arranged_on(
    arrangement: &ProjectArrangement,
    scenes: &ProjectScenes,
    tracks: &[usize],
    beat: f64,
) -> Arranged {
    let mut found = Arranged::Nothing;
    for &track in tracks {
        found = match (found, arranged_at(arrangement, scenes, track, beat)) {
            (Arranged::Until(a), Arranged::Until(b)) => Arranged::Until(a.max(b)),
            (Arranged::Until(end), _) | (_, Arranged::Until(end)) => Arranged::Until(end),
            (Arranged::Next(a, end), Arranged::Next(b, _)) if a <= b => Arranged::Next(a, end),
            (_, Arranged::Next(start, end)) | (Arranged::Next(start, end), _) => {
                Arranged::Next(start, end)
            }
            _ => Arranged::Nothing,
        };
    }
    found
}

impl App {
    /// Record `target` of `scope` moving to `value` (in its own units) as
    /// automation. `false`: no take is recording, or the parameter cannot be
    /// automated, and the caller handles the move.
    pub fn record_automation(
        &mut self,
        scope: impl Into<ParamScope>,
        target: &ParamTarget,
        value: f32,
        time: Instant,
    ) -> bool {
        let scope = scope.into();
        // The transport is asked for here rather than at Record: Take may be
        // switched on while the song already plays.
        if self.record_target_kind() == super::song_transport::RecordingKind::Capture {
            self.stamp_recording_kind_for_note();
        }
        if !self.take_recording_active() || !value.is_finite() {
            return false;
        }
        let raw = (self.state.record_beats_at_instant(time))
            .unwrap_or_else(|| self.state.record_beats_now());
        self.record_automation_at(scope, target, value, raw, time)
    }

    pub(super) fn record_automation_at(
        &mut self,
        scope: impl Into<ParamScope>,
        target: &ParamTarget,
        value: f32,
        raw_beats: f64,
        time: Instant,
    ) -> bool {
        let scope = scope.into();
        let Some(param) = self.automatable_param(scope, target) else {
            return false;
        };
        let value = value.clamp(param.range.0, param.range.1);
        let target = self.stored_automation_target(scope, &param);
        let Some(take) = self.song_capture_take.as_mut() else {
            return false;
        };
        let beat = (take.timeline_start_beat() + raw_beats.max(0.0)).max(0.0);
        let passes = &mut take.automation;
        take.automation_revision += 1;
        let same = |pass: &&mut AutomationPass| pass.scope == scope && pass.target == target;
        if let Some(pass) = passes.iter_mut().filter(same).last() {
            if pass.released.is_none() {
                pass.last_touch = time;
                let last = pass.points[pass.points.len() - 1];
                // The record clock can step back slightly; a curve cannot.
                let beat = beat.max(last.beat);
                if last.value != value {
                    if pass.shape != AutomationShape::Stepped && beat - last.beat > STILL_BEATS {
                        pass.points.push(ScenePushPoint { beat: beat - STEP_BEATS, ..last });
                    }
                    pass.points.push(ScenePushPoint { beat, value });
                }
                return true;
            }
            pass.holding = false;
        }
        passes.push(AutomationPass {
            scope,
            target,
            shape: param.shape,
            range: param.range,
            points: vec![ScenePushPoint { beat, value }],
            last_touch: time,
            released: None,
            hold_end: None,
            until_stop: false,
            holding: true,
        });
        true
    }

    /// Let go of the knobs being recorded: all of them when the pointer was
    /// released, else the hardware ones that stopped moving (nothing while
    /// the pointer still holds one).
    pub fn release_automation(&mut self, pointer_released: bool, pointer_down: bool) {
        let Some(take) = self.song_capture_take.as_ref() else {
            return;
        };
        if take.automation.iter().all(|pass| pass.released.is_some()) || pointer_down {
            return;
        }
        let now = take.timeline_start_beat() + self.state.record_beats_now();
        self.release_automation_at(pointer_released, now);
    }

    pub(super) fn release_automation_at(&mut self, pointer_released: bool, now: f64) {
        let Some(take) = self.song_capture_take.as_ref() else {
            return;
        };
        let ending: Vec<(usize, ParamScope, ParamTarget)> = (take.automation.iter().enumerate())
            .filter(|(_, pass)| {
                pass.released.is_none()
                    && (pointer_released || pass.last_touch.elapsed() >= CONTROLLER_RELEASE)
            })
            .map(|(index, pass)| (index, pass.scope, pass.target.clone()))
            .collect();
        for (index, scope, target) in ending {
            let end = self.automation_hold_end(scope, &target, now);
            let until_stop =
                self.automation_tracks(scope).iter().any(|track| self.audio_take_running(*track));
            let take = self.song_capture_take.as_mut().expect("checked above");
            let pass = &mut take.automation[index];
            pass.released = Some(now.max(pass.points[pass.points.len() - 1].beat));
            pass.hold_end = end;
            pass.until_stop = until_stop;
            take.automation_revision += 1;
        }
    }

    /// Where a value let go on `scope` at `beat` ends, as far as is known:
    /// what the performer launched or is recording there has no end yet.
    fn automation_hold_end(&self, scope: ParamScope, target: &ParamTarget, beat: f64) -> Option<f64> {
        let tracks = self.automation_tracks(scope);
        let recording = |track: usize| {
            self.take_recording.as_ref().is_some_and(|session| session.lane_open(track))
                || self.audio_take_running(track)
        };
        if self.automation_suspended(scope) || tracks.iter().any(|track| recording(*track)) {
            return None;
        }
        let arrangement = self.state.committed_arrangement()?;
        let arranged =
            self.state.with_scenes(|scenes| arranged_on(&arrangement, scenes, &tracks, beat));
        match arranged {
            Arranged::Until(end) | Arranged::Next(end, _) => {
                Some(self.held_until(&arrangement, scope, target, beat, end))
            }
            Arranged::Nothing => None,
        }
    }

    /// How far a value let go at `beat`, over what is arranged there until
    /// `clip_end`, holds along `arrangement`. It carries on into the next
    /// clips for as long as the parameter's own value, automation aside,
    /// stays what it is at `beat`: copies of a clip play as one, and a
    /// pattern that sets the parameter otherwise gets its value back. Past
    /// `clip_end` it leaves automation alone, from its next point on.
    fn held_until(
        &self,
        arrangement: &ProjectArrangement,
        scope: ParamScope,
        target: &ParamTarget,
        beat: f64,
        clip_end: f64,
    ) -> f64 {
        let Some(param) = self.automatable_param(scope, target) else {
            return clip_end;
        };
        let own = self.own_values(arrangement, scope, &param);
        let at = own.partition_point(|own| own.start_beat <= beat).saturating_sub(1);
        let slack = (param.range.1 - param.range.0).abs() * 1.0e-5;
        let steps = (own.iter().skip(at + 1))
            .find(|next| (next.value - own[at].value).abs() > slack)
            .map(|next| next.start_beat);
        let automated = (arrangement.automation_lane(scope, target).into_iter())
            .flat_map(|lane| &lane.spans)
            .flat_map(|span| {
                let points = span.points.iter().map(|point| span.start_beat + point.beat);
                std::iter::once(span.start_beat).chain(points)
            })
            .filter(|point| *point >= clip_end - 1.0e-6)
            .min_by(f64::total_cmp);
        let last = self.state.with_scenes(|scenes| {
            (self.automation_tracks(scope).iter())
                .flat_map(|track| arranged_spans(arrangement, scenes, *track))
                .fold(clip_end, |last, (_, end)| last.max(end))
        });
        steps.into_iter().chain(automated).fold(last, f64::min)
    }

    /// The passes' values heard at song beat `beat`, ending those that
    /// are over: at their hold's end, at the track's next launch, or where
    /// the song looped back.
    pub(super) fn sync_automation_passes(
        &mut self,
        beat: Option<f64>,
    ) -> Vec<(ParamScope, ParamTarget, f32)> {
        let (Some(take), Some(beat)) = (self.song_capture_take.as_mut(), beat) else {
            return Vec::new();
        };
        let mut passes = std::mem::take(&mut take.automation);
        for pass in passes.iter_mut().filter(|pass| pass.holding) {
            let Some(released) = pass.released else {
                continue;
            };
            let launch = (take.events().iter())
                .filter(|event| event.beat > released && launches_on(event, pass.scope))
                .map(|event| event.beat)
                .min_by(f64::total_cmp);
            if let Some(launch) = launch {
                pass.hold_end = Some(pass.hold_end.map_or(launch, |end| end.min(launch)));
            }
            pass.holding =
                pass.hold_end.is_none_or(|end| beat < end) && beat > pass.start() - 1.0;
        }
        take.automation = passes;
        (take.automation.iter())
            .filter(|pass| pass.holding)
            .map(|pass| (pass.scope, pass.target.clone(), pass.value()))
            .collect()
    }

    /// The take's knob moves so far with their revision, for the lane.
    pub fn recorded_automation(&self) -> (u64, &[AutomationPass]) {
        (self.song_capture_take.as_ref())
            .map_or((0, &[]), |take| (take.automation_revision, &take.automation))
    }

    /// The passes heard now, for the scheduler: (scope, target, start,
    /// known end, value).
    pub(super) fn held_automation(&self) -> Vec<(ParamScope, ParamTarget, f64, Option<f64>, f32)> {
        (self.song_capture_take.iter().flat_map(|take| &take.automation))
            .filter(|pass| pass.holding)
            .map(|pass| {
                let end = pass.released.and(pass.hold_end);
                (pass.scope, pass.target.clone(), pass.start(), end, pass.value())
            })
            .collect()
    }

    /// Write a take's `passes` onto `arrangement`, which already holds the
    /// take's launches and clips; recording stopped at `stop`. Each replaces
    /// that parameter's automation over what it was heard on.
    pub(super) fn splice_automation(
        &self,
        arrangement: &mut ProjectArrangement,
        passes: &[AutomationPass],
        stop: f64,
    ) -> Result<(), String> {
        const SHORTEST: f64 = 1.0 / 64.0;
        for (index, pass) in passes.iter().enumerate() {
            let start = pass.start();
            let tracks = self.automation_tracks(pass.scope);
            // Held at Stop: the clip it was let go under, if it stops there.
            let released = pass.released.unwrap_or(stop).min(stop - 1.0e-6).max(start);
            let end = pass.hold_end.unwrap_or_else(|| {
                let held = |from, clip_end| {
                    self.held_until(arrangement, pass.scope, &pass.target, from, clip_end)
                };
                if pass.until_stop {
                    return held(released, stop);
                }
                let arranged = self
                    .state
                    .with_scenes(|scenes| arranged_on(arrangement, scenes, &tracks, released));
                match arranged {
                    Arranged::Until(end) => held(released, end),
                    // Set before the first note of the take it was meant for.
                    Arranged::Next(start, end) if start < stop => held(start, end),
                    Arranged::Next(start, _) => held(released, start),
                    Arranged::Nothing => stop,
                }
            });
            let end = end.max(released).max(start + SHORTEST);
            let again = (passes[index + 1..].iter())
                .find(|next| next.scope == pass.scope && next.target == pass.target);
            let end = again.map_or(end, |next| end.min(next.start()));
            if end <= start {
                continue;
            }
            arrangement.write_automation(
                pass.scope,
                &pass.target,
                (start, end),
                pass.curve(end),
                pass.shape,
            )?;
        }
        Ok(())
    }

    /// Set `target` of `scope` to `value` by hand over the automation that
    /// is driving it. `false`: none is, and the caller edits the pattern's
    /// value. Back to Arrangement or the next Play lets go.
    pub fn override_automation(&mut self, scope: impl Into<ParamScope>, target: &ParamTarget, value: f32) -> bool {
        let scope = scope.into();
        if self.take_recording_active() || self.automation_suspended(scope) {
            return false;
        }
        let Some(param) = self.automatable_param(scope, target) else {
            return false;
        };
        if !self.macro_engine.automates(&param.key) {
            return false;
        }
        let value = value.clamp(param.range.0, param.range.1);
        let target = self.stored_automation_target(scope, &param);
        self.automation_overrides.insert((scope, target), value);
        true
    }

    /// Whether automation of `scope` is overridden by hand.
    pub fn automation_overridden(&self, scope: impl Into<ParamScope>) -> bool {
        let scope = scope.into();
        self.automation_overrides.keys().any(|(on, _)| *on == scope)
    }

    pub fn any_automation_overridden(&self) -> bool {
        !self.automation_overrides.is_empty()
    }

    /// What automation plays `target` of `scope` at now, or the value set by
    /// hand over it.
    pub fn automated_value(&self, scope: impl Into<ParamScope>, target: &ParamTarget) -> Option<f32> {
        let scope = scope.into();
        let param = self.automatable_param(scope, target)?;
        (self.macro_engine.automates(&param.key))
            .then(|| self.macro_engine.overrides().get(&param.key).copied())
            .flatten()
    }

    /// Let the automation overridden by hand play again: `scope`'s, or all.
    /// Whether there was any.
    pub fn release_automation_overrides(&mut self, scope: Option<ParamScope>) -> bool {
        let before = self.automation_overrides.len();
        self.automation_overrides.retain(|(on, _), _| scope.is_some_and(|scope| scope != *on));
        self.automation_overrides.len() != before
    }

    /// The automation name of the instrument parameter at `index`; `None`
    /// when its name finds another one.
    pub fn instrument_automation_target(&self, track: usize, index: usize) -> Option<ParamTarget> {
        let param = self.graph.instrument_descriptors.get(track)?.params.get(index)?.name.clone();
        let target = ParamTarget::InstrumentParam { param, param_id: None };
        (self.automatable_param(track, &target)?.index == Some(index)).then_some(target)
    }

    /// [`Self::instrument_automation_target`] for an effect's parameter.
    pub fn effect_automation_target(
        &self,
        scope: impl Into<ParamScope>,
        slot: usize,
        index: usize,
    ) -> Option<ParamTarget> {
        let scope = scope.into();
        let effect = self.effect_chain(scope)?.get(slot)?;
        let param = effect.params.get(index)?.name.clone();
        let target =
            ParamTarget::EffectParam { slot, effect: effect.name.clone(), param, param_id: None };
        (self.automatable_param(scope, &target)?.index == Some(index)).then_some(target)
    }

    pub fn rack_macro_automation_target(id: RackMacroId) -> ParamTarget {
        ParamTarget::RackMacroParam { macro_id: id.index() as _ }
    }
}
