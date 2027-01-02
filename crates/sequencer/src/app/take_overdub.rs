//! Arrangement overdub: the transport's `+` (`transport.take-overdub`).
//!
//! With it on, a recorded take is mixed with the notes its lane already
//! plays instead of replacing them. The merge runs once, inside the capture
//! commit: the pending lane is rebuilt as the lane's existing notes plus the
//! recorded ones, and is then registered and painted like any other take. So
//! the clip under it is replaced by one that holds both, in the pass's
//! single undo entry.

use std::collections::HashMap;
use std::rc::Rc;

use crate::groove::{step_active, step_timebase};
use crate::sequencer::{
    bar_of_step, LaneClip, LaneSource, PatternId, ProjectArrangement, ProjectScenes, StepParam,
    TakeId, TrackPatternData, MAX_STEPS,
};

use super::take_edit::TAKE_MAX_LEN_STEPS;
use super::take_recording::PendingTakeLane;

/// Beats this close are the same beat (offsets are stored in fractional
/// steps, so positions pick up rounding).
const EPS_BEATS: f64 = 1e-6;
/// As [`EPS_BEATS`], in steps of the take.
const EPS_STEPS: f64 = 1e-4;

#[derive(Clone, Copy)]
struct Note {
    transpose: f32,
    duration: f32,
    delay: f32,
}

/// The notes `step` plays, as the scheduler reads them: its chord, or the
/// single note its params describe when it has none.
fn step_notes(data: &TrackPatternData, step: usize) -> Vec<Note> {
    let params = &data.step_data[step];
    let step_duration = params[StepParam::Duration.index()];
    let chord = &data.chord_snapshot;
    let transposes = chord.steps.get(step).map_or(&[][..], Vec::as_slice);
    if transposes.is_empty() {
        return vec![Note {
            transpose: params[StepParam::Transpose.index()],
            duration: step_duration,
            delay: params[StepParam::Delay.index()],
        }];
    }
    let lane = |lane: &Vec<Vec<f32>>, note: usize| {
        lane.get(step).and_then(|notes| notes.get(note)).copied()
    };
    (transposes.iter().enumerate())
        .map(|(note, &transpose)| Note {
            transpose,
            duration: lane(&chord.durations, note)
                .filter(|duration| *duration > 0.0)
                .unwrap_or(step_duration),
            delay: lane(&chord.delays, note).unwrap_or(0.0),
        })
        .collect()
}

/// Write `notes` as `step`'s chord, keeping the step's transpose on its
/// first note as every other note writer does.
fn set_step_notes(data: &mut TrackPatternData, step: usize, notes: &[Note]) {
    let chord = &mut *data.chord_snapshot;
    for lane in [&mut chord.steps, &mut chord.durations, &mut chord.delays] {
        lane[step].clear();
    }
    data.chord_snapshot.set_step_ids(step, Vec::new());
    for note in notes.iter().take(crate::audio::MAX_VOICES) {
        data.chord_snapshot
            .push_note(step, note.transpose, note.duration, note.delay);
    }
    if let Some(first) = notes.first() {
        data.step_data[step][StepParam::Transpose.index()] = first.transpose;
    }
}

/// Pool patterns by id, each composed once: a lane's clips are cut at every
/// song row, so one source is often read many times.
type Sources = HashMap<PatternId, Option<Rc<TrackPatternData>>>;

/// The take under construction: `len` steps from `start_beat`.
struct MergedTake {
    start_beat: f64,
    step_beats: f64,
    len: usize,
    chunks: Vec<TrackPatternData>,
}

impl MergedTake {
    /// Add source step `src_step`, which fires at `beat` and whose steps
    /// last `src_step_beats`. A source step on the take's own grid is copied
    /// whole (params, chord, p-locks); off it, each note lands on the step it
    /// falls in with the remainder as its delay.
    fn add_source_step(
        &mut self,
        src: &TrackPatternData,
        src_step: usize,
        beat: f64,
        src_step_beats: f64,
    ) {
        if !step_active(src, src_step) {
            return;
        }
        // A take plays no bar transpose of its own: bake the source's in.
        let bar = src.bar_transpose_snapshot[bar_of_step(src_step)];
        let mut notes = step_notes(src, src_step);
        for note in &mut notes {
            note.transpose += bar;
        }
        let position = (beat - self.start_beat) / self.step_beats;
        let ratio = src_step_beats / self.step_beats;
        let on_grid = (position - position.round()).abs() < EPS_STEPS && (ratio - 1.0).abs() < 1e-9;
        if on_grid {
            self.place(position.round() as usize, src, src_step, &notes, false);
            return;
        }
        for note in notes {
            let at = position + f64::from(note.delay) * ratio + EPS_STEPS;
            let step = at.floor().max(0.0);
            self.place(
                step as usize,
                src,
                src_step,
                &[Note {
                    transpose: note.transpose,
                    duration: (f64::from(note.duration) * ratio) as f32,
                    delay: ((at - step - EPS_STEPS).max(0.0)) as f32,
                }],
                false,
            );
        }
    }

    /// Put `notes` of `src`'s `src_step` on take step `dst`. The first source
    /// to reach a step brings its params and p-locks; later ones add notes.
    /// A `recorded` step is the newer one: it brings its velocity, and when
    /// it replaces every note on the step, all its params and p-locks.
    fn place(
        &mut self,
        dst: usize,
        src: &TrackPatternData,
        src_step: usize,
        notes: &[Note],
        recorded: bool,
    ) {
        if dst >= self.len {
            return;
        }
        let chunk = &mut self.chunks[dst / MAX_STEPS];
        let local = dst % MAX_STEPS;
        if step_active(chunk, local) {
            // The same pitch again on one step is the newer note, not two.
            let mut merged: Vec<Note> = step_notes(chunk, local)
                .into_iter()
                .filter(|old| notes.iter().all(|new| new.transpose != old.transpose))
                .collect();
            // Past the voice limit, older notes make room for the new ones.
            merged.truncate(crate::audio::MAX_VOICES.saturating_sub(notes.len()));
            if !(recorded && merged.is_empty()) {
                merged.extend_from_slice(notes);
                set_step_notes(chunk, local, &merged);
                if recorded {
                    let velocity = StepParam::Velocity.index();
                    chunk.step_data[local][velocity] = src.step_data[src_step][velocity];
                }
                return;
            }
        }
        chunk.copy_step_content_from(local, src, src_step);
        chunk.copy_step_locks_from(local, src, src_step);
        // The take's beats already hold what these resolved to.
        chunk.timebase_plock_snapshot[local] = None;
        chunk.step_data[local][StepParam::Sync.index()] = StepParam::Sync.default_value();
        chunk.step_data[local][StepParam::Delay.index()] = StepParam::Delay.default_value();
        set_step_notes(chunk, local, notes);
        chunk.step_data[local][StepParam::Duration.index()] =
            notes.first().map_or(1.0, |note| note.duration);
    }

    /// Add what `clip` plays inside the take.
    fn add_clip(
        &mut self,
        scenes: &ProjectScenes,
        sources: &mut Sources,
        track: usize,
        clip: &LaneClip,
    ) {
        let end_beat = self.start_beat + self.len as f64 * self.step_beats;
        let from = clip.start_beat.max(self.start_beat) - EPS_BEATS;
        let to = clip.end_beat.min(end_beat) - EPS_BEATS;
        if to <= from {
            return;
        }
        let Some(pool) = scenes.track_pools.get(track) else {
            return;
        };
        let mut source = |id: PatternId| {
            sources.entry(id).or_insert_with(|| pool.get(id).map(Rc::new)).clone()
        };
        match clip.source {
            LaneSource::Empty => {}
            LaneSource::Pattern(id) => {
                let Some(data) = source(id) else {
                    return;
                };
                let geometry = data.step_geometry();
                let steps = geometry.loop_start()..geometry.loop_start() + geometry.loop_len();
                let step_beats = |step: usize| {
                    step_timebase(&data, step).step_beats(geometry.loop_len())
                };
                let cycle = geometry.cycle_beats();
                let origin = clip.start_beat - geometry.beats_at_steps(clip.offset_steps);
                let mut pass = ((from - origin) / cycle).floor().max(0.0);
                while origin + pass * cycle < to {
                    for step in steps.clone() {
                        let beat = origin + pass * cycle + geometry.beats_at_steps(step as f64);
                        if beat >= from && beat < to {
                            self.add_source_step(&data, step, beat, step_beats(step));
                        }
                    }
                    pass += 1.0;
                }
            }
            LaneSource::Take(id) => {
                let Some(take) = scenes.take_pools.get(track).and_then(|takes| takes.get(id)) else {
                    return;
                };
                let chunks: Vec<_> = take.chunks.iter().map(|chunk| source(*chunk)).collect();
                let Some(Some(first)) = chunks.first() else {
                    return;
                };
                let step_beats = first.track_params.timebase.step_beats(MAX_STEPS);
                let origin = clip.start_beat - clip.offset_steps * step_beats;
                for step in 0..take.total_len_steps as usize {
                    let beat = origin + step as f64 * step_beats;
                    if beat < from || beat >= to {
                        continue;
                    }
                    if let Some(Some(chunk)) = chunks.get(step / MAX_STEPS) {
                        self.add_source_step(chunk, step % MAX_STEPS, beat, step_beats);
                    }
                }
            }
        }
    }
}

/// What each track's lane plays in `arrangement`, for [`overdub_lane`].
pub(super) fn playing_lanes(
    arrangement: &ProjectArrangement,
    scenes: &ProjectScenes,
) -> Result<Vec<Vec<LaneClip>>, String> {
    let song = crate::sequencer::compile_arrangement(arrangement, scenes)?;
    Ok(crate::sequencer::project_lanes(&song, scenes))
}

/// `lane` with the notes `track` already plays under it, per `clips` (the
/// track's resolved lane) mixed in.
///
/// A take clip under it that shares its grid and its sound is taken up whole,
/// so overdubbing in the middle of a take leaves one clip rather than three.
/// Of a take with another sound (the merged take can only have one) or a
/// pattern clip, which may loop for a long way, only the recorded span is
/// taken; it keeps playing on either side.
pub(super) fn overdub_lane(
    arrangement: &ProjectArrangement,
    scenes: &ProjectScenes,
    clips: &[LaneClip],
    track: usize,
    lane: &PendingTakeLane,
) -> PendingTakeLane {
    let step_beats = lane.step_beats;
    let recorded_steps = f64::from(lane.total_len_steps());
    // Steps the take reaches back before the punch-in, and its end after it.
    let (mut before, mut end) = (0.0_f64, recorded_steps);
    let punch_out = lane.punch_out_beat();
    for clip in arrangement.track_lanes.get(track).into_iter().flatten() {
        let take = clip
            .take_id
            .and_then(|id| scenes.take_pools.get(track)?.get(TakeId(id)));
        if take.is_none_or(|take| Some(take.sound) != lane.sound)
            || clip.start_beat >= punch_out - EPS_BEATS
            || clip.end_beat <= lane.punch_in_beat + EPS_BEATS
        {
            continue;
        }
        let on_grid = |steps: f64| (steps - steps.round()).abs() < EPS_STEPS;
        let head = (lane.punch_in_beat - clip.start_beat) / step_beats;
        let tail = (clip.end_beat - lane.punch_in_beat) / step_beats;
        if on_grid(head) {
            before = before.max(head.round());
        }
        if on_grid(tail) {
            end = end.max(tail.round());
        }
    }
    if before + end > f64::from(TAKE_MAX_LEN_STEPS) {
        (before, end) = (0.0, recorded_steps);
    }
    let shift = before as usize;
    let len = (before + end) as usize;

    let mut merged = MergedTake {
        start_beat: lane.punch_in_beat - before * step_beats,
        step_beats,
        len,
        chunks: vec![lane.template.clone(); len.div_ceil(MAX_STEPS)],
    };
    let mut sources = Sources::new();
    for clip in clips {
        merged.add_clip(scenes, &mut sources, track, clip);
    }
    for (index, chunk) in lane.chunks.iter().enumerate() {
        for step in (0..MAX_STEPS).filter(|&step| step_active(chunk, step)) {
            let notes = step_notes(chunk, step);
            merged.place(shift + index * MAX_STEPS + step, chunk, step, &notes, true);
        }
    }
    PendingTakeLane {
        punch_in_beat: merged.start_beat,
        chunks: merged.chunks,
        max_end_steps: len as f64,
        step_beats,
        template: lane.template.clone(),
        sound: lane.sound,
    }
}
