//! Recording knob moves as automation
//! (docs/arrangement-automation-spec.md §4, §5).
//!
//! While an arrangement take records, moving a parameter opens a *pass* in
//! the capture take instead of writing the pattern. The pass follows the
//! knob, then holds its last value to the end of the clip under it, both in
//! what is heard and in what Stop commits. Outside a take, moving a knob its
//! automation is driving overrides that automation until Back to Arrangement.

use std::time::{Duration, Instant};

use super::song_capture::{CaptureLaunchEvent, CaptureLaunchKind};
use super::App;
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
    pub track: usize,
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
    /// the take: the value holds to Stop, where that region ends.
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

/// Whether `event` changes what `track` plays.
fn launches_on(event: &CaptureLaunchEvent, track: usize) -> bool {
    match &event.kind {
        CaptureLaunchKind::Scene { except, .. } => !except.contains(&track),
        CaptureLaunchKind::Tracks { overrides } => overrides.iter().any(|(on, _)| *on == track),
        CaptureLaunchKind::Release { tracks, .. } => tracks.contains(&track),
    }
}

/// What is arranged on `track` (in rack `rack`) at `beat`: the end of the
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

impl App {
    /// Record `target` of `track` moving to `value` (in its own units) as
    /// automation. `false`: no take is recording, or the parameter cannot be
    /// automated, and the caller handles the move.
    pub fn record_automation(
        &mut self,
        track: usize,
        target: &ParamTarget,
        value: f32,
        time: Instant,
    ) -> bool {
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
        self.record_automation_at(track, target, value, raw, time)
    }

    pub(super) fn record_automation_at(
        &mut self,
        track: usize,
        target: &ParamTarget,
        value: f32,
        raw_beats: f64,
        time: Instant,
    ) -> bool {
        let Some(param) = self.automatable_param(track, target) else {
            return false;
        };
        let value = value.clamp(param.range.0, param.range.1);
        let target = self.stored_automation_target(track, &param);
        let Some(take) = self.song_capture_take.as_mut() else {
            return false;
        };
        let beat = (take.timeline_start_beat() + raw_beats.max(0.0)).max(0.0);
        let passes = &mut take.automation;
        take.automation_revision += 1;
        let same = |pass: &&mut AutomationPass| pass.track == track && pass.target == target;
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
            track,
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
        let ending: Vec<(usize, usize)> = (take.automation.iter().enumerate())
            .filter(|(_, pass)| {
                pass.released.is_none()
                    && (pointer_released || pass.last_touch.elapsed() >= CONTROLLER_RELEASE)
            })
            .map(|(index, pass)| (index, pass.track))
            .collect();
        for (index, track) in ending {
            let end = self.automation_hold_end(track, now);
            let until_stop = self.audio_take_running(track);
            let take = self.song_capture_take.as_mut().expect("checked above");
            let pass = &mut take.automation[index];
            pass.released = Some(now.max(pass.points[pass.points.len() - 1].beat));
            pass.hold_end = end;
            pass.until_stop = until_stop;
            take.automation_revision += 1;
        }
    }

    /// Where a value let go on `track` at `beat` ends, as far as is known:
    /// what the performer launched or is recording there has no end yet.
    fn automation_hold_end(&self, track: usize, beat: f64) -> Option<f64> {
        if self.automation_suspended(track)
            || self.take_recording.as_ref().is_some_and(|session| session.lane_open(track))
            || self.audio_take_running(track)
        {
            return None;
        }
        let arrangement = self.state.committed_arrangement()?;
        let arranged =
            self.state.with_scenes(|scenes| arranged_at(&arrangement, scenes, track, beat));
        match arranged {
            Arranged::Until(end) => Some(end),
            Arranged::Next(start, _) => Some(start),
            Arranged::Nothing => None,
        }
    }

    /// The passes' values heard at song beat `beat`, ending those whose clip
    /// is over: at its end, at the track's next launch, or where the song
    /// looped back.
    pub(super) fn sync_automation_passes(
        &mut self,
        beat: Option<f64>,
    ) -> Vec<(usize, ParamTarget, f32)> {
        let (Some(take), Some(beat)) = (self.song_capture_take.as_mut(), beat) else {
            return Vec::new();
        };
        let mut passes = std::mem::take(&mut take.automation);
        for pass in passes.iter_mut().filter(|pass| pass.holding) {
            let Some(released) = pass.released else {
                continue;
            };
            let launch = (take.events().iter())
                .filter(|event| event.beat > released && launches_on(event, pass.track))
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
            .map(|pass| (pass.track, pass.target.clone(), pass.value()))
            .collect()
    }

    /// The take's knob moves so far with their revision, for the lane.
    pub fn recorded_automation(&self) -> (u64, &[AutomationPass]) {
        (self.song_capture_take.as_ref())
            .map_or((0, &[]), |take| (take.automation_revision, &take.automation))
    }

    /// The passes heard now, for the scheduler: (track, target, start,
    /// known end, value).
    pub(super) fn held_automation(&self) -> Vec<(usize, ParamTarget, f64, Option<f64>, f32)> {
        (self.song_capture_take.iter().flat_map(|take| &take.automation))
            .filter(|pass| pass.holding)
            .map(|pass| {
                let end = pass.released.and(pass.hold_end);
                (pass.track, pass.target.clone(), pass.start(), end, pass.value())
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
            // Held at Stop: the clip it was let go under, if it stops there.
            let released = pass.released.unwrap_or(stop).min(stop - 1.0e-6).max(start);
            let end = pass.hold_end.unwrap_or_else(|| {
                if pass.until_stop {
                    return stop;
                }
                let arranged = self
                    .state
                    .with_scenes(|scenes| arranged_at(arrangement, scenes, pass.track, released));
                match arranged {
                    Arranged::Until(end) => end,
                    // Set before the first note of the take it was meant for.
                    Arranged::Next(start, end) if start < stop => end,
                    Arranged::Next(start, _) => start,
                    Arranged::Nothing => stop,
                }
            });
            let end = end.max(released).max(start + SHORTEST);
            let again = (passes[index + 1..].iter())
                .find(|next| next.track == pass.track && next.target == pass.target);
            let end = again.map_or(end, |next| end.min(next.start()));
            if end <= start {
                continue;
            }
            arrangement.write_automation(
                pass.track,
                &pass.target,
                (start, end),
                pass.curve(end),
                pass.shape,
            )?;
        }
        Ok(())
    }

    /// Set `target` of `track` to `value` by hand over the automation that
    /// is driving it. `false`: none is, and the caller edits the pattern's
    /// value. Back to Arrangement or the next Play lets go.
    pub fn override_automation(&mut self, track: usize, target: &ParamTarget, value: f32) -> bool {
        if self.take_recording_active() || self.automation_suspended(track) {
            return false;
        }
        let Some(param) = self.automatable_param(track, target) else {
            return false;
        };
        if !self.macro_engine.automates(&param.key) {
            return false;
        }
        let value = value.clamp(param.range.0, param.range.1);
        let target = self.stored_automation_target(track, &param);
        self.automation_overrides.insert((track, target), value);
        true
    }

    /// Whether automation of `track` is overridden by hand.
    pub fn automation_overridden(&self, track: usize) -> bool {
        self.automation_overrides.keys().any(|(on, _)| *on == track)
    }

    pub fn any_automation_overridden(&self) -> bool {
        !self.automation_overrides.is_empty()
    }

    /// What automation plays `target` of `track` at now, or the value set by
    /// hand over it.
    pub fn automated_value(&self, track: usize, target: &ParamTarget) -> Option<f32> {
        let param = self.automatable_param(track, target)?;
        (self.macro_engine.automates(&param.key))
            .then(|| self.macro_engine.overrides().get(&param.key).copied())
            .flatten()
    }

    /// Let the automation overridden by hand play again: `track`'s, or all.
    /// Whether there was any.
    pub(super) fn release_automation_overrides(&mut self, track: Option<usize>) -> bool {
        let before = self.automation_overrides.len();
        self.automation_overrides.retain(|(on, _), _| track.is_some_and(|track| track != *on));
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
        track: usize,
        slot: usize,
        index: usize,
    ) -> Option<ParamTarget> {
        let effect = self.graph.effect_descriptors.get(track)?.get(slot)?;
        let param = effect.params.get(index)?.name.clone();
        let target =
            ParamTarget::EffectParam { slot, effect: effect.name.clone(), param, param_id: None };
        (self.automatable_param(track, &target)?.index == Some(index)).then_some(target)
    }

    pub fn rack_macro_automation_target(id: RackMacroId) -> ParamTarget {
        ParamTarget::RackMacroParam { macro_id: id.index() as _ }
    }
}
