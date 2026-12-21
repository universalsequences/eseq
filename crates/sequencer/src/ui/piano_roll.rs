use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use eseqlisp::vm::Value;
use eseqlisp::Runtime;

use sequencer::app::focus::EditFocus;
use sequencer::quantize::{quantize_step_time, QuantizeGrid};
use sequencer::sequencer::{
    NoteId, PatternId, SequencerState, StepParam, TakeId, Timebase, TrackPatternData, MAX_STEPS,
    NUM_PARAMS,
};

pub(crate) const PIANO_ROLL_ID_STRIDE: usize = 16;
pub(crate) const PIANO_ROLL_MIN_TRANSPOSE: i32 = -48;
pub(crate) const PIANO_ROLL_MAX_TRANSPOSE: i32 = 48;
pub(crate) const PIANO_ROLL_MIN_DURATION: f32 = 0.03125;

/// One step's parameters, by `StepParam::index`.
pub(crate) type StepValues = [f32; NUM_PARAMS];

/// One step's notes and parameters ([`PianoRollLanes::step_rows_batch`]).
pub(crate) type StepRow = (Vec<PianoRollNote>, StepValues);

#[derive(Clone, Copy, Debug)]
pub(crate) struct PianoRollNote {
    pub(crate) transpose: f32,
    pub(crate) duration: f32,
    pub(crate) delay: f32,
    /// The note's model id ([`NoteId`]); `0`: none (a step's single note
    /// held by its step parameters, or a new note: the writers give it a
    /// fresh one).
    pub(crate) id: NoteId,
}

/// Notes compare by their values; `id` is identity, not content.
impl PartialEq for PianoRollNote {
    fn eq(&self, other: &Self) -> bool {
        (self.transpose, self.duration, self.delay)
            == (other.transpose, other.duration, other.delay)
    }
}

/// Which note storage the piano roll is pointed at (clip-edit-target spec 3),
/// the UI projection of `sequencer::app::focus::EditFocus`. Shared with the
/// `seq-piano-roll-action` native through a cell the reactive tick refreshes;
/// the host-command layer re-resolves from `App` authoritatively.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PianoRollFocusSpec {
    /// The live mirror lanes (follow mode / effective pattern) — today's path.
    Live,
    /// A pinned pool pattern that is not currently effective.
    Pool(PatternId),
    /// A pinned take: the continuous take-step axis over its chunk patterns.
    Take(TakeId),
}

impl PianoRollFocusSpec {
    pub(crate) fn from_focus(focus: EditFocus) -> Self {
        match focus {
            EditFocus::Live { .. } => PianoRollFocusSpec::Live,
            EditFocus::Pattern { pattern, .. } => PianoRollFocusSpec::Pool(pattern),
            EditFocus::Take { take, .. } => PianoRollFocusSpec::Take(take),
        }
    }

    /// Where its edits land, by name: `live`, `pattern` or `take`
    /// (`piano-roll.focus-kind`).
    pub(crate) fn kind_name(self) -> &'static str {
        match self {
            PianoRollFocusSpec::Live => "live",
            PianoRollFocusSpec::Pool(_) => "pattern",
            PianoRollFocusSpec::Take(_) => "take",
        }
    }
}

/// The loop-window overlay of `track`'s focus (spec 5), sentinel-shaped for
/// the float channels: the start marker at the clip's offset (-1: none),
/// the played window when the span is under one source pass, the repeat
/// count when it covers several (0: none).
pub(crate) fn piano_roll_window(
    app: &sequencer::app::App,
    track: usize,
) -> (f64, Option<(f64, f64)>, f64) {
    let overlay = app.focus_window_overlay(track);
    (
        overlay.map_or(-1.0, |(marker, _, _)| marker),
        overlay.and_then(|(_, span, _)| span),
        overlay.and_then(|(_, _, repeat)| repeat).unwrap_or(0.0),
    )
}

pub(crate) type SharedPianoRollFocus = Arc<Mutex<PianoRollFocusSpec>>;

pub(crate) fn new_shared_piano_roll_focus() -> SharedPianoRollFocus {
    Arc::new(Mutex::new(PianoRollFocusSpec::Live))
}

/// Where an implicit note's host id is registered: its track, focus and
/// key (step, transpose and offset bits, `-0.0` as `0.0`).
type ImplicitNoteKey = (usize, PianoRollFocusSpec, usize, u32, u32);

thread_local! {
    /// The ids the host kinds gave notes the model holds no id for (a step's
    /// single note held by its step parameters, spec §14.2j), for the
    /// piano roll's source. Every reader of [`PianoRollLanes`] reports such
    /// a note with its id, so every writer that rewrites its step (a note
    /// added beside it, the legacy piano roll's edits) stores it in the
    /// model: its handle keeps naming it.
    static IMPLICIT_NOTE_IDS: std::cell::RefCell<HashMap<ImplicitNoteKey, NoteId>> =
        std::cell::RefCell::new(HashMap::new());
}

fn implicit_note_key(
    track: usize,
    focus: PianoRollFocusSpec,
    step: usize,
    note: &PianoRollNote,
) -> ImplicitNoteKey {
    let bits = |value: f32| (value + 0.0).to_bits();
    (track, focus, step, bits(note.transpose), bits(note.delay))
}

/// Register the host ids of `track`'s (with `focus`) id-less notes: each
/// (step, note, id); replaces every earlier registration.
pub(crate) fn set_implicit_note_ids(
    track: usize,
    focus: PianoRollFocusSpec,
    notes: impl IntoIterator<Item = (usize, PianoRollNote, NoteId)>,
) {
    IMPLICIT_NOTE_IDS.with(|ids| {
        let mut ids = ids.borrow_mut();
        ids.clear();
        for (step, note, id) in notes {
            ids.insert(implicit_note_key(track, focus, step, &note), id);
        }
    });
}

/// Forget every registered implicit note id.
pub(crate) fn clear_implicit_note_ids() {
    IMPLICIT_NOTE_IDS.with(|ids| ids.borrow_mut().clear());
}

/// The ONE reader/writer for piano-roll note entries (spec 3.4, locked
/// decision 6): every piano-roll code path goes through this handle, which
/// addresses the live lanes, a pool pattern, or a take's chunk patterns
/// according to the resolved focus. There is deliberately no second copy of
/// the note-entry logic for pool storage — `data_*` below are the same
/// semantics over `TrackPatternData`.
pub(crate) struct PianoRollLanes {
    state: Arc<SequencerState>,
    track: usize,
    focus: PianoRollFocusSpec,
    /// `(chunks, total_len_steps)` for a take focus, resolved once at
    /// construction: `state.track_take` locks `pattern.scenes` (which song
    /// playback also needs) and clones the whole `TrackTake`, so reading it
    /// per step would cost a lock + clone per note lookup.
    take_shape: Option<(Vec<PatternId>, usize)>,
}

impl PianoRollLanes {
    pub(crate) fn new(
        state: &Arc<SequencerState>,
        track: usize,
        focus: PianoRollFocusSpec,
    ) -> Self {
        let take_shape = match focus {
            PianoRollFocusSpec::Take(take) => state
                .track_take(track, take)
                .map(|take| (take.chunks.clone(), take.total_len_steps as usize)),
            _ => None,
        };
        Self {
            state: state.clone(),
            track,
            focus,
            take_shape,
        }
    }

    pub(crate) fn live(state: &Arc<SequencerState>, track: usize) -> Self {
        Self::new(state, track, PianoRollFocusSpec::Live)
    }

    pub(crate) fn track(&self) -> usize {
        self.track
    }

    pub(crate) fn focus(&self) -> PianoRollFocusSpec {
        self.focus
    }

    /// `(chunks, total_len_steps)` for a take focus, from the cache.
    fn take_shape(&self) -> Option<(&[PatternId], usize)> {
        self.take_shape
            .as_ref()
            .map(|(chunks, total)| (chunks.as_slice(), *total))
    }

    /// The focus axis length in steps (pattern `num_steps`, take playable
    /// length), clamped to at least 1.
    pub(crate) fn num_steps(&self) -> usize {
        let steps = match self.focus {
            PianoRollFocusSpec::Live => self.state.pattern.track_params[self.track]
                .get_num_steps()
                .min(MAX_STEPS),
            PianoRollFocusSpec::Pool(pattern) => self
                .state
                .with_pool_pattern(self.track, pattern, |data| data.track_params.num_steps)
                .unwrap_or(16)
                .min(MAX_STEPS),
            PianoRollFocusSpec::Take(_) => self.take_shape().map(|(_, total)| total).unwrap_or(16),
        };
        steps.max(1)
    }

    /// The focus source's step timebase (the live track's, the pinned pool
    /// pattern's, or the take's first chunk).
    pub(crate) fn timebase(&self) -> Timebase {
        match self.focus {
            PianoRollFocusSpec::Live => self.state.pattern.track_params[self.track].get_timebase(),
            PianoRollFocusSpec::Pool(pattern) => self
                .state
                .with_pool_pattern(self.track, pattern, |data| data.track_params.timebase)
                .unwrap_or(Timebase::Sixteenth),
            PianoRollFocusSpec::Take(_) => self
                .take_shape()
                .and_then(|(chunks, _)| chunks.first().copied())
                .and_then(|chunk| {
                    self.state
                        .with_pool_pattern(self.track, chunk, |data| data.track_params.timebase)
                })
                .unwrap_or(Timebase::Sixteenth),
        }
    }

    /// Beats per step of the focus source. A take resolves its timebase
    /// against its first chunk's length, not the whole take: `Polyrhythm`
    /// divides one bar by the pattern's step count.
    pub(crate) fn step_beats(&self) -> f64 {
        let pattern_steps = match self.focus {
            PianoRollFocusSpec::Take(_) => self
                .take_shape()
                .and_then(|(chunks, _)| chunks.first().copied())
                .and_then(|chunk| {
                    self.state
                        .with_pool_pattern(self.track, chunk, |data| data.track_params.num_steps)
                })
                .unwrap_or(MAX_STEPS)
                .clamp(1, MAX_STEPS),
            PianoRollFocusSpec::Live | PianoRollFocusSpec::Pool(_) => self.num_steps(),
        };
        self.timebase().step_beats(pattern_steps)
    }

    /// Upper bound of addressable steps: `MAX_STEPS` for pattern targets, the
    /// chunk span for takes (item ids are `step * 16 + voice`, so the take
    /// axis simply extends the id space past `MAX_STEPS`).
    fn step_capacity(&self) -> usize {
        match self.focus {
            PianoRollFocusSpec::Live | PianoRollFocusSpec::Pool(_) => MAX_STEPS,
            PianoRollFocusSpec::Take(_) => self
                .take_shape()
                .map(|(chunks, _)| chunks.len() * MAX_STEPS)
                .unwrap_or(MAX_STEPS),
        }
    }

    /// The (step, voice) of piano roll item `id`, within the focus's steps.
    pub(crate) fn item_parts(&self, id: u64) -> Option<(usize, usize)> {
        let id = id as usize;
        let step = id / PIANO_ROLL_ID_STRIDE;
        let voice_idx = id % PIANO_ROLL_ID_STRIDE;
        (step < self.step_capacity()).then_some((step, voice_idx))
    }

    /// Map a take-axis step onto its owning chunk pattern and local step;
    /// identity for pattern targets. `None` past the take's playable end (the
    /// silent tail must not accept notes, takes spec 6.1).
    fn resolve_step(&self, step: usize) -> Option<(PianoRollStepAddress, usize)> {
        match self.focus {
            PianoRollFocusSpec::Live => {
                (step < MAX_STEPS).then_some((PianoRollStepAddress::Live, step))
            }
            PianoRollFocusSpec::Pool(pattern) => {
                (step < MAX_STEPS).then_some((PianoRollStepAddress::Pool(pattern), step))
            }
            PianoRollFocusSpec::Take(_) => {
                let (chunks, total_len) = self.take_shape()?;
                if step >= total_len {
                    return None;
                }
                let chunk = chunks.get(step / MAX_STEPS).copied()?;
                Some((PianoRollStepAddress::Pool(chunk), step % MAX_STEPS))
            }
        }
    }

    pub(crate) fn note_entries(&self, step: usize) -> Vec<PianoRollNote> {
        let Some((address, local)) = self.resolve_step(step) else {
            return Vec::new();
        };
        let mut notes = match address {
            PianoRollStepAddress::Live => live_note_entries(&self.state, self.track, local),
            PianoRollStepAddress::Pool(pattern) => self
                .state
                .with_pool_pattern(self.track, pattern, |data| data_note_entries(data, local))
                .unwrap_or_default(),
        };
        self.seed_implicit_ids(step, &mut notes);
        notes
    }

    /// Give `step`'s id-less notes the ids the host registered for them.
    fn seed_implicit_ids(&self, step: usize, notes: &mut [PianoRollNote]) {
        if notes.iter().all(|note| note.id != 0) {
            return;
        }
        IMPLICIT_NOTE_IDS.with(|ids| {
            let ids = ids.borrow();
            for note in notes.iter_mut().filter(|note| note.id == 0) {
                let key = implicit_note_key(self.track, self.focus, step, note);
                note.id = ids.get(&key).copied().unwrap_or(0);
            }
        });
    }

    /// Notes for `0..num_steps` in one pass. Unlike per-step `note_entries`,
    /// this opens `pattern.scenes` once per distinct pool pattern (once total
    /// for a pool focus, once per chunk for a take) instead of once per step —
    /// the items build walks the whole axis on every sync.
    pub(crate) fn note_entries_batch(&self, num_steps: usize) -> Vec<Vec<PianoRollNote>> {
        let mut steps = self.steps_batch(
            num_steps,
            |step| live_note_entries(&self.state, self.track, step),
            data_note_entries,
        );
        for (step, notes) in steps.iter_mut().enumerate() {
            self.seed_implicit_ids(step, notes);
        }
        steps
    }

    /// [`Self::note_entries_batch`] with each step's parameters (by
    /// `StepParam::index`), read under the same lock. The host kinds' read:
    /// the model's ids as they are (no registered implicit ids).
    pub(crate) fn step_rows_batch(&self, num_steps: usize) -> Vec<StepRow> {
        self.steps_batch(
            num_steps,
            |step| {
                let data = &self.state.pattern.step_data[self.track];
                let values = StepParam::ALL.map(|param| data.get(step, param));
                (live_note_entries(&self.state, self.track, step), values)
            },
            |data, step| {
                let values = (data.step_data.get(step).copied())
                    .unwrap_or_else(|| StepParam::ALL.map(StepParam::default_value));
                (data_note_entries(data, step), values)
            },
        )
    }

    /// One value per step for `0..num_steps`: `live` for the live lanes,
    /// else `pool` per (pool pattern, local step), each pattern opened once.
    fn steps_batch<T: Clone + Default>(
        &self,
        num_steps: usize,
        live: impl Fn(usize) -> T,
        pool: impl Fn(&TrackPatternData, usize) -> T,
    ) -> Vec<T> {
        let mut out = vec![T::default(); num_steps];
        match self.focus {
            PianoRollFocusSpec::Live => {
                for step in 0..num_steps.min(MAX_STEPS) {
                    out[step] = live(step);
                }
            }
            PianoRollFocusSpec::Pool(pattern) => {
                self.state.with_pool_pattern(self.track, pattern, |data| {
                    for step in 0..num_steps.min(MAX_STEPS) {
                        out[step] = pool(data, step);
                    }
                });
            }
            PianoRollFocusSpec::Take(_) => {
                let Some((chunks, total_len)) = self.take_shape() else {
                    return out;
                };
                let end = num_steps.min(total_len);
                for (chunk_idx, pattern) in chunks.iter().enumerate() {
                    let base = chunk_idx * MAX_STEPS;
                    if base >= end {
                        break;
                    }
                    let chunk_end = (base + MAX_STEPS).min(end);
                    self.state.with_pool_pattern(self.track, *pattern, |data| {
                        for step in base..chunk_end {
                            out[step] = pool(data, step - base);
                        }
                    });
                }
            }
        }
        out
    }

    pub(crate) fn set_note_entries(&self, step: usize, notes: &[PianoRollNote]) {
        let Some((address, local)) = self.resolve_step(step) else {
            return;
        };
        let notes = normalized_piano_roll_notes(notes);
        match address {
            PianoRollStepAddress::Live => {
                live_set_note_entries(&self.state, self.track, local, &notes)
            }
            PianoRollStepAddress::Pool(pattern) => {
                self.state
                    .with_pool_pattern_mut(self.track, pattern, |data| {
                        data_set_note_entries(data, local, &notes)
                    });
            }
        }
    }

    pub(crate) fn set_step_param(&self, step: usize, param: StepParam, value: f32) {
        let Some((address, local)) = self.resolve_step(step) else {
            return;
        };
        match address {
            PianoRollStepAddress::Live => {
                self.state.set_step_param_no_publish(self.track, local, param, value);
            }
            PianoRollStepAddress::Pool(pattern) => {
                self.state.with_pool_pattern_mut(self.track, pattern, |data| {
                    let value = value.clamp(param.min(), param.max());
                    let previous = data.step_data[local][param.index()];
                    data.step_data[local][param.index()] = value;
                    let delta = value - previous;
                    // Match the live step-parameter setter: transpose moves
                    // every chord voice; duration shifts explicit durations.
                    if param == StepParam::Transpose {
                        for note in data.chord_snapshot.steps.get_mut(local).into_iter().flatten() {
                            *note += delta;
                        }
                    } else if param == StepParam::Duration {
                        for duration in data.chord_snapshot.durations.get_mut(local).into_iter().flatten() {
                            if *duration > 0.0 {
                                *duration = (*duration + delta).clamp(param.min(), param.max());
                            }
                        }
                    }
                });
            }
        }
    }

    /// One step parameter of the focused source, `default_value()` when the
    /// step is unaddressable.
    pub(crate) fn step_param(&self, step: usize, param: StepParam) -> f32 {
        let Some((address, local)) = self.resolve_step(step) else {
            return param.default_value();
        };
        match address {
            PianoRollStepAddress::Live => self.state.pattern.step_data[self.track].get(local, param),
            PianoRollStepAddress::Pool(pattern) => self
                .state
                .with_pool_pattern(self.track, pattern, |data| {
                    data.step_data
                        .get(local)
                        .map(|params| params[param.index()])
                        .unwrap_or(param.default_value())
                })
                .unwrap_or(param.default_value()),
        }
    }
}

#[derive(Clone, Copy)]
enum PianoRollStepAddress {
    Live,
    Pool(PatternId),
}

fn live_note_entries(state: &Arc<SequencerState>, track: usize, step: usize) -> Vec<PianoRollNote> {
    let step_duration = state.pattern.step_data[track]
        .get(step, StepParam::Duration)
        .max(PIANO_ROLL_MIN_DURATION);
    let step_delay =
        piano_roll_sanitize_delay(state.pattern.step_data[track].get(step, StepParam::Delay));
    let chord_count = state.pattern.chord_data[track].count(step);
    if chord_count == 0 {
        if state.pattern.patterns[track].is_active(step) {
            vec![PianoRollNote {
                transpose: state.pattern.step_data[track].get(step, StepParam::Transpose),
                duration: step_duration,
                delay: step_delay,
                id: 0,
            }]
        } else {
            Vec::new()
        }
    } else {
        (0..chord_count)
            .map(|idx| {
                let duration = state.pattern.chord_data[track].get_duration(step, idx);
                PianoRollNote {
                    transpose: state.pattern.chord_data[track].get(step, idx),
                    duration: if duration > 0.0 {
                        duration
                    } else {
                        step_duration
                    },
                    delay: state.pattern.chord_data[track].get_delay(step, idx),
                    id: state.pattern.chord_data[track].get_id(step, idx),
                }
            })
            .collect()
    }
}

fn data_note_entries(data: &TrackPatternData, step: usize) -> Vec<PianoRollNote> {
    let Some(params) = data.step_data.get(step) else {
        return Vec::new();
    };
    let step_duration = params[StepParam::Duration.index()].max(PIANO_ROLL_MIN_DURATION);
    let step_delay = piano_roll_sanitize_delay(params[StepParam::Delay.index()]);
    let chord = &data.chord_snapshot;
    let notes = chord.steps.get(step).cloned().unwrap_or_default();
    if notes.is_empty() {
        let active = data.track_bits[step / 64] >> (step % 64) & 1 == 1;
        if active {
            vec![PianoRollNote {
                transpose: params[StepParam::Transpose.index()],
                duration: step_duration,
                delay: step_delay,
                id: 0,
            }]
        } else {
            Vec::new()
        }
    } else {
        notes
            .iter()
            .enumerate()
            .map(|(idx, transpose)| {
                let duration = chord
                    .durations
                    .get(step)
                    .and_then(|lane| lane.get(idx))
                    .copied()
                    .unwrap_or(0.0);
                PianoRollNote {
                    transpose: *transpose,
                    duration: if duration > 0.0 {
                        duration
                    } else {
                        step_duration
                    },
                    delay: chord
                        .delays
                        .get(step)
                        .and_then(|lane| lane.get(idx))
                        .copied()
                        .unwrap_or(0.0),
                    id: chord.id(step, idx),
                }
            })
            .collect()
    }
}

/// One note as the writers store it: transpose rounded and clamped,
/// duration and delay sanitized.
pub(crate) fn normalized_piano_roll_note(note: &PianoRollNote) -> PianoRollNote {
    PianoRollNote {
        transpose: note
            .transpose
            .round()
            .clamp(StepParam::Transpose.min(), StepParam::Transpose.max()),
        duration: piano_roll_sanitize_duration(note.duration),
        delay: piano_roll_sanitize_delay(note.delay),
        id: note.id,
    }
}

/// How many notes a step holds (both writers share the live chord lane's
/// capacity).
pub(crate) fn piano_roll_step_capacity() -> usize {
    sequencer::audio::MAX_VOICES.min(PIANO_ROLL_ID_STRIDE)
}

/// Round/clamp/sort/dedup — the shared normalization both writers apply.
fn normalized_piano_roll_notes(notes: &[PianoRollNote]) -> Vec<PianoRollNote> {
    let mut notes = notes
        .iter()
        .map(normalized_piano_roll_note)
        .collect::<Vec<_>>();
    notes.sort_by(|a, b| {
        (a.delay, a.transpose)
            .partial_cmp(&(b.delay, b.transpose))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    notes.dedup_by(|a, b| {
        (a.transpose - b.transpose).abs() < f32::EPSILON && (a.delay - b.delay).abs() < f32::EPSILON
    });
    // Both writers share the LIVE chord lane's capacity: `ChordData` refuses
    // notes past MAX_VOICES, and a pool pattern holding more than that would
    // truncate (and mis-index) when it becomes effective.
    notes.truncate(piano_roll_step_capacity());
    notes
}

fn live_set_note_entries(
    state: &Arc<SequencerState>,
    track: usize,
    step: usize,
    notes: &[PianoRollNote],
) {
    state.pattern.chord_data[track].clear_step(step);
    match notes {
        [] => state.pattern.patterns[track].set_step_active(step, false),
        notes => {
            let max_duration = notes
                .iter()
                .map(|note| note.duration)
                .fold(PIANO_ROLL_MIN_DURATION, f32::max);
            for note in notes {
                state.pattern.chord_data[track].add_note_with_id(
                    step,
                    note.transpose,
                    note.duration,
                    note.delay,
                    note.id,
                );
            }
            state.pattern.step_data[track].set(step, StepParam::Transpose, notes[0].transpose);
            state.pattern.step_data[track].set(step, StepParam::Duration, max_duration);
            state.pattern.step_data[track].set(step, StepParam::Delay, 0.0);
            state.pattern.patterns[track].set_step_active(step, true);
        }
    }
}

/// The pool twin of `live_set_note_entries` — same layout rules over the
/// stored `TrackPatternData` lanes (spec 3.4: one writer semantics, two
/// storage backends).
fn data_set_note_entries(data: &mut TrackPatternData, step: usize, notes: &[PianoRollNote]) {
    let word = step / 64;
    let mask = 1u64 << (step % 64);
    let chord = &mut *data.chord_snapshot;
    for lane in [
        &mut chord.steps,
        &mut chord.durations,
        &mut chord.delays,
    ] {
        if let Some(cell) = lane.get_mut(step) {
            cell.clear();
        }
    }
    let Some(params) = data.step_data.get_mut(step) else {
        return;
    };
    let ids = if data.chord_snapshot.steps.get(step).is_some() {
        (notes.iter())
            .map(|note| sequencer::sequencer::note_id_or_new(note.id))
            .collect()
    } else {
        Vec::new()
    };
    data.chord_snapshot.set_step_ids(step, ids);
    match notes {
        [] => data.track_bits[word] &= !mask,
        notes => {
            let max_duration = notes
                .iter()
                .map(|note| note.duration)
                .fold(PIANO_ROLL_MIN_DURATION, f32::max);
            for note in notes {
                if let Some(cell) = data.chord_snapshot.steps.get_mut(step) {
                    cell.push(note.transpose);
                }
                if let Some(cell) = data.chord_snapshot.durations.get_mut(step) {
                    cell.push(note.duration);
                }
                if let Some(cell) = data.chord_snapshot.delays.get_mut(step) {
                    cell.push(note.delay);
                }
            }
            params[StepParam::Transpose.index()] = notes[0].transpose;
            params[StepParam::Duration.index()] = max_duration;
            params[StepParam::Delay.index()] = 0.0;
            data.track_bits[word] |= mask;
        }
    }
}

fn piano_roll_sanitize_duration(duration: f32) -> f32 {
    duration.max(PIANO_ROLL_MIN_DURATION)
}

pub(crate) fn piano_roll_sanitize_delay(delay: f32) -> f32 {
    delay.clamp(StepParam::Delay.min(), StepParam::Delay.max())
}

pub(crate) fn piano_roll_time_to_step_delay(time: f64, num_steps: usize) -> (usize, f32) {
    let num_steps = num_steps.max(1);
    let clamped = time.clamp(0.0, num_steps as f64);
    if clamped >= num_steps as f64 {
        return (num_steps - 1, StepParam::Delay.max());
    }
    let step = clamped.floor() as usize;
    let delay = (clamped - step as f64) as f32;
    (step.min(num_steps - 1), piano_roll_sanitize_delay(delay))
}

#[derive(Clone)]
struct PianoRollMoveItem {
    id: u64,
    step: usize,
    transpose: f32,
    duration: f32,
    delay: f32,
    /// The note's model id, which the move carries.
    note_id: NoteId,
    /// Its step's drum-rack pad variant (`StepParam::Variant`), which the
    /// move carries to the destination step (rack pad variants spec §5).
    variant: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PianoRollDragKind {
    Move,
    Resize,
    Stretch,
}

pub(crate) struct PianoRollMoveState {
    kind: PianoRollDragKind,
    ids: Vec<u64>,
    anchor_id: u64,
    anchor_start: f32,
    anchor_lane: isize,
    originals: Vec<PianoRollMoveItem>,
    last_positions: Vec<PianoRollMoveItem>,
}

#[derive(Clone)]
pub(crate) struct PianoRollClipboardNote {
    start_offset: f32,
    transpose: f32,
    duration: f32,
}

pub(crate) type PianoRollClipboard = Arc<Mutex<Option<Vec<PianoRollClipboardNote>>>>;

pub(crate) fn new_piano_roll_clipboard() -> PianoRollClipboard {
    Arc::new(Mutex::new(None))
}

fn piano_roll_lane_to_transpose(lane: usize) -> f32 {
    (PIANO_ROLL_MAX_TRANSPOSE - lane as i32)
        .clamp(PIANO_ROLL_MIN_TRANSPOSE, PIANO_ROLL_MAX_TRANSPOSE) as f32
}

fn piano_roll_transpose_to_lane(transpose: f32) -> usize {
    (PIANO_ROLL_MAX_TRANSPOSE - transpose.round() as i32)
        .clamp(0, PIANO_ROLL_MAX_TRANSPOSE - PIANO_ROLL_MIN_TRANSPOSE) as usize
}

fn piano_roll_transpose_label(transpose: f32) -> String {
    let rounded = transpose.round() as i32;
    let pitch = rounded + 60;
    let name = match pitch.rem_euclid(12) {
        0 => "C",
        1 => "C#",
        2 => "D",
        3 => "D#",
        4 => "E",
        5 => "F",
        6 => "F#",
        7 => "G",
        8 => "G#",
        9 => "A",
        10 => "A#",
        _ => "B",
    };
    format!("{name}{}", 4 + rounded.div_euclid(12))
}

pub(crate) fn piano_roll_note_label(note: &PianoRollNote) -> String {
    let pitch = piano_roll_transpose_label(note.transpose);
    if note.delay.abs() < 0.001 {
        pitch
    } else {
        format!("{pitch} +{:.2}", note.delay)
    }
}

pub(crate) fn piano_roll_item_id(step: usize, voice_idx: usize) -> u64 {
    (step * PIANO_ROLL_ID_STRIDE + voice_idx.min(PIANO_ROLL_ID_STRIDE - 1)) as u64
}

fn piano_roll_find_note_index(
    lanes: &PianoRollLanes,
    step: usize,
    transpose: f32,
    duration: f32,
    delay: f32,
) -> Option<usize> {
    let notes = lanes.note_entries(step);
    notes
        .iter()
        .position(|note| {
            (note.transpose - transpose).abs() < f32::EPSILON
                && (note.duration - duration).abs() < f32::EPSILON
                && (note.delay - delay).abs() < f32::EPSILON
        })
        .or_else(|| {
            notes
                .iter()
                .position(|note| (note.transpose - transpose).abs() < f32::EPSILON)
        })
}

/// Where `step`'s notes sound on the focus axis (the automation lane's
/// point): from its earliest note's onset to where its last note ends;
/// `(step, step)` when it holds none: the host kinds' `focus-step.start` /
/// `end`.
pub(crate) fn piano_roll_step_span(step: usize, notes: &[PianoRollNote]) -> (f32, f32) {
    let at = step as f32;
    let Some(delay) = notes.iter().map(|note| note.delay).reduce(f32::min) else {
        return (at, at);
    };
    let start = at + piano_roll_sanitize_delay(delay);
    let end = (notes.iter())
        .map(|note| at + note.delay + note.duration)
        .fold(start, f32::max);
    (start, end)
}

/// Let the piano roll view fit the notes of a track it waits for
/// (`eseq.piano-roll/piano-roll-apply-pending-fit`, a no-op unless a fit is
/// pending for the track the piano roll now shows). The host kinds call it
/// after each note sync, as the notes of a newly shown track arrive.
/// Returns whether it fitted (the view's state moved).
pub(crate) fn apply_pending_piano_roll_fit(rt: &mut Runtime) -> bool {
    let Some(callback) = rt.global_value("eseq.piano-roll/piano-roll-apply-pending-fit") else {
        return false;
    };
    match rt.invoke(callback, vec![]) {
        Ok(fitted) => fitted == Some(Value::Bool(true)),
        Err(error) => {
            eprintln!("piano-roll pending fit failed: {error:?}");
            false
        }
    }
}

fn value_as_number(value: Option<&Value>) -> Option<f64> {
    match value {
        Some(Value::Number(n)) => Some(*n),
        _ => None,
    }
}

fn value_as_usize(value: Option<&Value>) -> Option<usize> {
    value_as_number(value).map(|n| n.max(0.0).round() as usize)
}

fn value_as_u64(value: Option<&Value>) -> Option<u64> {
    value_as_number(value).map(|n| n.max(0.0).round() as u64)
}

fn value_as_keyword_or_string(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::Keyword(s)) | Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    }
}

fn cloned_map(value: &Value) -> Result<HashMap<String, Value>, String> {
    let Value::Map(map) = value else {
        return Err("expected action map".to_string());
    };
    Ok(map
        .iter()
        .map(|(key, value)| (key.clone(), value.borrow().clone()))
        .collect())
}

fn parse_piano_roll_ids(value: Option<&Value>) -> Vec<u64> {
    let Some(Value::List(items)) = value else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| value_as_u64(Some(&item.borrow())))
        .collect()
}

pub(crate) fn piano_roll_action_mutates_pattern(action: &Value) -> bool {
    let Ok(map) = cloned_map(action) else {
        return false;
    };
    matches!(
        value_as_keyword_or_string(map.get("type")).as_deref(),
        Some(
            "delete-items"
                | "nudge-selection"
                | "move-items-absolute"
                | "resize-item-absolute"
                | "stretch-items"
                | "quantize-items"
                | "transform-items"
                | "paste-items"
                | "finish-create-item"
        )
    )
}

pub(crate) struct PianoRollHistoryPlan {
    pub(crate) label: &'static str,
    pub(crate) steps: Vec<usize>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PianoRollGestureCommand {
    Update(PianoRollDragKind),
    Finish(PianoRollDragKind),
}

pub(crate) fn piano_roll_gesture_command(action: &Value) -> Option<PianoRollGestureCommand> {
    let map = cloned_map(action).ok()?;
    match value_as_keyword_or_string(map.get("type"))?.as_str() {
        "move-items-absolute" => Some(PianoRollGestureCommand::Update(PianoRollDragKind::Move)),
        "resize-item-absolute" => Some(PianoRollGestureCommand::Update(PianoRollDragKind::Resize)),
        "stretch-items" => Some(PianoRollGestureCommand::Update(PianoRollDragKind::Stretch)),
        "finish-move-items" => Some(PianoRollGestureCommand::Finish(PianoRollDragKind::Move)),
        "finish-resize-items" => Some(PianoRollGestureCommand::Finish(PianoRollDragKind::Resize)),
        "finish-stretch-items" => Some(PianoRollGestureCommand::Finish(PianoRollDragKind::Stretch)),
        _ => None,
    }
}

pub(crate) fn piano_roll_gesture_touched_steps(
    lanes: &PianoRollLanes,
    move_state: &Arc<Mutex<Option<PianoRollMoveState>>>,
    action: &Value,
) -> Result<Vec<usize>, String> {
    let map = cloned_map(action)?;
    let action_type = value_as_keyword_or_string(map.get("type"))
        .ok_or_else(|| "piano roll action missing :type".to_string())?;
    let mut ids = parse_piano_roll_ids(map.get("ids"));
    if ids.is_empty() {
        if let Some(id) = value_as_u64(map.get("id")) {
            ids.push(id);
        }
    }
    let mut steps = ids
        .iter()
        .filter_map(|id| lanes.item_parts(*id).map(|(step, _)| step))
        .collect::<Vec<_>>();
    if action_type == "resize-item-absolute" {
        steps.sort_unstable();
        steps.dedup();
        return Ok(steps);
    }
    if action_type == "stretch-items" {
        let anchor = value_as_number(map.get("anchor")).unwrap_or(0.0);
        let scale = value_as_number(map.get("scale")).unwrap_or(1.0).max(0.01);
        let mut sorted_ids = ids;
        sorted_ids.sort_unstable();
        let (originals, last_positions) = {
            let guard = move_state.lock().unwrap();
            if let Some(existing) = guard.as_ref().filter(|existing| {
                existing.kind == PianoRollDragKind::Stretch && existing.ids == sorted_ids
            }) {
                (existing.originals.clone(), existing.last_positions.clone())
            } else {
                let originals = sorted_ids
                    .iter()
                    .filter_map(|id| {
                        let (step, voice_idx) = lanes.item_parts(*id)?;
                        let note = lanes.note_entries(step).get(voice_idx).cloned()?;
                        Some(PianoRollMoveItem {
                            id: *id,
                            step,
                            transpose: note.transpose,
                            duration: note.duration,
                            delay: note.delay,
                            note_id: note.id,
                            variant: lanes.step_param(step, StepParam::Variant),
                        })
                    })
                    .collect::<Vec<_>>();
                (originals.clone(), originals)
            }
        };
        steps.extend(originals.iter().map(|item| item.step));
        steps.extend(last_positions.iter().map(|item| item.step));
        let num_steps = lanes.num_steps();
        for item in originals {
            let orig_start = item.step as f64 + item.delay as f64;
            let next_start = anchor + (orig_start - anchor) * scale;
            let (next_step, _) = piano_roll_time_to_step_delay(next_start, num_steps);
            steps.push(next_step);
        }
        steps.sort_unstable();
        steps.dedup();
        return Ok(steps);
    }
    if action_type != "move-items-absolute" {
        return Err(format!("{action_type} is not a piano-roll gesture update"));
    }

    let anchor_id = value_as_u64(map.get("anchor-id"))
        .or_else(|| ids.first().copied())
        .ok_or_else(|| "move-items-absolute missing anchor-id".to_string())?;
    let start = value_as_number(map.get("start")).unwrap_or(0.0) as f32;
    let mut sorted_ids = ids;
    sorted_ids.sort_unstable();
    let (originals, last_positions, anchor_start) = {
        let guard = move_state.lock().unwrap();
        if let Some(existing) = guard.as_ref().filter(|existing| {
            existing.kind == PianoRollDragKind::Move && existing.ids == sorted_ids
        }) {
            (
                existing.originals.clone(),
                existing.last_positions.clone(),
                existing.anchor_start,
            )
        } else {
            let (anchor_step, anchor_voice_idx) = lanes
                .item_parts(anchor_id)
                .ok_or_else(|| "move anchor was invalid".to_string())?;
            let anchor_note = lanes
                .note_entries(anchor_step)
                .get(anchor_voice_idx)
                .cloned()
                .ok_or_else(|| "move anchor no longer exists".to_string())?;
            let originals = sorted_ids
                .iter()
                .filter_map(|id| {
                    let (step, voice_idx) = lanes.item_parts(*id)?;
                    let note = lanes.note_entries(step).get(voice_idx).cloned()?;
                    Some(PianoRollMoveItem {
                        id: *id,
                        step,
                        transpose: note.transpose,
                        duration: note.duration,
                        delay: note.delay,
                        note_id: note.id,
                        variant: lanes.step_param(step, StepParam::Variant),
                    })
                })
                .collect::<Vec<_>>();
            (
                originals.clone(),
                originals,
                anchor_step as f32 + anchor_note.delay,
            )
        }
    };
    steps.extend(originals.iter().map(|item| item.step));
    steps.extend(last_positions.iter().map(|item| item.step));
    let num_steps = lanes.num_steps();
    for item in originals {
        let time_offset = item.step as f32 + item.delay - anchor_start;
        let (next_step, _) = piano_roll_time_to_step_delay((start + time_offset) as f64, num_steps);
        steps.push(next_step);
    }
    steps.sort_unstable();
    steps.dedup();
    Ok(steps)
}

pub(crate) fn piano_roll_history_plan(
    lanes: &PianoRollLanes,
    action: &Value,
    clipboard: &PianoRollClipboard,
) -> Result<Option<PianoRollHistoryPlan>, String> {
    let map = cloned_map(action)?;
    let Some(action_type) = value_as_keyword_or_string(map.get("type")) else {
        return Err("piano roll action missing :type".to_string());
    };
    let (label, mut steps) = match action_type.as_str() {
        "finish-create-item" => {
            let num_steps = lanes.num_steps();
            let start = value_as_number(map.get("start")).unwrap_or(0.0);
            let (step, _) = piano_roll_time_to_step_delay(start, num_steps);
            ("Create piano-roll note", vec![step])
        }
        "delete-items" => (
            "Delete piano-roll notes",
            parse_piano_roll_ids(map.get("ids"))
                .into_iter()
                .filter_map(|id| lanes.item_parts(id))
                .map(|(step, _)| step)
                .collect(),
        ),
        "nudge-selection" => {
            let num_steps = lanes.num_steps();
            let delta_time = value_as_number(map.get("delta-time")).unwrap_or(0.0);
            let mut affected_steps = Vec::new();
            for id in parse_piano_roll_ids(map.get("ids")) {
                let Some((step, voice_idx)) = lanes.item_parts(id) else {
                    continue;
                };
                affected_steps.push(step);
                let delay = lanes
                    .note_entries(step)
                    .get(voice_idx)
                    .map(|note| note.delay as f64)
                    .unwrap_or(0.0);
                let (dest_step, _) =
                    piano_roll_time_to_step_delay(step as f64 + delay + delta_time, num_steps);
                affected_steps.push(dest_step);
            }
            ("Nudge piano-roll notes", affected_steps)
        }
        "paste-items" => {
            let num_steps = lanes.num_steps();
            let start = value_as_number(map.get("time")).unwrap_or(0.0);
            let notes = clipboard.lock().unwrap().clone().unwrap_or_default();
            let affected_steps = notes
                .into_iter()
                .map(|note| {
                    piano_roll_time_to_step_delay(start + note.start_offset as f64, num_steps).0
                })
                .collect();
            ("Paste piano-roll notes", affected_steps)
        }
        "quantize-items" => {
            let num_steps = lanes.num_steps();
            let (grid, amount) = parse_quantize_params(&map)?;
            let ids = resolve_quantize_ids(lanes, num_steps, &map).0;
            let step_beats = lanes.step_beats();
            let wrap = !matches!(lanes.focus(), PianoRollFocusSpec::Take(_));
            let mut affected_steps = Vec::new();
            for id in ids {
                let Some((step, voice_idx)) = lanes.item_parts(id) else {
                    continue;
                };
                affected_steps.push(step);
                let delay = lanes
                    .note_entries(step)
                    .get(voice_idx)
                    .map(|note| note.delay as f64)
                    .unwrap_or(0.0);
                let (dest_step, _) = quantize_step_time(
                    step as f64 + delay,
                    num_steps,
                    step_beats,
                    grid,
                    amount,
                    wrap,
                );
                affected_steps.push(dest_step);
            }
            ("Quantize piano-roll notes", affected_steps)
        }
        "transform-items" => {
            let num_steps = lanes.num_steps();
            let op = parse_transform_op(&map)?;
            let ids = resolve_quantize_ids(lanes, num_steps, &map).0;
            let targets = transform_targets(lanes, num_steps, &ids, op)?;
            let affected_steps = targets
                .iter()
                .flat_map(|t| [t.step, t.dest_step])
                .collect();
            (op.history_label(), affected_steps)
        }
        _ => return Ok(None),
    };
    steps.sort_unstable();
    steps.dedup();
    Ok(Some(PianoRollHistoryPlan { label, steps }))
}

fn copy_piano_roll_items(
    lanes: &PianoRollLanes,
    ids: &[u64],
    clipboard: &PianoRollClipboard,
) -> usize {
    let mut notes = ids
        .iter()
        .filter_map(|&id| {
            let (step, voice_idx) = lanes.item_parts(id)?;
            let note = lanes.note_entries(step).get(voice_idx).cloned()?;
            Some((step as f32 + note.delay, note))
        })
        .collect::<Vec<_>>();
    notes.sort_by(|(start_a, note_a), (start_b, note_b)| {
        (*start_a, note_a.transpose)
            .partial_cmp(&(*start_b, note_b.transpose))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let Some(anchor_start) = notes.first().map(|(start, _)| *start) else {
        return 0;
    };
    let copied = notes
        .into_iter()
        .map(|(start, note)| PianoRollClipboardNote {
            start_offset: start - anchor_start,
            transpose: note.transpose,
            duration: note.duration,
        })
        .collect::<Vec<_>>();
    let count = copied.len();
    *clipboard.lock().unwrap() = Some(copied);
    count
}

fn paste_piano_roll_items(
    lanes: &PianoRollLanes,
    num_steps: usize,
    start: f64,
    selection: &Arc<Mutex<HashSet<u64>>>,
    clipboard: &PianoRollClipboard,
) -> usize {
    let Some(notes) = clipboard.lock().unwrap().clone() else {
        return 0;
    };
    let mut pasted_ids = Vec::new();
    for note in notes {
        let next_start = start + note.start_offset as f64;
        let (step, delay) = piano_roll_time_to_step_delay(next_start, num_steps);
        let mut step_notes = lanes.note_entries(step);
        step_notes.push(PianoRollNote {
            transpose: note.transpose,
            duration: note.duration,
            delay,
            id: 0,
        });
        lanes.set_note_entries(step, &step_notes);
        if let Some(voice_idx) =
            piano_roll_find_note_index(lanes, step, note.transpose, note.duration, delay)
        {
            pasted_ids.push(piano_roll_item_id(step, voice_idx));
        }
    }
    let count = pasted_ids.len();
    let mut selected = selection.lock().unwrap();
    selected.clear();
    selected.extend(pasted_ids);
    count
}

pub(crate) fn apply_piano_roll_action(
    lanes: &PianoRollLanes,
    selection: &Arc<Mutex<HashSet<u64>>>,
    move_state: &Arc<Mutex<Option<PianoRollMoveState>>>,
    action: &Value,
) -> Result<String, String> {
    let clipboard = new_piano_roll_clipboard();
    apply_piano_roll_action_with_clipboard(lanes, selection, move_state, &clipboard, action)
}

pub(crate) fn apply_piano_roll_action_with_clipboard(
    lanes: &PianoRollLanes,
    selection: &Arc<Mutex<HashSet<u64>>>,
    move_state: &Arc<Mutex<Option<PianoRollMoveState>>>,
    clipboard: &PianoRollClipboard,
    action: &Value,
) -> Result<String, String> {
    let action = cloned_map(action)?;
    let action_type = value_as_keyword_or_string(action.get("type"))
        .ok_or_else(|| "piano roll action missing :type".to_string())?;
    let num_steps = lanes.num_steps();

    match action_type.as_str() {
        "select" => {
            *move_state.lock().unwrap() = None;
            let ids = parse_piano_roll_ids(action.get("ids"));
            let mut selected = selection.lock().unwrap();
            selected.clear();
            selected.extend(ids.iter().copied());
            Ok(format!("selected {} note(s)", ids.len()))
        }
        "clear-selection" => {
            *move_state.lock().unwrap() = None;
            selection.lock().unwrap().clear();
            Ok("piano roll selection cleared".to_string())
        }
        "marquee-select" | "finish-marquee-select" => {
            *move_state.lock().unwrap() = None;
            let time_a = value_as_number(action.get("time-a")).unwrap_or(0.0);
            let time_b = value_as_number(action.get("time-b")).unwrap_or(0.0);
            let lane_a = value_as_usize(action.get("lane-a")).unwrap_or(0);
            let lane_b = value_as_usize(action.get("lane-b")).unwrap_or(0);
            let lo_time = time_a.min(time_b);
            let hi_time = time_a.max(time_b);
            let lo_lane = lane_a.min(lane_b);
            let hi_lane = lane_a.max(lane_b);
            let mut ids = Vec::new();
            for step in 0..num_steps {
                for (voice_idx, note) in lanes.note_entries(step).into_iter().enumerate() {
                    let start = step as f64 + note.delay as f64;
                    let end = start + note.duration as f64;
                    if start >= hi_time || end <= lo_time {
                        continue;
                    }
                    let lane = piano_roll_transpose_to_lane(note.transpose);
                    if lane >= lo_lane && lane <= hi_lane {
                        ids.push(piano_roll_item_id(step, voice_idx));
                    }
                }
            }
            let mut selected = selection.lock().unwrap();
            selected.clear();
            selected.extend(ids.iter().copied());
            Ok(format!("marquee selected {} note(s)", ids.len()))
        }
        "delete-items" => {
            *move_state.lock().unwrap() = None;
            let ids = parse_piano_roll_ids(action.get("ids"));
            let mut by_step: HashMap<usize, Vec<usize>> = HashMap::new();
            for id in ids.iter().copied() {
                if let Some((step, voice_idx)) = lanes.item_parts(id) {
                    by_step.entry(step).or_default().push(voice_idx);
                }
            }
            for (step, mut voice_indices) in by_step {
                let notes = lanes.note_entries(step);
                let original_len = notes.len();
                voice_indices.sort_unstable();
                voice_indices.dedup();
                let remaining = notes
                    .into_iter()
                    .enumerate()
                    .filter_map(|(idx, note)| {
                        if voice_indices.binary_search(&idx).is_ok() {
                            None
                        } else {
                            Some(note)
                        }
                    })
                    .collect::<Vec<_>>();
                if remaining.len() != original_len {
                    lanes.set_note_entries(step, &remaining);
                }
            }
            selection.lock().unwrap().clear();
            Ok(format!("deleted {} note(s)", ids.len()))
        }
        "copy-items" => {
            *move_state.lock().unwrap() = None;
            let ids = parse_piano_roll_ids(action.get("ids"));
            let count = copy_piano_roll_items(lanes, &ids, clipboard);
            Ok(format!("copied {} note(s)", count))
        }
        "paste-items" => {
            *move_state.lock().unwrap() = None;
            let start = value_as_number(action.get("time")).unwrap_or(0.0);
            let count = paste_piano_roll_items(lanes, num_steps, start, selection, clipboard);
            Ok(format!("pasted {} note(s)", count))
        }
        "create-item" => {
            *move_state.lock().unwrap() = None;
            Ok("drawing note".to_string())
        }
        "finish-create-item" => {
            *move_state.lock().unwrap() = None;
            let start = value_as_number(action.get("start")).unwrap_or(0.0);
            let (step, delay) = piano_roll_time_to_step_delay(start, num_steps);
            let lane = value_as_usize(action.get("lane")).unwrap_or(0);
            let duration =
                (value_as_number(action.get("end")).unwrap_or(start + 1.0) - start) as f32;
            let duration = piano_roll_sanitize_duration(duration);
            let transpose = piano_roll_lane_to_transpose(lane);
            let mut notes = lanes.note_entries(step);
            notes.push(PianoRollNote {
                transpose,
                duration,
                delay,
                id: 0,
            });
            lanes.set_note_entries(step, &notes);
            let id = lanes
                .note_entries(step)
                .iter()
                .position(|note| {
                    (note.transpose - transpose).abs() < f32::EPSILON
                        && (note.delay - delay).abs() < f32::EPSILON
                })
                .map(|voice_idx| piano_roll_item_id(step, voice_idx))
                .unwrap_or_else(|| piano_roll_item_id(step, 0));
            let mut selected = selection.lock().unwrap();
            selected.clear();
            selected.insert(id);
            Ok(format!("created note step {} {transpose:+.0}", step + 1))
        }
        "nudge-selection" => {
            *move_state.lock().unwrap() = None;
            let ids = parse_piano_roll_ids(action.get("ids"));
            let delta_time = value_as_number(action.get("delta-time")).unwrap_or(0.0);
            let delta_lane = value_as_number(action.get("delta-lane"))
                .unwrap_or(0.0)
                .round() as isize;
            let next_ids =
                move_piano_roll_items_by_delta(lanes, num_steps, &ids, delta_time, delta_lane);
            let mut selected = selection.lock().unwrap();
            selected.clear();
            selected.extend(next_ids);
            Ok(format!("nudged {} note(s)", ids.len()))
        }
        "move-items-absolute" => {
            let ids = parse_piano_roll_ids(action.get("ids"));
            let anchor_id = value_as_u64(action.get("anchor-id"))
                .or_else(|| ids.first().copied())
                .ok_or_else(|| "move-items-absolute missing anchor-id".to_string())?;
            let start = value_as_number(action.get("start")).unwrap_or(0.0) as f32;
            let lane = value_as_usize(action.get("lane")).unwrap_or(0) as isize;
            let next_ids = move_piano_roll_items_absolute(
                lanes, num_steps, &ids, anchor_id, start, lane, move_state,
            );
            let mut selected = selection.lock().unwrap();
            selected.clear();
            selected.extend(next_ids);
            Ok(format!("moved {} note(s)", ids.len()))
        }
        "resize-item-absolute" => {
            let id = value_as_u64(action.get("id"))
                .ok_or_else(|| "resize-item-absolute missing id".to_string())?;
            if value_as_keyword_or_string(action.get("edge")).as_deref() == Some("start") {
                return Ok("piano roll start resize ignored".to_string());
            }
            let time = value_as_number(action.get("time")).unwrap_or(0.0) as f32;
            let ids = parse_piano_roll_ids(action.get("ids"));
            let duration_delta = value_as_number(action.get("duration-delta")).map(|n| n as f32);
            if lanes.item_parts(id).is_some() {
                let resize_ids = if ids.is_empty() { vec![id] } else { ids };
                let resized = resize_piano_roll_items_absolute(
                    lanes,
                    &resize_ids,
                    id,
                    time,
                    duration_delta,
                    move_state,
                );
                Ok(format!("resized {} note(s)", resized))
            } else {
                Ok("resize ignored".to_string())
            }
        }
        "stretch-items" => {
            let ids = parse_piano_roll_ids(action.get("ids"));
            let anchor = value_as_number(action.get("anchor")).unwrap_or(0.0);
            let scale = value_as_number(action.get("scale")).unwrap_or(1.0).max(0.01);
            let next_ids =
                stretch_piano_roll_items(lanes, num_steps, &ids, anchor, scale, move_state);
            let mut selected = selection.lock().unwrap();
            selected.clear();
            selected.extend(next_ids);
            Ok(format!("stretched {} note(s)", ids.len()))
        }
        "quantize-items" => {
            *move_state.lock().unwrap() = None;
            let (grid, amount) = parse_quantize_params(&action)?;
            let (ids, had_selection) = resolve_quantize_ids(lanes, num_steps, &action);
            if ids.is_empty() {
                return Ok("no notes to quantize".to_string());
            }
            let (moved_count, next_ids) =
                quantize_piano_roll_items(lanes, num_steps, &ids, grid, amount);
            if had_selection {
                let mut selected = selection.lock().unwrap();
                selected.clear();
                selected.extend(next_ids);
            }
            if moved_count == 0 {
                Ok(format!("notes already quantized to {}", grid.label()))
            } else {
                Ok(sequencer::quantize::quantize_summary(moved_count, grid, amount))
            }
        }
        "transform-items" => {
            *move_state.lock().unwrap() = None;
            let op = parse_transform_op(&action)?;
            let (ids, had_selection) = resolve_quantize_ids(lanes, num_steps, &action);
            if ids.is_empty() {
                return Ok("no notes to transform".to_string());
            }
            let targets = transform_targets(lanes, num_steps, &ids, op)?;
            let next_ids = rewrite_piano_roll_notes(lanes, &targets);
            if had_selection {
                let mut selected = selection.lock().unwrap();
                selected.clear();
                selected.extend(next_ids);
            }
            Ok(format!("{} {} note(s)", op.status_verb(), targets.len()))
        }
        "set-cursor" => Ok("piano roll cursor".to_string()),
        "scroll-view" | "zoom-view" | "set-tool" => Ok("piano roll view".to_string()),
        other => Ok(format!("ignored piano roll action {other}")),
    }
}

/// A moved note brings its step's pad variant to `step` (one variant per
/// step: the moved note's wins). A plain note leaves the destination's alone.
fn carry_pad_variant(lanes: &PianoRollLanes, step: usize, variant: f32) {
    if variant >= 0.5 && lanes.step_param(step, StepParam::Variant) != variant {
        lanes.set_step_param(step, StepParam::Variant, variant);
    }
}

fn move_piano_roll_items_by_delta(
    lanes: &PianoRollLanes,
    num_steps: usize,
    ids: &[u64],
    delta_time: f64,
    delta_lane: isize,
) -> Vec<u64> {
    let originals = ids
        .iter()
        .filter_map(|&id| {
            let (step, voice_idx) = lanes.item_parts(id)?;
            let notes = lanes.note_entries(step);
            let note = notes.get(voice_idx)?;
            Some((
                id,
                step,
                voice_idx,
                note.transpose,
                note.duration,
                note.delay,
                note.id,
                lanes.step_param(step, StepParam::Variant),
            ))
        })
        .collect::<Vec<_>>();
    let mut removals_by_step: HashMap<usize, Vec<usize>> = HashMap::new();
    for &(_, step, voice_idx, ..) in &originals {
        removals_by_step.entry(step).or_default().push(voice_idx);
    }
    for (step, mut voice_indices) in removals_by_step {
        voice_indices.sort_unstable();
        voice_indices.dedup();
        let notes = lanes
            .note_entries(step)
            .into_iter()
            .enumerate()
            .filter_map(|(idx, note)| {
                if voice_indices.binary_search(&idx).is_ok() {
                    None
                } else {
                    Some(note)
                }
            })
            .collect::<Vec<_>>();
        lanes.set_note_entries(step, &notes);
        if notes.is_empty() {
            lanes.set_step_param(step, StepParam::Variant, 0.0);
        }
    }

    let mut next_ids = Vec::with_capacity(originals.len());
    for &(_, step, _, transpose, duration, delay, note_id, variant) in &originals {
        let (next_step, next_delay) =
            piano_roll_time_to_step_delay(step as f64 + delay as f64 + delta_time, num_steps);
        let lane = piano_roll_transpose_to_lane(transpose) as isize + delta_lane;
        let next_transpose = piano_roll_lane_to_transpose(lane.max(0) as usize);
        let mut notes = lanes.note_entries(next_step);
        notes.push(PianoRollNote {
            transpose: next_transpose,
            duration,
            delay: next_delay,
            id: note_id,
        });
        lanes.set_note_entries(next_step, &notes);
        carry_pad_variant(lanes, next_step, variant);
        if let Some(next_voice_idx) =
            piano_roll_find_note_index(lanes, next_step, next_transpose, duration, next_delay)
        {
            next_ids.push(piano_roll_item_id(next_step, next_voice_idx));
        }
    }
    next_ids
}

fn parse_quantize_params(map: &HashMap<String, Value>) -> Result<(QuantizeGrid, f64), String> {
    let grid = match value_as_keyword_or_string(map.get("grid")) {
        Some(label) => QuantizeGrid::from_label(&label)
            .ok_or_else(|| format!("unknown quantize grid '{label}'"))?,
        None => QuantizeGrid::DEFAULT,
    };
    let amount = value_as_number(map.get("amount"))
        .filter(|value| value.is_finite())
        .unwrap_or(1.0)
        .clamp(0.0, 1.0);
    Ok((grid, amount))
}

fn resolve_quantize_ids(
    lanes: &PianoRollLanes,
    num_steps: usize,
    map: &HashMap<String, Value>,
) -> (Vec<u64>, bool) {
    let ids = parse_piano_roll_ids(map.get("ids"));
    if !ids.is_empty() {
        return (ids, true);
    }
    let mut all = Vec::new();
    for (step, notes) in lanes.note_entries_batch(num_steps).into_iter().enumerate() {
        for voice_idx in 0..notes.len() {
            all.push(piano_roll_item_id(step, voice_idx));
        }
    }
    (all, false)
}

fn quantize_piano_roll_items(
    lanes: &PianoRollLanes,
    num_steps: usize,
    ids: &[u64],
    grid: QuantizeGrid,
    amount: f64,
) -> (usize, Vec<u64>) {
    let step_beats = lanes.step_beats();
    let wrap = !matches!(lanes.focus(), PianoRollFocusSpec::Take(_));
    let originals = ids
        .iter()
        .filter_map(|&id| {
            let (step, voice_idx) = lanes.item_parts(id)?;
            let notes = lanes.note_entries(step);
            let note = notes.get(voice_idx)?;
            let (dest_step, dest_delay) = quantize_step_time(
                step as f64 + note.delay as f64,
                num_steps,
                step_beats,
                grid,
                amount,
                wrap,
            );
            Some((
                id,
                step,
                voice_idx,
                note.transpose,
                note.duration,
                note.delay,
                note.id,
                lanes.step_param(step, StepParam::Variant),
                dest_step,
                dest_delay,
            ))
        })
        .collect::<Vec<_>>();

    let moved_count = originals
        .iter()
        .filter(|&&(_, step, _, _, _, delay, _, _, dest_step, dest_delay)| {
            dest_step != step || (dest_delay - delay).abs() > 1.0e-5
        })
        .count();
    if moved_count == 0 {
        return (0, originals.iter().map(|&(id, ..)| id).collect());
    }

    let mut removals_by_step: HashMap<usize, Vec<usize>> = HashMap::new();
    for &(_, step, voice_idx, ..) in &originals {
        removals_by_step.entry(step).or_default().push(voice_idx);
    }
    for (step, mut voice_indices) in removals_by_step {
        voice_indices.sort_unstable();
        voice_indices.dedup();
        let notes = lanes
            .note_entries(step)
            .into_iter()
            .enumerate()
            .filter_map(|(idx, note)| {
                if voice_indices.binary_search(&idx).is_ok() {
                    None
                } else {
                    Some(note)
                }
            })
            .collect::<Vec<_>>();
        lanes.set_note_entries(step, &notes);
        if notes.is_empty() {
            lanes.set_step_param(step, StepParam::Variant, 0.0);
        }
    }

    let mut next_ids = Vec::with_capacity(originals.len());
    for &(_, _, _, transpose, duration, _, note_id, variant, next_step, next_delay) in &originals {
        let mut notes = lanes.note_entries(next_step);
        notes.push(PianoRollNote {
            transpose,
            duration,
            delay: next_delay,
            id: note_id,
        });
        lanes.set_note_entries(next_step, &notes);
        carry_pad_variant(lanes, next_step, variant);
        if let Some(next_voice_idx) =
            piano_roll_find_note_index(lanes, next_step, transpose, duration, next_delay)
        {
            next_ids.push(piano_roll_item_id(next_step, next_voice_idx));
        }
    }
    (moved_count, next_ids)
}

/// A one-shot note transform from the clip panel's Notes section
/// (`:type :transform-items :op …`): on the selected notes, or every note
/// when `:ids` is empty. One undo entry each.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PianoRollTransform {
    /// Move every note by `:amount` semitones (clamped to the roll's range).
    Transpose(i32),
    /// Mirror the notes in time across their span: the first onset and the
    /// last end trade places.
    Reverse,
    /// Mirror the pitches across their range: the highest and lowest trade.
    Invert,
    /// Each note lasts until the next later onset; the last one to the
    /// source's end.
    Legato,
    /// Scale onsets (from the earliest) and lengths by `:factor` (÷2 / ×2).
    ScaleTime(f64),
}

impl PianoRollTransform {
    fn history_label(self) -> &'static str {
        match self {
            Self::Transpose(_) => "Transpose piano-roll notes",
            Self::Reverse => "Reverse piano-roll notes",
            Self::Invert => "Invert piano-roll notes",
            Self::Legato => "Legato piano-roll notes",
            Self::ScaleTime(_) => "Scale piano-roll note timing",
        }
    }

    fn status_verb(self) -> &'static str {
        match self {
            Self::Transpose(_) => "transposed",
            Self::Reverse => "reversed",
            Self::Invert => "inverted",
            Self::Legato => "made legato",
            Self::ScaleTime(_) => "rescaled",
        }
    }
}

fn parse_transform_op(map: &HashMap<String, Value>) -> Result<PianoRollTransform, String> {
    let op = value_as_keyword_or_string(map.get("op"))
        .ok_or_else(|| "transform-items missing :op".to_string())?;
    match op.as_str() {
        "transpose" => {
            let amount = value_as_number(map.get("amount"))
                .filter(|n| n.is_finite())
                .ok_or_else(|| "transform-items :transpose needs :amount".to_string())?;
            Ok(PianoRollTransform::Transpose(amount.round() as i32))
        }
        "reverse" => Ok(PianoRollTransform::Reverse),
        "invert" => Ok(PianoRollTransform::Invert),
        "legato" => Ok(PianoRollTransform::Legato),
        "scale-time" => {
            let factor = value_as_number(map.get("factor"))
                .filter(|n| n.is_finite() && *n > 0.0)
                .ok_or_else(|| "transform-items :scale-time needs a positive :factor".to_string())?;
            Ok(PianoRollTransform::ScaleTime(factor))
        }
        other => Err(format!("unknown piano roll transform '{other}'")),
    }
}

/// A note a transform moves: where it is (to lift it) and where it goes.
#[derive(Clone, Debug)]
struct PianoRollTransformTarget {
    step: usize,
    voice_idx: usize,
    note_id: NoteId,
    variant: f32,
    dest_step: usize,
    dest_delay: f32,
    transpose: f32,
    duration: f32,
}

/// Where each of `ids` lands under `op`. Pure: the history plan and the
/// apply both call it, so the undo snapshot covers exactly the steps the
/// apply writes. A time scale that would push a note past the source's end
/// is refused rather than piling notes on the last step.
fn transform_targets(
    lanes: &PianoRollLanes,
    num_steps: usize,
    ids: &[u64],
    op: PianoRollTransform,
) -> Result<Vec<PianoRollTransformTarget>, String> {
    struct Original {
        step: usize,
        voice_idx: usize,
        note: PianoRollNote,
        variant: f32,
        start: f64,
    }
    let originals = ids
        .iter()
        .filter_map(|&id| {
            let (step, voice_idx) = lanes.item_parts(id)?;
            let note = lanes.note_entries(step).get(voice_idx).copied()?;
            Some(Original {
                step,
                voice_idx,
                note,
                variant: lanes.step_param(step, StepParam::Variant),
                start: step as f64 + note.delay as f64,
            })
        })
        .collect::<Vec<_>>();
    if originals.is_empty() {
        return Ok(Vec::new());
    }
    let max_duration = StepParam::Duration.max();
    let first_start = originals.iter().map(|o| o.start).fold(f64::INFINITY, f64::min);
    let last_end = originals
        .iter()
        .map(|o| o.start + o.note.duration as f64)
        .fold(f64::NEG_INFINITY, f64::max);
    let (low, high) = originals.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), o| {
        (lo.min(o.note.transpose), hi.max(o.note.transpose))
    });
    let mut onsets = originals.iter().map(|o| o.start).collect::<Vec<_>>();
    onsets.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    onsets.dedup_by(|a, b| (*a - *b).abs() < 1.0e-6);

    let mut targets = Vec::with_capacity(originals.len());
    for o in &originals {
        let mut start = o.start;
        let mut transpose = o.note.transpose;
        let mut duration = o.note.duration as f64;
        match op {
            PianoRollTransform::Transpose(semitones) => {
                transpose = (transpose + semitones as f32)
                    .clamp(PIANO_ROLL_MIN_TRANSPOSE as f32, PIANO_ROLL_MAX_TRANSPOSE as f32);
            }
            PianoRollTransform::Reverse => {
                start = first_start + last_end - (o.start + duration);
            }
            PianoRollTransform::Invert => {
                transpose = low + high - transpose;
            }
            PianoRollTransform::Legato => {
                let next = onsets
                    .iter()
                    .copied()
                    .find(|onset| *onset > o.start + 1.0e-6)
                    .unwrap_or(num_steps as f64);
                duration = next - o.start;
            }
            PianoRollTransform::ScaleTime(factor) => {
                start = first_start + (o.start - first_start) * factor;
                duration *= factor;
            }
        }
        if start < -1.0e-6 || start >= num_steps as f64 - 1.0e-6 {
            return Err(format!(
                "the notes do not fit in {num_steps} steps: lengthen the pattern first"
            ));
        }
        let (dest_step, dest_delay) = piano_roll_time_to_step_delay(start.max(0.0), num_steps);
        targets.push(PianoRollTransformTarget {
            step: o.step,
            voice_idx: o.voice_idx,
            note_id: o.note.id,
            variant: o.variant,
            dest_step,
            dest_delay,
            transpose,
            duration: piano_roll_sanitize_duration((duration as f32).min(max_duration)),
        });
    }
    Ok(targets)
}

/// Lift every target from its step, then write it where it lands (keeping
/// its note id and pad variant). The ids of the notes where they now are.
fn rewrite_piano_roll_notes(
    lanes: &PianoRollLanes,
    targets: &[PianoRollTransformTarget],
) -> Vec<u64> {
    let mut removals_by_step: HashMap<usize, Vec<usize>> = HashMap::new();
    for t in targets {
        removals_by_step.entry(t.step).or_default().push(t.voice_idx);
    }
    for (step, mut voice_indices) in removals_by_step {
        voice_indices.sort_unstable();
        voice_indices.dedup();
        let notes = lanes
            .note_entries(step)
            .into_iter()
            .enumerate()
            .filter_map(|(idx, note)| (voice_indices.binary_search(&idx).is_err()).then_some(note))
            .collect::<Vec<_>>();
        lanes.set_note_entries(step, &notes);
        if notes.is_empty() {
            lanes.set_step_param(step, StepParam::Variant, 0.0);
        }
    }
    let mut next_ids = Vec::with_capacity(targets.len());
    for t in targets {
        let mut notes = lanes.note_entries(t.dest_step);
        notes.push(PianoRollNote {
            transpose: t.transpose,
            duration: t.duration,
            delay: t.dest_delay,
            id: t.note_id,
        });
        lanes.set_note_entries(t.dest_step, &notes);
        carry_pad_variant(lanes, t.dest_step, t.variant);
        if let Some(idx) =
            piano_roll_find_note_index(lanes, t.dest_step, t.transpose, t.duration, t.dest_delay)
        {
            next_ids.push(piano_roll_item_id(t.dest_step, idx));
        }
    }
    next_ids
}

fn resize_piano_roll_items_absolute(
    lanes: &PianoRollLanes,
    ids: &[u64],
    anchor_id: u64,
    time: f32,
    duration_delta: Option<f32>,
    move_state: &Arc<Mutex<Option<PianoRollMoveState>>>,
) -> usize {
    let mut sorted_ids = ids.to_vec();
    sorted_ids.sort_unstable();

    let mut guard = move_state.lock().unwrap();
    let needs_new_state = guard
        .as_ref()
        .map(|state| {
            state.kind != PianoRollDragKind::Resize
                || state.ids != sorted_ids
                || state.anchor_id != anchor_id
        })
        .unwrap_or(true);

    if needs_new_state {
        let originals = ids
            .iter()
            .filter_map(|&id| {
                let (step, voice_idx) = lanes.item_parts(id)?;
                let notes = lanes.note_entries(step);
                let note = notes.get(voice_idx)?;
                Some(PianoRollMoveItem {
                    id,
                    step,
                    transpose: note.transpose,
                    duration: note.duration,
                    delay: note.delay,
                    note_id: note.id,
                    variant: lanes.step_param(step, StepParam::Variant),
                })
            })
            .collect::<Vec<_>>();
        let Some(anchor) = originals.iter().find(|item| item.id == anchor_id) else {
            return 0;
        };
        // Chord voices carry their own delay, independent of the step's
        // delay parameter. Keep the actual note onset for the whole gesture.
        let anchor_start = anchor.step as f32 + anchor.delay;
        *guard = Some(PianoRollMoveState {
            kind: PianoRollDragKind::Resize,
            ids: sorted_ids,
            anchor_id,
            anchor_start,
            anchor_lane: 0,
            last_positions: originals.clone(),
            originals,
        });
    }

    let Some(resize_state) = guard.as_ref() else {
        return 0;
    };
    let Some(anchor) = resize_state
        .originals
        .iter()
        .find(|item| item.id == anchor_id)
    else {
        return 0;
    };
    let anchor_duration = piano_roll_sanitize_duration(time - resize_state.anchor_start);
    let delta = anchor_duration - anchor.duration;

    let mut next_by_step: HashMap<usize, Vec<PianoRollNote>> = HashMap::new();
    for item in &resize_state.originals {
        next_by_step.entry(item.step).or_insert_with(|| {
            lanes
                .note_entries(item.step)
                .into_iter()
                .map(|note| {
                    resize_state
                        .originals
                        .iter()
                        .find(|original| {
                            original.step == item.step
                                && (original.transpose - note.transpose).abs() < f32::EPSILON
                        })
                        .map(|original| PianoRollNote {
                            transpose: original.transpose,
                            duration: original.duration,
                            delay: original.delay,
                            id: note.id,
                        })
                        .unwrap_or(note)
                })
                .collect()
        });
    }

    let mut resized = 0;
    for item in &resize_state.originals {
        let duration = if item.id == anchor_id {
            anchor_duration
        } else if duration_delta.is_some() {
            piano_roll_sanitize_duration(item.duration + delta)
        } else {
            continue;
        };
        let Some(notes) = next_by_step.get_mut(&item.step) else {
            continue;
        };
        if let Some(note) = notes.iter_mut().find(|note| {
            (note.transpose - item.transpose).abs() < f32::EPSILON
                && (note.delay - item.delay).abs() < f32::EPSILON
        }) {
            note.duration = duration;
            resized += 1;
        }
    }

    for (step, notes) in next_by_step {
        lanes.set_note_entries(step, &notes);
    }
    resized
}

fn move_piano_roll_items_absolute(
    lanes: &PianoRollLanes,
    num_steps: usize,
    ids: &[u64],
    anchor_id: u64,
    start: f32,
    lane: isize,
    move_state: &Arc<Mutex<Option<PianoRollMoveState>>>,
) -> Vec<u64> {
    let mut sorted_ids = ids.to_vec();
    sorted_ids.sort_unstable();

    let mut guard = move_state.lock().unwrap();
    let needs_new_state = guard
        .as_ref()
        .map(|state| state.kind != PianoRollDragKind::Move || state.ids != sorted_ids)
        .unwrap_or(true);

    if needs_new_state {
        let Some((anchor_step, anchor_voice_idx)) = lanes.item_parts(anchor_id) else {
            return Vec::new();
        };
        let anchor_notes = lanes.note_entries(anchor_step);
        let Some(anchor_note) = anchor_notes.get(anchor_voice_idx) else {
            return Vec::new();
        };
        let anchor_lane = piano_roll_transpose_to_lane(anchor_note.transpose) as isize;
        let originals = ids
            .iter()
            .filter_map(|&id| {
                let (step, voice_idx) = lanes.item_parts(id)?;
                let notes = lanes.note_entries(step);
                let note = notes.get(voice_idx)?;
                Some(PianoRollMoveItem {
                    id,
                    step,
                    transpose: note.transpose,
                    duration: note.duration,
                    delay: note.delay,
                    note_id: note.id,
                    variant: lanes.step_param(step, StepParam::Variant),
                })
            })
            .collect::<Vec<_>>();
        if originals.is_empty() {
            return Vec::new();
        }
        *guard = Some(PianoRollMoveState {
            kind: PianoRollDragKind::Move,
            ids: sorted_ids,
            anchor_id,
            anchor_start: anchor_step as f32 + anchor_note.delay,
            anchor_lane,
            last_positions: originals.clone(),
            originals,
        });
    }

    let Some(move_state) = guard.as_mut() else {
        return Vec::new();
    };

    for item in &move_state.last_positions {
        let mut notes = lanes.note_entries(item.step);
        if let Some(pos) = notes.iter().position(|note| {
            (note.transpose - item.transpose).abs() < f32::EPSILON
                && (note.delay - item.delay).abs() < f32::EPSILON
        }) {
            notes.remove(pos);
            lanes.set_note_entries(item.step, &notes);
            if notes.is_empty() {
                // An emptied step forgets the pad it played, so a note drawn
                // there later starts plain.
                lanes.set_step_param(item.step, StepParam::Variant, 0.0);
            }
        }
    }

    let mut next_positions = Vec::with_capacity(move_state.originals.len());
    for item in &move_state.originals {
        let item_start = item.step as f32 + item.delay;
        let time_offset = item_start - move_state.anchor_start;
        let lane_offset =
            piano_roll_transpose_to_lane(item.transpose) as isize - move_state.anchor_lane;
        let (next_step, next_delay) =
            piano_roll_time_to_step_delay((start + time_offset) as f64, num_steps);
        let next_lane = (lane + lane_offset).max(0) as usize;
        let next_transpose = piano_roll_lane_to_transpose(next_lane);
        let mut notes = lanes.note_entries(next_step);
        notes.push(PianoRollNote {
            transpose: next_transpose,
            duration: item.duration,
            delay: next_delay,
            id: item.note_id,
        });
        lanes.set_note_entries(next_step, &notes);
        carry_pad_variant(lanes, next_step, item.variant);
        let next_voice_idx =
            piano_roll_find_note_index(lanes, next_step, next_transpose, item.duration, next_delay)
                .unwrap_or(0);
        next_positions.push(PianoRollMoveItem {
            id: piano_roll_item_id(next_step, next_voice_idx),
            step: next_step,
            transpose: next_transpose,
            duration: item.duration,
            delay: next_delay,
            note_id: item.note_id,
            variant: item.variant,
        });
    }
    move_state.last_positions = next_positions;
    move_state
        .last_positions
        .iter()
        .map(|item| item.id)
        .collect()
}

fn stretch_piano_roll_items(
    lanes: &PianoRollLanes,
    num_steps: usize,
    ids: &[u64],
    anchor: f64,
    scale: f64,
    move_state: &Arc<Mutex<Option<PianoRollMoveState>>>,
) -> Vec<u64> {
    let mut sorted_ids = ids.to_vec();
    sorted_ids.sort_unstable();

    let mut guard = move_state.lock().unwrap();
    let needs_new_state = guard
        .as_ref()
        .map(|state| state.kind != PianoRollDragKind::Stretch || state.ids != sorted_ids)
        .unwrap_or(true);

    if needs_new_state {
        let originals = ids
            .iter()
            .filter_map(|&id| {
                let (step, voice_idx) = lanes.item_parts(id)?;
                let notes = lanes.note_entries(step);
                let note = notes.get(voice_idx)?;
                Some(PianoRollMoveItem {
                    id,
                    step,
                    transpose: note.transpose,
                    duration: note.duration,
                    delay: note.delay,
                    note_id: note.id,
                    variant: lanes.step_param(step, StepParam::Variant),
                })
            })
            .collect::<Vec<_>>();
        if originals.is_empty() {
            return Vec::new();
        }
        *guard = Some(PianoRollMoveState {
            kind: PianoRollDragKind::Stretch,
            ids: sorted_ids,
            anchor_id: 0,
            anchor_start: anchor as f32,
            anchor_lane: 0,
            last_positions: originals.clone(),
            originals,
        });
    }

    let Some(stretch_state) = guard.as_mut() else {
        return Vec::new();
    };

    for item in &stretch_state.last_positions {
        let mut notes = lanes.note_entries(item.step);
        // Match by id first: a same-pitch, same-offset unselected note earlier
        // in the step must not be taken for the stretched one.
        let by_id = notes
            .iter()
            .position(|note| item.note_id != 0 && note.id == item.note_id);
        if let Some(pos) = by_id.or_else(|| {
            notes.iter().position(|note| {
                (note.transpose - item.transpose).abs() < f32::EPSILON
                    && (note.delay - item.delay).abs() < f32::EPSILON
            })
        }) {
            notes.remove(pos);
            lanes.set_note_entries(item.step, &notes);
            if notes.is_empty() {
                lanes.set_step_param(item.step, StepParam::Variant, 0.0);
            }
        }
    }

    let mut next_positions = Vec::with_capacity(stretch_state.originals.len());
    for item in &stretch_state.originals {
        let orig_start = item.step as f64 + item.delay as f64;
        let next_start = anchor + (orig_start - anchor) * scale;
        let next_duration = piano_roll_sanitize_duration((item.duration as f64 * scale) as f32);
        let (next_step, next_delay) = piano_roll_time_to_step_delay(next_start, num_steps);
        let mut notes = lanes.note_entries(next_step);
        notes.push(PianoRollNote {
            transpose: item.transpose,
            duration: next_duration,
            delay: next_delay,
            id: item.note_id,
        });
        lanes.set_note_entries(next_step, &notes);
        carry_pad_variant(lanes, next_step, item.variant);
        let next_voice_idx = lanes
            .note_entries(next_step)
            .iter()
            .position(|note| item.note_id != 0 && note.id == item.note_id)
            .or_else(|| {
                piano_roll_find_note_index(
                    lanes,
                    next_step,
                    item.transpose,
                    next_duration,
                    next_delay,
                )
            })
            .unwrap_or(0);
        next_positions.push(PianoRollMoveItem {
            id: piano_roll_item_id(next_step, next_voice_idx),
            step: next_step,
            transpose: item.transpose,
            duration: next_duration,
            delay: next_delay,
            note_id: item.note_id,
            variant: item.variant,
        });
    }
    stretch_state.last_positions = next_positions;
    stretch_state
        .last_positions
        .iter()
        .map(|item| item.id)
        .collect()
}


#[cfg(test)]
mod resize_tests {
    use super::super::values::{list_value, map_value};
    use super::*;

    /// A moved note takes its step's pad variant along (rack pad variants
    /// spec §5), and the step it left forgets it.
    #[test]
    fn moving_a_note_carries_its_pad_variant() {
        let state = Arc::new(SequencerState::new(1, vec![]));
        let lanes = PianoRollLanes::live(&state, 0);
        let move_state = Arc::new(Mutex::new(None));
        lanes.set_note_entries(2, &[PianoRollNote {
            transpose: 0.0, duration: 1.0, delay: 0.0, id: 0,
        }]);
        lanes.set_step_param(2, StepParam::Variant, 2.0);
        let id = piano_roll_item_id(2, 0);
        let lane = piano_roll_transpose_to_lane(0.0) as isize;
        move_piano_roll_items_absolute(&lanes, 16, &[id], id, 6.0, lane, &move_state);
        assert_eq!(lanes.note_entries(6).len(), 1);
        assert_eq!(lanes.step_param(6, StepParam::Variant), 2.0);
        assert_eq!(lanes.step_param(2, StepParam::Variant), 0.0, "the emptied step is plain");
    }

    #[test]
    fn resize_short_delayed_note_preserves_its_start_and_selection_delta() {
        for chord in [false, true] {
            let state = Arc::new(SequencerState::new(1, vec![]));
            let lanes = PianoRollLanes::live(&state, 0);
            let selection = Arc::new(Mutex::new(HashSet::new()));
            let move_state = Arc::new(Mutex::new(None));
            let step = 2;
            state.pattern.patterns[0].set_step_active(step, true);
            state.pattern.step_data[0].set(step, StepParam::Duration, 0.5);
            if chord {
                state.pattern.chord_data[0].add_note_with_timing(step, 0.0, 0.5, 0.75);
            } else {
                state.pattern.step_data[0].set(step, StepParam::Delay, 0.75);
            }
            lanes.set_note_entries(5, &[PianoRollNote {
                transpose: 7.0, duration: 0.5, delay: 0.25, id: 0,
            }]);

            // First press without movement, then shorten repeatedly. The
            // first write converts a step-only note into a chord entry.
            for duration in [0.5, 0.25, PIANO_ROLL_MIN_DURATION] {
                let action = map_value([
                    ("type", Value::Keyword("resize-item-absolute".to_string())),
                    ("id", Value::Number(piano_roll_item_id(step, 0) as f64)),
                    ("ids", list_value(vec![
                        Value::Number(piano_roll_item_id(step, 0) as f64),
                        Value::Number(piano_roll_item_id(5, 0) as f64),
                    ])),
                    ("time", Value::Number((2.75 + duration) as f64)),
                    ("duration-delta", Value::Number((duration - 0.5) as f64)),
                ]);
                apply_piano_roll_action(&lanes, &selection, &move_state, &action)
                    .expect("resize action");
                let anchor = lanes.note_entries(step);
                assert_eq!(anchor[0].duration, duration, "chord={chord}");
                assert_eq!(anchor[0].delay, 0.75);
                let other = lanes.note_entries(5);
                assert_eq!(other[0].duration, duration);
                assert_eq!(other[0].delay, 0.25);
            }
        }
    }

    /// Three notes (step, pitch, length): (0, 0, 1), (4, 7, 2), (8, 3, 1) on a
    /// 16-step live pattern, then `op` applied to every note (empty :ids).
    fn transformed(op: &[(&'static str, Value)]) -> Result<Vec<(f32, f32, f32)>, String> {
        let state = Arc::new(SequencerState::new(1, vec![]));
        let lanes = PianoRollLanes::live(&state, 0);
        assert_eq!(lanes.num_steps(), 16);
        let selection = Arc::new(Mutex::new(HashSet::new()));
        let move_state = Arc::new(Mutex::new(None));
        for (step, transpose, duration) in [(0, 0.0, 1.0), (4, 7.0, 2.0), (8, 3.0, 1.0)] {
            lanes.set_note_entries(step, &[PianoRollNote { transpose, duration, delay: 0.0, id: 0 }]);
        }
        let mut fields = vec![("type", Value::Keyword("transform-items".to_string()))];
        fields.extend(op.iter().cloned());
        let action = map_value(fields);
        let clipboard = new_piano_roll_clipboard();
        let plan = piano_roll_history_plan(&lanes, &action, &clipboard)?.expect("recordable");
        apply_piano_roll_action(&lanes, &selection, &move_state, &action)?;
        let mut notes = Vec::new();
        for step in 0..16 {
            for n in lanes.note_entries(step) {
                assert!(plan.steps.contains(&step), "the undo snapshot covers step {step}");
                notes.push((step as f32 + n.delay, n.transpose, n.duration));
            }
        }
        Ok(notes)
    }

    fn op(name: &str) -> (&'static str, Value) {
        ("op", Value::Keyword(name.to_string()))
    }

    #[test]
    fn transform_items_transposes_reverses_inverts_and_legatos() {
        assert_eq!(
            transformed(&[op("transpose"), ("amount", Value::Number(12.0))]).unwrap(),
            vec![(0.0, 12.0, 1.0), (4.0, 19.0, 2.0), (8.0, 15.0, 1.0)]
        );
        // The span is 0..9: the last note's end becomes the first onset.
        assert_eq!(
            transformed(&[op("reverse")]).unwrap(),
            vec![(0.0, 3.0, 1.0), (3.0, 7.0, 2.0), (8.0, 0.0, 1.0)]
        );
        assert_eq!(
            transformed(&[op("invert")]).unwrap(),
            vec![(0.0, 7.0, 1.0), (4.0, 0.0, 2.0), (8.0, 4.0, 1.0)]
        );
        // Each note runs to the next onset; the last to the pattern's end.
        assert_eq!(
            transformed(&[op("legato")]).unwrap(),
            vec![(0.0, 0.0, 4.0), (4.0, 7.0, 4.0), (8.0, 3.0, 8.0)]
        );
    }

    #[test]
    fn transform_items_scales_time_and_refuses_what_does_not_fit() {
        assert_eq!(
            transformed(&[op("scale-time"), ("factor", Value::Number(0.5))]).unwrap(),
            vec![(0.0, 0.0, 0.5), (2.0, 7.0, 1.0), (4.0, 3.0, 0.5)]
        );
        // ×2 would put the last onset on step 16 of a 16-step pattern.
        let error = transformed(&[op("scale-time"), ("factor", Value::Number(2.0))]).unwrap_err();
        assert!(error.contains("do not fit"), "{error}");
    }

    #[test]
    fn nudge_selection_supports_fractional_grid_deltas() {
        let state = Arc::new(SequencerState::new(1, vec![]));
        let lanes = PianoRollLanes::live(&state, 0);
        let selection = Arc::new(Mutex::new(HashSet::new()));
        let move_state = Arc::new(Mutex::new(None));
        lanes.set_note_entries(2, &[PianoRollNote {
            transpose: 0.0, duration: 1.0, delay: 0.75, id: 0,
        }]);
        let id = piano_roll_item_id(2, 0);

        // Nudge right by +0.5 crosses from step 2 delay 0.75 -> step 3 delay 0.25.
        let right = map_value([
            ("type", Value::Keyword("nudge-selection".to_string())),
            ("ids", list_value(vec![Value::Number(id as f64)])),
            ("delta-time", Value::Number(0.5)),
            ("delta-lane", Value::Number(0.0)),
        ]);
        let clipboard = new_piano_roll_clipboard();
        let plan = piano_roll_history_plan(&lanes, &right, &clipboard)
            .expect("plan")
            .expect("some plan");
        assert!(plan.steps.contains(&2) && plan.steps.contains(&3));
        apply_piano_roll_action(&lanes, &selection, &move_state, &right).expect("nudge right");
        assert!(lanes.note_entries(2).is_empty());
        let moved = lanes.note_entries(3);
        assert_eq!(moved.len(), 1);
        assert!((moved[0].delay - 0.25).abs() < 1e-6);

        // Nudge left by -0.25 lands squarely on step 3 delay 0.0.
        let next_id = *selection.lock().unwrap().iter().next().expect("selected");
        let left = map_value([
            ("type", Value::Keyword("nudge-selection".to_string())),
            ("ids", list_value(vec![Value::Number(next_id as f64)])),
            ("delta-time", Value::Number(-0.25)),
            ("delta-lane", Value::Number(0.0)),
        ]);
        apply_piano_roll_action(&lanes, &selection, &move_state, &left).expect("nudge left");
        let landed = lanes.note_entries(3);
        assert_eq!(landed.len(), 1);
        assert!((landed[0].delay - 0.0).abs() < 1e-6);
    }

    #[test]
    fn stretch_items_scales_timing_and_duration_from_anchor_and_preserves_originals() {
        let state = Arc::new(SequencerState::new(1, vec![]));
        let lanes = PianoRollLanes::live(&state, 0);
        let selection = Arc::new(Mutex::new(HashSet::new()));
        let move_state = Arc::new(Mutex::new(None));
        lanes.set_note_entries(2, &[PianoRollNote {
            transpose: 0.0, duration: 1.0, delay: 0.0, id: 101,
        }]);
        lanes.set_note_entries(4, &[PianoRollNote {
            transpose: 4.0, duration: 1.0, delay: 0.0, id: 102,
        }]);
        let ids = vec![
            Value::Number(piano_roll_item_id(2, 0) as f64),
            Value::Number(piano_roll_item_id(4, 0) as f64),
        ];

        // Stretch 2x from anchor=2.0 -> note 1 stays at 2.0 (dur 2.0), note 2 moves to 6.0 (dur 2.0).
        let stretch_2x = map_value([
            ("type", Value::Keyword("stretch-items".to_string())),
            ("ids", list_value(ids.clone())),
            ("anchor", Value::Number(2.0)),
            ("scale", Value::Number(2.0)),
        ]);
        let touched = piano_roll_gesture_touched_steps(&lanes, &move_state, &stretch_2x)
            .expect("touched steps");
        assert!(touched.contains(&2) && touched.contains(&4) && touched.contains(&6));
        apply_piano_roll_action(&lanes, &selection, &move_state, &stretch_2x).expect("stretch 2x");
        assert_eq!(lanes.note_entries(2)[0].duration, 2.0);
        assert!(lanes.note_entries(4).is_empty());
        assert_eq!(lanes.note_entries(6)[0].duration, 2.0);
        assert_eq!(selection.lock().unwrap().len(), 2);

        // Shrink back to 1.0 within the same gesture -> restores exact originals (step 2 & 4, dur 1.0).
        let stretch_1x = map_value([
            ("type", Value::Keyword("stretch-items".to_string())),
            ("ids", list_value(ids)),
            ("anchor", Value::Number(2.0)),
            ("scale", Value::Number(1.0)),
        ]);
        apply_piano_roll_action(&lanes, &selection, &move_state, &stretch_1x).expect("stretch 1x");
        assert_eq!(lanes.note_entries(2)[0].duration, 1.0);
        assert_eq!(lanes.note_entries(4)[0].duration, 1.0);
        assert!(lanes.note_entries(6).is_empty());
    }
}
