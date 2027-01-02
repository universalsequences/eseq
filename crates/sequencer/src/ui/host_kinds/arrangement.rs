//! The arrangement (spec §14, stage 7d): the `song` and `region`
//! singletons, the scene lane's `scene-span`s, the tracks' arrangement
//! `clip`s and pattern `cell`s, and `track.governed` / `track.latched`.
//!
//! Identity: clips are keyed (track instance id, clip id), the arrangement's
//! stable `ClipId`, so a move or resize keeps the instance; cells (track
//! instance id, pattern id), the pool's stable `PatternId`. Both are
//! registered with their track and dropped with it (a project load replaces
//! them with the tracks). Scene changes carry no ids, so scene spans are
//! positional (`(index)`), like steps: an edit re-pushes their values.
//!
//! Feeds, each behind its own key (none reads the history revision, so a
//! knob drag re-derives none of them):
//! - Structure (the clips with their fields, the scene spans, the song's
//!   `exists`, `end` and `loop`): the committed-song revision, the track and
//!   scene instances (a reorder remaps the lanes in place, moving no song
//!   revision) and the cell set ([`SongState::structure_syncs`] counts).
//! - Source content (`num-steps`, `length`, `events`, from
//!   `collect_lane_pattern_events`): the pattern epoch and pool content
//!   revision. Values are cached per (track instance, source); after a
//!   structure-only change only clips whose (track, source) is new are
//!   pushed, and only missing sources' lanes are previewed.
//! - Note dots (`note-dots`, the timeline's flattened preview of the notes
//!   the clip plays, [`clip_note_dots`]): a pattern clip's are its source's
//!   whole cycle, built with the source; a take clip's are the take's window
//!   at the clip's span and offset, kept per clip under that window. Pushed
//!   after a structure sync or a content change, so a lane that re-renders
//!   (a recording lane, every frame) flattens nothing.
//! - Sound dots (`dot`, `dot-color`, `App::song_clip_sounds_in`): the song
//!   revision, the scenes revision (the patches and their palette colors
//!   live there), the sound binding epoch and the structure.
//! - Cells (`SequencerState::tracks_pattern_cells`, one scenes lock, shared
//!   with the legacy `track-pattern-cell-*` fields): the scenes revision,
//!   current scene, pattern epoch, song-row mirror epoch, track generation,
//!   take-lane and silenced masks and the track and bank instances.
//! - Cell notes (`note-dots` on pattern cells, the mixer clip slot's mini
//!   piano roll, [`cell_note_floats`]): the cell set, the pattern epoch and
//!   the pool content revision; while recording, the playing cells read the
//!   live mirror every tick. A cell is re-pushed only when its notes changed.
//! - The song's mode, cursor, errors, bound clip and region are `App` state
//!   no counter tracks: compared every tick with what was last pushed
//!   ([`SongPushed`], reset when the singletons are re-registered),
//!   allocating only on a change.
//! - `track.governed` (`song_take_lane_states`): [`GovernKey`].
//! - Live (`song.position`, `manual-latch`, `scene-latched`,
//!   `track.latched`, `cell.queued`, `cell.selected`): shared sequencer
//!   state while observed; the cells' are kept in an [`ObservedList`].

use super::*;
use sequencer::app::song_region::SongRegionSelection;
use sequencer::sequencer::{
    arrangement_scene_spans, ArrClip, ClipId, SceneSpan, ScenePushPoint,
};

/// How closely the in-flight push curve follows the gesture; the
/// stop-commit thins the whole gesture again with its own tolerance.
const PENDING_PUSH_THIN_TOLERANCE: f32 = 0.002;

/// One push region as the arrangement draws it: `points` are beat offsets
/// from `start`, published as fractions of the region (`:offset`). A
/// provisional push has no `cid`.
fn push_region_value(
    cid: Option<ClipId>,
    start: f64,
    end: f64,
    target_scene: usize,
    points: &[ScenePushPoint],
) -> Value {
    let length = (end - start).max(f64::EPSILON);
    let points = crate::values::list_value(points.iter().map(|point| {
        crate::values::map_value([
            ("offset", number((point.beat / length).clamp(0.0, 1.0))),
            ("value", number(point.value as f64)),
        ])
    }));
    let cid = cid.map_or(Value::Nil, |cid| number(cid.0 as f64));
    crate::values::map_value([
        ("cid", cid),
        ("start", number(start)),
        ("end", number(end)),
        ("target", number(target_scene as f64)),
        ("points", points),
    ])
}

/// What the arrangement half of the sync keeps across ticks.
#[derive(Default)]
pub(super) struct SongState {
    /// What the structure was last synced under; `None` forces a sync.
    structure: Option<StructureKey>,
    /// Counts structure syncs (tests: a knob drag rebuilds no clips).
    pub(super) structure_syncs: u64,
    /// Moves with every structure sync (the clip instances may have
    /// changed): part of [`GovernKey`], the dots' key and the region's.
    generation: u64,
    /// (pattern epoch, pool content revision) the source cache holds.
    sources_key: Option<(u64, u64)>,
    /// Built source values per (track instance, source).
    sources: HashMap<(InstanceId, ClipSource), SourceContent>,
    /// A take clip's note dots, under the window (start, end, offset bits)
    /// they were flattened for; cleared with the sources.
    take_dots: HashMap<InstanceId, ([u64; 3], Value)>,
    /// (song revision, scenes revision, sound binding epoch, generation)
    /// the dots were last pushed under.
    dots_key: Option<(u64, u64, usize, u64)>,
    /// Every clip instance with its lane and source, in lane order.
    clips: Vec<ClipRow>,
    /// The scene span instances by position ([`registry::reconcile`]).
    spans: HashMap<u64, InstanceId>,
    /// What the cells were last synced under.
    cells_key: Option<CellKey>,
    /// Moves when the cell set changes: part of [`StructureKey`] (a clip's
    /// `cell`).
    cells_generation: u64,
    /// Every cell instance, and the observed ones per observer epoch.
    cells: Vec<InstanceId>,
    /// The pattern cells with their (track, pattern id, playing), for the
    /// notes feed.
    pattern_cells: Vec<(InstanceId, usize, u64, bool)>,
    /// The audio clip cells with their (track, clip id), for live `slicing`.
    audio_cells: Vec<(InstanceId, usize, u64)>,
    /// Each audio clip cell's `slicing` state as last pushed.
    cell_slicing: HashMap<InstanceId, bool>,
    /// (cells generation, pattern epoch, pool content revision, recording)
    /// the cells' notes were last pushed under.
    cell_notes_key: Option<(u64, u64, u64, bool)>,
    /// Each pattern cell's notes as last pushed.
    cell_notes: HashMap<InstanceId, Vec<f64>>,
    cell_observed: ObservedList,
    pushed: SongPushed,
    governed: Option<GovernKey>,
    /// `track.overriding`, `song.overriding` and `song.play-launches` as
    /// last pushed, under the structure generation.
    overriding: Option<(u64, OverrideKey, Vec<i64>)>,
    /// What the groups' rack lanes (`arr-clips`) were last synced under.
    rack_lanes_key: Option<RackLanesKey>,
    /// The provisional capture surface (`pending`).
    pub(super) pending: PendingState,
    /// What the tracks' `audio-regions` were last pushed under:
    /// `App::audio_view_key` and the track instances.
    audio_key: Option<((u64, u32, usize, u64), Vec<Option<InstanceId>>)>,
    /// The edited region (track, id, source file) and how many onsets its
    /// track's `edited-region` was last pushed with.
    edited_region_key: Option<(Option<InstanceId>, u64, String, usize)>,
    /// What the tracks' `audio-input` was last pushed under: the input
    /// view key, the arm flags and the track instances.
    audio_input_key: Option<((u64, usize, usize), Vec<bool>, Vec<Option<InstanceId>>)>,
    /// The input devices `project.audio-input-options` was last built from.
    audio_devices: Option<Vec<sequencer::audio_input::InputDeviceInfo>>,
    /// Each track's `input-peak` as last pushed.
    input_peaks: Vec<f32>,
    /// What the tracks' `audio-session` was last pushed under
    /// ([`audio_session_key`]).
    audio_session_key: Option<AudioSessionKey>,
    /// Cached Lisp onset list for the currently shown clip, keyed by
    /// `(clip_id, slice_ptr, len, rate)` so interactive stamp drags avoid
    /// allocating thousands of `Value::Number` cells on long stems.
    shown_onsets_cache: Option<(u64, usize, usize, u32, Value)>,
    /// Each track's `session-position` as last pushed (`None`: nil).
    session_positions: Vec<Option<f64>>,
    /// Each track's `shown-session-position` as last pushed (`None`: uninitialized).
    shown_session_positions: Vec<Option<f64>>,
    /// Each track's active slice playhead `(pos, start, end, dir)` as last pushed.
    shown_slice_heads: Vec<Option<(f64, f64, f64, f64)>>,
    /// Each track's `session-progress` as last pushed (`None`: nil).
    session_progress: Vec<Option<SessionProgress>>,
    /// Each track's `session-phase` as last pushed, in `SESSION_PHASE_STEPS`.
    session_phases: Vec<u16>,
    /// The tracks whose `audio-recording` is not nil.
    recording_tracks: Vec<usize>,
    /// The committed song revision `song.pushes` was last pushed under.
    pushes_key: Option<u64>,
    /// What `song.pending-pushes` was last pushed under: the capture take's
    /// push revision and, while a push is held, the record head it grows
    /// to (`Some(None)`: pushed empty, no capture take).
    pending_pushes_key: Option<Option<(u64, Option<u64>)>>,
    /// The take's released pushes as last built: they never change again,
    /// so only the held one is rebuilt while a gesture runs.
    pending_released: Vec<Value>,
}

impl SongState {
    /// Instances that stand for their kinds in the stale check (a hot
    /// reload drops a kind's instances together): the spans, the first clip,
    /// the first cell and the first pending instance of each kind.
    pub(super) fn representatives(&self) -> impl Iterator<Item = &InstanceId> {
        let clip = self.clips.first().map(|row| &row.id);
        let spans = self.spans.values().chain(clip).chain(self.cells.first());
        spans.chain(self.pending.representatives())
    }

    /// Moves with every structure sync (the clip instances may have
    /// changed).
    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    /// Force every keyed feed at the next tick (a schema change or a hot
    /// reload dropped instances); the registered instances are kept.
    pub(super) fn invalidate(&mut self) {
        self.structure = None;
        self.sources_key = None;
        self.sources.clear();
        self.take_dots.clear();
        self.dots_key = None;
        self.cells_key = None;
        self.cell_notes_key = None;
        self.cell_notes.clear();
        self.cell_observed.reset();
        self.pushed = SongPushed::default();
        self.governed = None;
        self.overriding = None;
        self.rack_lanes_key = None;
        self.pushes_key = None;
        self.pending_pushes_key = None;
        self.pending_released.clear();
        self.pending.invalidate();
    }
}

/// The inputs of the structure sync.
#[derive(Clone, PartialEq)]
struct StructureKey {
    revision: u64,
    tracks: Vec<Option<InstanceId>>,
    scenes: Vec<Option<InstanceId>>,
    cells: u64,
}

/// The inputs of the cell model sync, compared each tick without
/// allocating ([`CellKey::matches`]).
#[derive(Clone, PartialEq)]
struct CellKey {
    scenes_revision: u64,
    current_scene: usize,
    pattern_epoch: u64,
    song_row_mirror_epoch: u64,
    track_generation: u64,
    take_lanes: u64,
    /// [`timeline_lanes`]: what `clip-playing` leaves out.
    timeline: u64,
    silenced: Vec<bool>,
    tracks: Vec<Option<InstanceId>>,
    banks: Vec<Option<InstanceId>>,
    /// Audio tracks' session clips: the store revision and each track's
    /// playing clip.
    audio_clips: (u64, Vec<u64>),
}

/// What the tracks' `audio-session` depends on: the clip store revision,
/// the App's Clip View revision (decodes, the selected clip), the tempo
/// (the effective sample BPM of a clip with none), and the track instances.
/// Live playback state is NOT part of this key — clip play buttons bind
/// `#'cell.active` and the Clip View waveform binds `#'t.shown-session-position`
/// so Play/Stop never re-renders audio clip grids.
type AudioSessionKey = (u64, u64, u32, Vec<Option<InstanceId>>);

fn audio_session_key(app: &app::App, track_ids: &[Option<InstanceId>]) -> AudioSessionKey {
    (
        app.audio_clip_store().revision(),
        app.audio_clip_view_revision(),
        app.state.transport.bpm.load(Ordering::Relaxed),
        track_ids.to_vec(),
    )
}

/// Audio track `track`'s lit clip, or 0: the one sounding while the
/// transport runs; while it is stopped, the one Play will start (its
/// current launch), so a paused track shows what it is about to play.
fn audio_lit_clip(app: &app::App, track: usize) -> u64 {
    if app.state.is_playing() {
        app.state
            .audio_player_slots()
            .board
            .status(track)
            .playing_clip
    } else {
        app.audio_clip_current_launch(track)
            .map_or(0, |launch| launch.clip)
    }
}

/// A track's `session-progress` (Ableton's track status: the pass count
/// and a pass's length), which moves once a pass; the pie's phase within the
/// pass is `session-phase`, bound straight to the shader.
#[derive(Clone, Copy, PartialEq)]
struct SessionProgress {
    looping: bool,
    /// Whole passes behind the playhead.
    passes: u32,
    /// One pass's length in timeline beats, in 1/64ths.
    beats: u32,
}

/// `session-phase` steps: finer than the pie can show.
const SESSION_PHASE_STEPS: f64 = 128.0;

impl SessionProgress {
    fn new(progress: sequencer::audio_track::ClipProgress) -> Self {
        Self {
            looping: progress.looping,
            passes: progress.cycles.max(0.0).floor() as u32,
            beats: (progress.cycle_beats * 64.0).round() as u32,
        }
    }

    /// `{:looping :passes :beats}`.
    fn value(self) -> Value {
        crate::values::map_value([
            ("looping", Value::Bool(self.looping)),
            ("passes", number(f64::from(self.passes))),
            ("beats", number(f64::from(self.beats) / 64.0)),
        ])
    }
}

/// Audio tracks' cells: the store's revision and the clip each lights.
fn audio_cell_key(app: &app::App, count: usize) -> (u64, Vec<u64>) {
    let lit = (0..count).map(|track| {
        if app.is_audio_track(track) {
            audio_lit_clip(app, track)
        } else {
            0
        }
    });
    (app.audio_clip_store().revision(), lit.collect())
}

/// The tracks that follow the playing arrangement: what sounds there is the
/// timeline's, so the clip stop has nothing to stop.
fn timeline_lanes(app: &app::App) -> u64 {
    if app.song_playback_authority_active() {
        !app.state.song_manual_latch_mask()
    } else {
        0
    }
}

impl CellKey {
    /// The key now: the counters and masks, the silenced flags of `count`
    /// tracks and the track and bank instances.
    fn read(app: &app::App, tracks: &[Option<InstanceId>], banks: &[Option<InstanceId>]) -> Self {
        let state = &app.state;
        Self {
            scenes_revision: state.project_scenes_revision(),
            current_scene: state.current_scene_index(),
            pattern_epoch: state.transport.pattern_epoch.load(Ordering::Relaxed),
            song_row_mirror_epoch: app.song_row_mirror_epoch,
            track_generation: app.track_registry.generation(),
            take_lanes: state.song_take_lane_mask(),
            timeline: timeline_lanes(app),
            silenced: (0..tracks.len())
                .map(|track| state.is_scene_silenced(track))
                .collect(),
            tracks: tracks.to_vec(),
            banks: banks.to_vec(),
            audio_clips: audio_cell_key(app, tracks.len()),
        }
    }

    /// Whether the key now is still `self`.
    fn matches(
        &self,
        app: &app::App,
        tracks: &[Option<InstanceId>],
        banks: &[Option<InstanceId>],
    ) -> bool {
        let state = &app.state;
        self.scenes_revision == state.project_scenes_revision()
            && self.current_scene == state.current_scene_index()
            && self.pattern_epoch == state.transport.pattern_epoch.load(Ordering::Relaxed)
            && self.song_row_mirror_epoch == app.song_row_mirror_epoch
            && self.track_generation == app.track_registry.generation()
            && self.take_lanes == state.song_take_lane_mask()
            && self.timeline == timeline_lanes(app)
            && self.tracks == tracks
            && self.banks == banks
            && self.audio_clips == audio_cell_key(app, tracks.len())
            && (0..tracks.len())
                .map(|track| state.is_scene_silenced(track))
                .eq(self.silenced.iter().copied())
    }
}

/// One registered clip: its lane (track position), track instance, clip id,
/// source and span (start and end beats, offset steps).
#[derive(Clone, Copy)]
struct ClipRow {
    id: InstanceId,
    track: usize,
    track_id: InstanceId,
    cid: u64,
    source: ClipSource,
    span: [f64; 3],
}

/// One source's content: the kind values and, for the note dots, the raw
/// notes and one whole cycle flattened.
struct SourceContent {
    num_steps: f64,
    length: f64,
    notes: Vec<(f64, f64, f64, f64)>,
    events: Value,
    cycle_dots: Value,
}

impl SourceContent {
    fn of(entry: Option<&LanePatternEvents>) -> Self {
        let (num_steps, length, notes) = entry.map_or((0.0, 0.0, Vec::new()), |entry| {
            (
                entry.num_steps as f64,
                entry.length_beats,
                entry.events.clone(),
            )
        });
        Self {
            num_steps,
            length,
            events: pattern_events_value(&notes),
            cycle_dots: windowed_dots(&notes, 0.0, num_steps.max(1.0)),
            notes,
        }
    }
}

/// Dots per item at most (`windowed_dots`).
const DOT_CAP: f64 = 256.0;

/// Notes a mixer clip slot's preview draws at most (`clip-note-preview`'s
/// float array holds three per note).
const CELL_NOTE_CAP: f64 = 48.0;

/// One pattern cycle's notes as the mixer clip slot's mini piano roll: a
/// flat `[offset value width ...]` list, at most [`CELL_NOTE_CAP`] notes,
/// placed as the arrangement's dots are ([`windowed_dots`]).
pub(crate) fn cell_note_floats(notes: &[(f64, f64, f64, f64)], num_steps: f64) -> Vec<f64> {
    flat_dots(notes, 0.0, num_steps.max(1.0), CELL_NOTE_CAP)
        .into_iter()
        .flat_map(|(offset, value, width)| [offset, value, width])
        .collect()
}

/// A clip's notes as the timeline's dots (arrangement timeline spec 7.1),
/// the Lisp view's `clip-content` before it moved here: a pattern clip shows
/// its source's whole cycle (the widget tiles and phases it); a take clip the
/// step window it plays, clamped to the take's end (takes spec 11.3).
pub(crate) fn clip_note_dots(
    take: bool,
    [start, end, offset]: [f64; 3],
    num_steps: f64,
    length: f64,
    notes: &[(f64, f64, f64, f64)],
) -> Value {
    if !take || length <= 0.0 || num_steps <= 0.0 {
        return windowed_dots(notes, 0.0, num_steps.max(1.0));
    }
    let step_beats = length / num_steps;
    let remaining_steps = (num_steps - offset).max(0.0);
    let end = end.min(start + remaining_steps * step_beats);
    windowed_dots(notes, offset, ((end - start) / step_beats).max(0.000001))
}

/// The notes inside the step window [from, from + span) as dots normalized
/// to it (`offset`, `value`: the transpose spread over the notes' range,
/// `width`: the note's length, never past the window's end), at most
/// [`DOT_CAP`]: notes in one 1/cap-wide bucket draw as the bucket's first.
/// The same arithmetic as the view's `windowed-dots` (the provisional items
/// still flatten there), so both draw alike.
fn windowed_dots(notes: &[(f64, f64, f64, f64)], from: f64, span: f64) -> Value {
    list_value(flat_dots(notes, from, span, DOT_CAP).into_iter().map(|(offset, value, width)| {
        map_value([
            ("offset", number(offset)),
            ("value", number(value)),
            ("width", number(width)),
        ])
    }))
}

/// [`windowed_dots`]' arithmetic, `cap` buckets wide, as (offset, value,
/// width) triples.
fn flat_dots(
    notes: &[(f64, f64, f64, f64)],
    from: f64,
    span: f64,
    cap: f64,
) -> Vec<(f64, f64, f64)> {
    let inside: Vec<_> = notes
        .iter()
        .filter(|(time, ..)| *time >= from && *time < from + span)
        .collect();
    let Some(first) = inside.first() else {
        return Vec::new();
    };
    let (lo, hi) = inside.iter().fold((first.1, first.1), |(lo, hi), note| {
        (lo.min(note.1), hi.max(note.1))
    });
    let mut last = -1.0;
    let mut dots = Vec::new();
    for (time, note, _, duration) in inside {
        let offset = ((time - from) / span).min(0.999).max(0.0);
        let bucket = (offset * cap).floor();
        if bucket == last {
            continue;
        }
        last = bucket;
        let value = if hi == lo {
            0.5
        } else {
            0.15 + 0.7 * ((note - lo) / (hi - lo))
        };
        let width = (duration.max(0.0) / span).min(1.0 - offset).max(0.0);
        dots.push((offset, value, width));
    }
    dots
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ClipSource {
    Pattern(u64),
    Take(u64),
}

impl ClipSource {
    fn of(clip: &ArrClip) -> Self {
        match clip.take_id {
            Some(take) => Self::Take(take),
            None => Self::Pattern(clip.pattern_id.unwrap_or(0)),
        }
    }

    fn previews(&self, entry: &LanePatternEvents) -> bool {
        match *self {
            Self::Take(take) => entry.take_id == Some(take),
            Self::Pattern(pattern) => entry.take_id.is_none() && entry.pattern_id == pattern,
        }
    }
}

/// The song fields last pushed from `App` state that no counter tracks,
/// for the singleton instances in `singletons`.
#[derive(Default)]
struct SongPushed {
    singletons: Option<(InstanceId, Option<InstanceId>)>,
    mode: Option<&'static str>,
    recording_kind: Option<&'static str>,
    cursor: Option<f64>,
    edit_error: Option<Option<String>>,
    capture: Option<(bool, Option<String>)>,
    /// The region, under the structure generation (its tracks are track
    /// positions).
    region: Option<(Option<SongRegionSelection>, u64, u64, Vec<sequencer::sequencer::TrackId>)>,
}

/// What the rack lanes derive from: the committed song (the lanes), the
/// scenes (the banks: clip names, colors and member cells), the pattern
/// content the rings summarize, and the group instances.
#[derive(Clone, Copy, PartialEq)]
struct RackLanesKey {
    song: u64,
    scenes: u64,
    pattern_epoch: u64,
    pool_content: u64,
    groups: u64,
}

/// One rack clip as the rack row and the member rows draw it
/// (docs/arrangement-rack-lanes-spec.md §6), independent of where a span
/// places it.
struct RackClipSummary {
    name: Value,
    color: Value,
    /// Per member, outermost first: its hits as offsets around one cycle of
    /// its pattern.
    rings: Value,
    /// The clip's loop length in beats (its longest member).
    length: f64,
    /// Per member with a pattern: (track, pattern id, steps, one cycle in
    /// beats, the cycle's note dots).
    members: Vec<(usize, u64, f64, f64, Value)>,
}

/// Where a span sits in a cycle of `length` beats, `elapsed` beats past its
/// anchor (0 for an empty cycle).
fn cycle_phase(elapsed: f64, length: f64) -> f64 {
    if length > 0.0 {
        (elapsed / length).rem_euclid(1.0)
    } else {
        0.0
    }
}

/// Rack `group_id`'s clip `rack_clip` summarized (an empty summary for a
/// missing clip: the span plays silence and draws unnamed).
fn rack_clip_summary(
    scenes: &sequencer::sequencer::ProjectScenes,
    group_id: u64,
    rack_clip: Option<u64>,
) -> RackClipSummary {
    let bank = scenes.rack_bank(group_id);
    let position = rack_clip.and_then(|rack_clip| {
        bank?.clips.iter().position(|clip| clip.id == rack_clip)
    });
    let clip = position.and_then(|position| bank?.clips.get(position));
    let label = clip.zip(position).map_or(String::new(), |(clip, position)| {
        sequencer::sequencer::rack_clip_label(&clip.name, position)
    });
    let mut summary = RackClipSummary {
        name: text(&label),
        color: clip
            .and_then(|clip| clip.color)
            .map_or(Value::Nil, |[r, g, b]| list_value([number(r), number(g), number(b)])),
        rings: list_value(Vec::<Value>::new()),
        length: 0.0,
        members: Vec::new(),
    };
    let (Some(clip), Some(bank)) = (clip, bank) else {
        return summary;
    };
    let mut rings = Vec::new();
    for (track, cell) in bank.members.iter().zip(&clip.cells) {
        let Some(entry) =
            cell.and_then(|pattern| arrangement_pattern_preview(scenes, *track, pattern))
        else {
            rings.push(list_value(Vec::<Value>::new()));
            continue;
        };
        summary.length = summary.length.max(entry.length_beats);
        let steps = (entry.num_steps as f64).max(1.0);
        let mut hits: Vec<f64> = entry.events.iter().map(|event| event.0 / steps).collect();
        hits.dedup();
        rings.push(list_value(hits.into_iter().map(number)));
        summary.members.push((
            *track,
            entry.pattern_id,
            steps,
            entry.length_beats,
            windowed_dots(&entry.events, 0.0, steps),
        ));
    }
    summary.rings = list_value(rings);
    summary
}

/// One rack-lane span as the dict the rack row and member rows draw: a
/// committed clip (`cid`, `end`, and its `cycle`) or a provisional one of a
/// running capture (no `cid` or `end`: it ends at the next one's start or
/// the record head, so its `length` stands in for the cycle the view
/// derives). `phase` and the members' are measured from `anchor`.
fn rack_span_value(
    summary: &RackClipSummary,
    cid: Option<ClipId>,
    start: f64,
    end: Option<f64>,
    anchor: f64,
    rack_clip: Option<u64>,
) -> Value {
    let elapsed = start - anchor;
    let members = summary.members.iter().map(|(track, pid, steps, length, dots)| {
        let phase = cycle_phase(elapsed, *length);
        map_value([
            ("track", number(*track as f64)),
            ("pid", number(*pid as f64)),
            ("length", number(*length)),
            ("note-dots", dots.clone()),
            ("phase", number(phase)),
            ("offset-steps", number(phase * steps)),
        ])
    });
    let mut fields = vec![
        ("start", number(start)),
        ("rack-clip", rack_clip.map_or(Value::Nil, |id| number(id as f64))),
        ("name", summary.name.clone()),
        ("color", summary.color.clone()),
        ("rings", summary.rings.clone()),
        ("length", number(summary.length)),
        ("phase", number(cycle_phase(elapsed, summary.length))),
        ("members", list_value(members.collect::<Vec<_>>())),
    ];
    if let (Some(cid), Some(end)) = (cid, end) {
        let span = end - start;
        let cycle = if summary.length > 0.0 && span > 0.0 {
            summary.length / span
        } else {
            1.0
        };
        fields.extend([
            ("cid", number(cid.0 as f64)),
            ("end", number(end)),
            ("cycle", number(cycle)),
        ]);
    }
    map_value(fields)
}

/// Rack clip summaries, built once per (group, rack clip) however many
/// spans play it.
#[derive(Default)]
struct RackSummaries(HashMap<(u64, Option<u64>), RackClipSummary>);

impl RackSummaries {
    fn get(
        &mut self,
        scenes: &sequencer::sequencer::ProjectScenes,
        group_id: u64,
        rack_clip: Option<u64>,
    ) -> &RackClipSummary {
        self.0
            .entry((group_id, rack_clip))
            .or_insert_with(|| rack_clip_summary(scenes, group_id, rack_clip))
    }
}

/// What `song_take_lane_states` reads: song playback authority, the
/// mirrored row, the latch mask, the running song, and the structure
/// generation (the track instances, and the take claims a recorded edit
/// moves).
#[derive(Clone, Copy, PartialEq)]
struct GovernKey {
    authority: bool,
    row: Option<usize>,
    latch: u64,
    held: u64,
    song: usize,
    generation: u64,
}

impl HostKinds {
    /// The tracks' pattern cells (`t.cells`): registered per track by
    /// pattern id, their model fields (`active`, `assigned`, `override`, the
    /// banks using them), when [`CellKey`] moved. Runs after the model sync
    /// (tracks and banks).
    pub(super) fn sync_cell_model(&mut self, pusher: &mut Pusher<'_>, app: &app::App) {
        let (tracks, banks) = (&self.track_ids, &self.bank_ids);
        if let Some(key) = &self.song.cells_key {
            if key.matches(app, tracks, banks) {
                return;
            }
        }
        let key = CellKey::read(app, tracks, banks);
        let tracks = app.state.tracks_pattern_cells(self.track_ids.len());
        let mut all = Vec::new();
        let mut pattern_cells = Vec::new();
        let mut audio_cells = Vec::new();
        let mut max_clip_slot: usize = 0;
        for (track, (cells, memberships)) in tracks.iter().enumerate() {
            let Some(track_id) = self.track_ids[track] else {
                continue;
            };
            if app.is_audio_track(track) {
                max_clip_slot = max_clip_slot.max(self.push_audio_cells(
                    pusher, app, track, track_id, &mut all, &mut audio_cells,
                ));
                continue;
            }
            let wanted: Vec<u64> = cells.iter().map(|cell| cell.pattern_id.0).collect();
            let ids = pusher.reconcile_children(track_id, CELL, &wanted);
            let first = all.len();
            for (cell, id) in cells.iter().zip(ids) {
                let Some(id) = id else { continue };
                if let Some(slot) = cell.slot {
                    max_clip_slot = max_clip_slot.max(slot + 1);
                }
                pusher.push(id, f::CELL_TRACK, Value::Instance(track_id));
                pusher.push(id, f::CELL_PID, number(cell.pattern_id.0 as f64));
                pusher.push(id, f::CELL_ACTIVE, Value::Bool(cell.active_effective));
                pusher.push(id, f::CELL_SLICING, Value::Bool(false));
                let assigned = Value::Bool(cell.assigned_to_current_scene);
                pusher.push(id, f::CELL_ASSIGNED, assigned);
                pusher.push(id, f::CELL_OVERRIDE, Value::Bool(cell.overridden));
                let banks = memberships.get(&cell.pattern_id).into_iter().flatten();
                let banks = banks.filter_map(|bank| self.bank_ids.get(*bank).copied().flatten());
                pusher.push(id, f::CELL_BANKS, instance_list(banks));
                pusher.push(
                    id,
                    f::CELL_SLOT,
                    cell.slot.map_or(Value::Nil, |slot| number(slot as f64)),
                );
                pusher.push(id, f::CELL_NAME, Value::String(cell.name.clone()));
                pattern_cells.push((id, track, cell.pattern_id.0, cell.active_effective));
                all.push(id);
            }
            let list = instance_list(all[first..].iter().copied());
            pusher.push(track_id, f::TRACK_CELLS, list);
            let active_pattern = cells
                .iter()
                .find(|cell| cell.active_effective)
                .map_or(0, |cell| cell.pattern_id.0);
            let stoppable = active_pattern != 0 && (track >= 64 || key.timeline >> track & 1 == 0);
            pusher.push(track_id, f::TRACK_CLIP_PLAYING, Value::Bool(stoppable));
            pusher.push(track_id, f::TRACK_ACTIVE_PATTERN, number(active_pattern as f64));
        }
        if let Some(project) = pusher.singleton(PROJECT) {
            pusher.push(project, f::PROJECT_MAX_CLIP_SLOT, number(max_clip_slot as f64));
        }
        if all != self.song.cells {
            self.song.cell_observed.reset();
            self.song.cells = all;
            self.song.cells_generation += 1;
        }
        self.song.pattern_cells = pattern_cells;
        let live_audio: HashSet<InstanceId> = audio_cells.iter().map(|&(id, _, _)| id).collect();
        self.song.cell_slicing.retain(|id, _| live_audio.contains(id));
        self.song.audio_cells = audio_cells;
        self.song.cells_key = Some(key);
    }

    /// The pattern cells' `note-dots` ([`cell_note_floats`]), when the cell
    /// set or the pool content moved; each cell only when its notes changed.
    /// While recording, the playing cells read the live mirror every tick:
    /// recorded notes reach the pool only at the save-back (pause or stop),
    /// and the preview should grow as they are played.
    pub(super) fn sync_cell_notes(&mut self, pusher: &mut Pusher<'_>, app: &app::App) {
        let state = &app.state;
        let recording = app.ui.recording;
        let key = (
            self.song.cells_generation,
            state.transport.pattern_epoch.load(Ordering::Relaxed),
            state.pool_content_revision(),
            recording,
        );
        let all = self.song.cell_notes_key != Some(key);
        if !all && !recording {
            return;
        }
        let song = &mut self.song;
        let live_floats = |track: usize| {
            live_pattern_events(state, track).map_or_else(Vec::new, |(steps, events)| {
                cell_note_floats(&events, steps as f64)
            })
        };
        let notes: Vec<(InstanceId, Vec<f64>)> = if all {
            state.with_project_scenes(|scenes| {
                song.pattern_cells
                    .iter()
                    .map(|&(id, track, pattern, playing)| {
                        if recording && playing {
                            return (id, live_floats(track));
                        }
                        let entry = arrangement_pattern_preview(scenes, track, PatternId(pattern));
                        let floats = entry.map_or_else(Vec::new, |entry| {
                            cell_note_floats(&entry.events, entry.num_steps as f64)
                        });
                        (id, floats)
                    })
                    .collect()
            })
        } else {
            song.pattern_cells
                .iter()
                .filter(|cell| cell.3)
                .map(|&(id, track, ..)| (id, live_floats(track)))
                .collect()
        };
        if all {
            let live: HashSet<InstanceId> = notes.iter().map(|(id, _)| *id).collect();
            song.cell_notes.retain(|id, _| live.contains(id));
        }
        for (id, floats) in notes {
            if song.cell_notes.get(&id) == Some(&floats) {
                continue;
            }
            let value = list_value(floats.iter().map(|v| number(*v)));
            pusher.push(id, f::CELL_NOTE_DOTS, value);
            song.cell_notes.insert(id, floats);
        }
        song.cell_notes_key = Some(key);
    }

    /// An audio track's cells are its session clips
    /// (docs/audio-session-clips-spec.md §9): pid = clip id, active = it
    /// plays (or, stopped, Play will start it), assigned = the current scene is tied to it; banks = its row's
    /// scene's bank, or every bank for a clip in no row or a row past the
    /// last scene.
    fn push_audio_cells(
        &self,
        pusher: &mut Pusher<'_>,
        app: &app::App,
        track: usize,
        track_id: InstanceId,
        all: &mut Vec<InstanceId>,
        audio_cells: &mut Vec<(InstanceId, usize, u64)>,
    ) -> usize {
        let Some(stable) = app.audio_clip_track_id(track) else {
            return 0;
        };
        let clips = app.audio_clip_store().clips(stable);
        let playing = audio_lit_clip(app, track);
        let (slice_heads, slice_count) = app.state.audio_player_slots().board.slice_heads(track);
        let (rows, current_scene) = app.state.with_project_scenes(|scenes| {
            let rows: Vec<Option<(usize, Option<usize>)>> = clips
                .iter()
                .map(|clip| {
                    let row = clip.slot?;
                    let bank = scenes.scene_bank_containing(row).and_then(|bank| {
                        scenes.scene_banks().iter().position(|candidate| candidate.id == bank)
                    });
                    Some((row, bank))
                })
                .collect();
            (rows, scenes.scene_id(scenes.current_scene))
        });
        let wanted: Vec<u64> = clips.iter().map(|clip| clip.id.0).collect();
        let ids = pusher.reconcile_children(track_id, CELL, &wanted);
        let first = all.len();
        let mut max_slot = 0usize;
        for ((clip, row), id) in clips.iter().zip(&rows).zip(ids) {
            let Some(id) = id else { continue };
            if let Some(slot) = clip.slot {
                max_slot = max_slot.max(slot + 1);
            }
            pusher.push(id, f::CELL_TRACK, Value::Instance(track_id));
            pusher.push(id, f::CELL_PID, number(clip.id.0 as f64));
            pusher.push(id, f::CELL_ACTIVE, Value::Bool(clip.id.0 == playing));
            let slicing = slice_heads[..slice_count].iter().any(|h| h.clip == clip.id.0);
            pusher.push(id, f::CELL_SLICING, Value::Bool(slicing));
            audio_cells.push((id, track, clip.id.0));
            // Lit when the current scene plays it: tied, not by its row.
            let assigned = current_scene.is_some_and(|scene| clip.scenes.contains(&scene));
            pusher.push(id, f::CELL_ASSIGNED, Value::Bool(assigned));
            pusher.push(id, f::CELL_OVERRIDE, Value::Bool(false));
            let banks: Vec<InstanceId> = match row {
                Some((_, Some(bank))) => self.bank_ids.get(*bank).copied().flatten().into_iter().collect(),
                _ => self.bank_ids.iter().copied().flatten().collect(),
            };
            pusher.push(id, f::CELL_BANKS, instance_list(banks.into_iter()));
            pusher.push(
                id,
                f::CELL_SLOT,
                clip.slot.map_or(Value::Nil, |slot| number(slot as f64)),
            );
            pusher.push(id, f::CELL_NAME, Value::String(clip.name.clone()));
            all.push(id);
        }
        pusher.push(track_id, f::TRACK_CELLS, instance_list(all[first..].iter().copied()));
        pusher.push(track_id, f::TRACK_CLIP_PLAYING, Value::Bool(playing != 0));
        pusher.push(track_id, f::TRACK_ACTIVE_PATTERN, number(playing as f64));
        max_slot
    }

    /// The observed cell fields (`queued`, `selected`), from a list kept per
    /// observer epoch ([`ObservedList`]).
    pub(super) fn sync_cell_live(&mut self, pusher: &mut Pusher<'_>) {
        let cells = &self.song.cells;
        let observed = &mut self.song.cell_observed;
        observed.refresh(pusher.rt, &CELL_LIVE.names, || cells.clone());
        observed.push_masked(pusher, &CELL_LIVE);
    }

    /// The committed song's half: the structure, the clips' sound dots and
    /// their source content, each when its key moved (see the module docs).
    pub(super) fn sync_song_model(&mut self, pusher: &mut Pusher<'_>, app: &app::App) {
        let state = &app.state;
        let revision = state.committed_song_revision();
        let structure_due = self.song.structure.as_ref().is_none_or(|key| {
            key.revision != revision
                || key.tracks != self.track_ids
                || key.scenes != self.scene_ids
                || key.cells != self.song.cells_generation
        });
        let epoch = state.transport.pattern_epoch.load(Ordering::Relaxed);
        let content = (epoch, state.pool_content_revision());
        let sound = (
            revision,
            state.project_scenes_revision(),
            app.sound_binding_epoch,
        );
        let dots_due =
            |song: &SongState| song.dots_key != Some((sound.0, sound.1, sound.2, song.generation));
        if !structure_due && self.song.sources_key == Some(content) && !dots_due(&self.song) {
            return;
        }
        let (lanes, spans) = state.with_committed_arrangement(|arrangement| match arrangement {
            Some(arrangement) => (
                arrangement.track_lanes.clone(),
                structure_due.then(|| arrangement_scene_spans(arrangement)),
            ),
            None => (Vec::new(), Some(Vec::new())),
        });
        let mut fresh = Vec::new();
        let structure_synced = spans.is_some();
        if let Some(spans) = spans {
            fresh = self.sync_song_structure(pusher, app, &lanes, &spans);
            self.song.structure = Some(StructureKey {
                revision,
                tracks: self.track_ids.clone(),
                scenes: self.scene_ids.clone(),
                cells: self.song.cells_generation,
            });
            self.song.structure_syncs += 1;
            self.song.generation += 1;
        }
        if dots_due(&self.song) {
            self.sync_clip_dots(pusher, app, &lanes);
            self.song.dots_key = Some((sound.0, sound.1, sound.2, self.song.generation));
        }
        let content_moved = self.song.sources_key != Some(content);
        self.sync_clip_sources(pusher, app, &lanes, content, &fresh);
        if structure_synced || content_moved {
            self.sync_clip_note_dots(pusher);
        }
    }

    /// Every track's `audio-regions` (docs/audio-tracks-spec.md §8.1): maps
    /// the arrangement lane draws as waveform items, when an arrangement
    /// install, the tempo, a decoded source or the track list moved.
    pub(super) fn sync_audio_regions(&mut self, pusher: &mut Pusher<'_>, app: &app::App) {
        self.sync_edited_region(pusher, app);
        let key = (app.audio_view_key(), self.track_ids.clone());
        if self.song.audio_key.as_ref() == Some(&key) {
            return;
        }
        let views = app.audio_region_views();
        for (track, id) in self.track_ids.iter().enumerate() {
            let Some(track_id) = *id else { continue };
            let regions = views.get(track).map(Vec::as_slice).unwrap_or(&[]);
            let list = crate::values::list_value(regions.iter().map(|region| {
                crate::values::map_value([
                    ("cid", number(region.id as f64)),
                    ("start", number(region.start_beat)),
                    ("end", number(region.end_beat)),
                    ("name", text(&region.name)),
                    ("sample", text(&region.waveform_key)),
                    ("offset", number(region.offset_seconds)),
                    ("span", number(region.span_seconds)),
                    ("duration", number(region.source_seconds)),
                    ("sample-rate", number(region.sample_rate)),
                    ("gain", number(region.gain_db)),
                    ("fade-in", number(region.fade_in_seconds)),
                    ("fade-out", number(region.fade_out_seconds)),
                    ("fade-in-beats", number(region.fade_in_beats)),
                    ("fade-out-beats", number(region.fade_out_beats)),
                    ("fade-in-curve", number(region.fade_in_curve)),
                    ("fade-out-curve", number(region.fade_out_curve)),
                    // The crossfade with the region before (beats before /
                    // after this start), and where the next one's begins.
                    ("xfade-pre", region.crossfade.map_or(Value::Nil, |(pre, _)| number(pre))),
                    ("xfade-post", region.crossfade.map_or(Value::Nil, |(_, post)| number(post))),
                    ("xfade-next", region.crossfade_next_pre.map_or(Value::Nil, number)),
                    ("muted", Value::Bool(region.muted)),
                    ("loaded", Value::Bool(region.loaded)),
                    ("pitch", number(region.transpose)),
                    ("loop", Value::Bool(region.loop_seconds.is_some())),
                    ("loop-start", number(region.loop_seconds.map_or(0.0, |(start, _)| start))),
                    ("loop-end", number(region.loop_seconds.map_or(0.0, |(_, end)| end))),
                    ("reversed", Value::Bool(region.reversed)),
                    ("polarity-invert", Value::Bool(region.polarity_invert)),
                    ("channel-mode", text(region.channel_mode.name())),
                    ("warp", Value::Bool(region.warp_enabled)),
                    ("warp-mode", text(region.warp_mode.name())),
                    ("sample-bpm", number(region.sample_bpm)),
                    ("warp-anchor", number(region.warp_anchor_seconds)),
                    ("warp-markers", markers_value(region.warp_markers_seconds.iter().copied())),
                    ("warp-preserve", number(region.warp_preserve as f64)),
                    ("warp-fill", number(region.warp_fill as f64)),
                    ("warp-decay", number(region.warp_decay)),
                ])
            }));
            pusher.push(track_id, f::TRACK_AUDIO_REGIONS, list);
        }
        self.song.audio_key = Some(key);
    }

    /// The clip editor's region: its track's `edited-region` carries the
    /// source's onsets, which only the editor draws, so binding a region
    /// never republishes the lanes.
    fn sync_edited_region(&mut self, pusher: &mut Pusher<'_>, app: &app::App) {
        let edited = app.edited_audio_region();
        let onsets = edited.as_ref().map_or_else(Vec::new, |(_, _, file)| app.audio_source_onset_seconds(file));
        let key = edited.map(|(track, id, file)| {
            (self.track_ids.get(track).copied().flatten(), id.0, file, onsets.len())
        });
        if self.song.edited_region_key == key {
            return;
        }
        let before = self.song.edited_region_key.take().and_then(|key| key.0);
        let now = key.as_ref().and_then(|key| key.0);
        if let Some(track) = before.filter(|_| before != now) {
            pusher.push(track, f::TRACK_EDITED_REGION, Value::Nil);
        }
        if let (Some(track), Some(key)) = (now, &key) {
            let value = crate::values::map_value([
                ("cid", number(key.1 as f64)),
                ("onsets", crate::values::list_value(onsets.into_iter().map(number))),
            ]);
            pusher.push(track, f::TRACK_EDITED_REGION, value);
        }
        self.song.edited_region_key = key;
    }

    /// Every audio track's `audio-session` (its session clips as the Clip
    /// View edits them) when its key moved, then per tick its
    /// `session-position`: the playing clip's source second, nil when none
    /// plays.
    pub(super) fn sync_audio_session(&mut self, pusher: &mut Pusher<'_>, app: &app::App) {
        let key = audio_session_key(app, &self.track_ids);
        if self.song.audio_session_key.as_ref() != Some(&key) {
            let project_bpm = f64::from(key.2.max(1));
            for (track, id) in self.track_ids.iter().enumerate() {
                let Some(track_id) = *id else { continue };
                let value = match app.audio_clip_track_id(track) {
                    Some(stable) => {
                        let shown = app.audio_clip_shown(track).map_or(0, |id| id.0);
                        let clips = app.audio_clip_store().clips(stable).iter().map(|clip| {
                            let info = app.audio_clip_effective_info(clip);
                            let rate = info.map_or(48_000.0, |(rate, _)| f64::from(rate.max(1)));
                            let duration = info.map_or(0.0, |(_, frames)| frames as f64 / rate);
                            let seconds = |frames: u64| frames as f64 / rate;
                            let loop_end = if clip.loop_end == 0 { duration } else { seconds(clip.loop_end).min(duration) };
                            let is_shown = clip.id.0 == shown;
                            let edits_value = if is_shown {
                                crate::values::list_value(clip.edits.iter().map(|edit| {
                                    let kind = match &edit.op {
                                        sequencer::sequencer::ClipEditOp::Warp { .. } => "warp",
                                        sequencer::sequencer::ClipEditOp::Reverse { .. } => "reverse",
                                        sequencer::sequencer::ClipEditOp::Silence { .. } => "silence",
                                        sequencer::sequencer::ClipEditOp::Gain { .. } => "gain",
                                        sequencer::sequencer::ClipEditOp::Fade { .. } => "fade",
                                        sequencer::sequencer::ClipEditOp::PasteMix { .. } => "paste-mix",
                                        sequencer::sequencer::ClipEditOp::PasteOverwrite { .. } => "paste-overwrite",
                                        sequencer::sequencer::ClipEditOp::Duplicate { .. } => "duplicate",
                                    };
                                    let (s0, s1) = app.audio_clip_edit_span_seconds(clip, edit.id).unwrap_or((0.0, 0.0));
                                    let mut fields: Vec<(&str, Value)> = vec![
                                        ("id", number(edit.id as f64)),
                                        ("kind", text(kind)),
                                        ("label", text(&edit.op.summary())),
                                        ("bypassed", Value::Bool(edit.bypassed)),
                                        ("start", number(s0)),
                                        ("end", number(s1)),
                                    ];
                                    if let sequencer::sequencer::ClipEditOp::Warp { warp, .. } = &edit.op {
                                        fields.push(("warp-mode", text(warp.mode.name())));
                                        fields.push(("warp-preserve", number(f64::from(warp.preserve))));
                                        fields.push(("warp-fill", number(f64::from(warp.fill))));
                                        fields.push(("warp-decay", number(f64::from(warp.decay))));
                                        fields.push(("sample-bpm", number(warp.effective_sample_bpm(project_bpm))));
                                    }
                                    crate::values::map_value(fields)
                                }))
                            } else {
                                Value::Nil
                            };
                            let stamp_value = if is_shown {
                                app.audio_clip_stamp_view(clip).map_or(Value::Nil, |st| {
                                    let linear_gain = 10f64.powf(f64::from(st.gain_db) / 20.0);
                                    crate::values::map_value([
                                        ("start", number(st.start)),
                                        ("end", number(st.end)),
                                        ("buffer", crate::values::map_value([("registry-key", text(&st.buffer_key))])),
                                        ("gain-db", number(f64::from(st.gain_db))),
                                        ("gain", number(linear_gain)),
                                        ("gain-l", number(f64::from(st.gain_l))),
                                        ("gain-r", number(f64::from(st.gain_r))),
                                        ("pan", number(f64::from(st.pan))),
                                        ("transpose", number(f64::from(st.transpose))),
                                        ("reversed", Value::Bool(st.reversed)),
                                        ("fade-ms", number(f64::from(st.fade_ms))),
                                        ("label", text(&st.label)),
                                        ("is-lift", Value::Bool(st.is_lift)),
                                        ("cut-start", st.cut_start.map_or(Value::Nil, number)),
                                        ("cut-end", st.cut_end.map_or(Value::Nil, number)),
                                        ("overwrite", Value::Bool(st.overwrite)),
                                        ("live-preview", Value::Bool(st.live_preview)),
                                        ("trim-start", number(f64::from(st.trim_start))),
                                        ("trim-end", number(f64::from(st.trim_end))),
                                        ("in-sec", number(st.in_sec)),
                                        ("length-sec", number(st.length_sec)),
                                        ("full-dur-sec", number(st.full_dur_sec)),
                                        ("warp-mode", text(st.warp_mode.name())),
                                        ("slice-bpm", number(f64::from(st.slice_bpm))),
                                    ])
                                })
                            } else {
                                Value::Nil
                            };
                            let onsets_value = if is_shown {
                                let (onsets, rate_u32) = app.audio_clip_effective_onsets(clip).unwrap_or_default();
                                let cache_key = (clip.id.0, onsets.as_ptr() as usize, onsets.len(), rate_u32);
                                match self.song.shown_onsets_cache {
                                    Some((c_id, c_ptr, c_len, c_rate, ref cached))
                                        if (c_id, c_ptr, c_len, c_rate) == cache_key =>
                                    {
                                        cached.clone()
                                    }
                                    _ => {
                                        let rate = f64::from(rate_u32.max(1));
                                        let built = crate::values::list_value(
                                            onsets.iter().map(|&frame| number(f64::from(frame) / rate)),
                                        );
                                        self.song.shown_onsets_cache = Some((
                                            cache_key.0,
                                            cache_key.1,
                                            cache_key.2,
                                            cache_key.3,
                                            built.clone(),
                                        ));
                                        built
                                    }
                                }
                            } else {
                                Value::Nil
                            };
                            crate::values::map_value([
                                ("id", number(clip.id.0 as f64)),
                                ("track", number(track as f64)),
                                ("name", text(&clip.name)),
                                ("source", text(&clip.source)),
                                ("sample", text(&app.audio_clip_effective_waveform_key(clip))),
                                ("loaded", Value::Bool(info.is_some())),
                                ("loading", Value::Bool(app.audio_clip_source_loading(&clip.source))),
                                ("sample-rate", number(rate)),
                                ("duration", number(duration)),
                                ("start", number(seconds(clip.start_frame))),
                                ("loop-start", number(seconds(clip.loop_start))),
                                ("loop-end", number(loop_end)),
                                ("looping", Value::Bool(clip.looping)),
                                ("warp", Value::Bool(clip.warp.enabled)),
                                ("warp-mode", text(clip.warp.mode.name())),
                                ("sample-bpm", number(clip.warp.effective_sample_bpm(project_bpm))),
                                ("project-bpm", number(project_bpm)),
                                ("warp-preserve", number(f64::from(clip.warp.preserve))),
                                ("warp-fill", number(f64::from(clip.warp.fill))),
                                ("warp-decay", number(f64::from(clip.warp.decay))),
                                ("warp-anchor", number(seconds(clip.warp.anchor_frame))),
                                (
                                    "warp-markers",
                                    markers_value(clip.warp.markers.iter().map(|marker| (marker.frame / rate, marker.beat))),
                                ),
                                // Its effective onsets (seconds; empty until
                                // analysed): the Clip View's transients, so
                                // only the shown clip carries them.
                                ("onsets", onsets_value),
                                ("transpose", number(f64::from(clip.transpose))),
                                ("gain", number(f64::from(clip.gain_db))),
                                ("scene", clip.slot.map_or(Value::Nil, |row| number(row as f64))),
                                ("edits", edits_value),
                                ("edit-count", number(clip.edits.len() as f64)),
                                ("stamp", stamp_value),
                                ("has-slice-clipboard", Value::Bool(app.audio_clip_has_slice_clipboard())),
                            ])
                        });
                        crate::values::map_value([
                            ("clips", crate::values::list_value(clips)),
                            ("shown", if shown == 0 { Value::Nil } else { number(shown as f64) }),
                        ])
                    }
                    None => Value::Nil,
                };
                pusher.push(track_id, f::TRACK_AUDIO_SESSION, value);
            }
            self.song.audio_session_key = Some(key);
        }
        // The playhead: per tick, only what moved.
        let slots = app.state.audio_player_slots();
        let board = &slots.board;
        let clock = slots.clock.read();
        let transport = app.state.is_playing();
        let song_authority = app.song_playback_authority_active();
        let override_mask = app.state.arrangement_override_mask();
        let take_mask = app.state.song_take_lane_mask();
        self.song
            .session_positions
            .resize(self.track_ids.len(), None);
        self.song
            .shown_session_positions
            .resize(self.track_ids.len(), None);
        self.song
            .shown_slice_heads
            .resize(self.track_ids.len(), None);
        self.song
            .session_progress
            .resize(self.track_ids.len(), None);
        self.song.session_phases.resize(self.track_ids.len(), 0);
        for (track, id) in self.track_ids.iter().enumerate() {
            let Some(track_id) = *id else { continue };
            let is_audio = app.is_audio_track(track);
            let status = (transport && is_audio)
                .then(|| board.status(track))
                .filter(|status| status.playing_clip != 0 && status.source_rate > 0);
            let position =
                status.map(|status| status.position_frame / f64::from(status.source_rate));
            if self.song.session_positions[track] != position {
                self.song.session_positions[track] = position;
                pusher.push(track_id, f::TRACK_SESSION_POSITION, position.map_or(Value::Nil, number));
            }
            let shown = if is_audio { app.audio_clip_shown(track).map_or(0, |id| id.0) } else { 0 };
            let shown_position = if is_audio {
                status
                    .filter(|s| shown != 0 && s.playing_clip == shown)
                    .map_or(-1.0, |s| s.position_frame / f64::from(s.source_rate))
            } else {
                -1.0
            };
            if self.song.shown_session_positions[track] != Some(shown_position) {
                self.song.shown_session_positions[track] = Some(shown_position);
                pusher.push(track_id, f::TRACK_SHOWN_SESSION_POSITION, number(shown_position));
            }
            let slice_head = if is_audio && shown != 0 {
                let (heads, count) = board.slice_heads(track);
                heads[..count]
                    .iter()
                    .find(|head| head.clip == shown)
                    .map(|head| (head.position, head.start, head.end, if head.rate < 0.0 { -1.0 } else { 1.0 }))
                    .unwrap_or((-1.0, -1.0, -1.0, 1.0))
            } else {
                (-1.0, -1.0, -1.0, 1.0)
            };
            if self.song.shown_slice_heads[track] != Some(slice_head) {
                let prev = self.song.shown_slice_heads[track];
                self.song.shown_slice_heads[track] = Some(slice_head);
                if prev.map(|p| p.0) != Some(slice_head.0) {
                    pusher.push(track_id, f::TRACK_SHOWN_SLICE_POSITION, number(slice_head.0));
                }
                if prev.map(|p| p.1) != Some(slice_head.1) {
                    pusher.push(track_id, f::TRACK_SHOWN_SLICE_START, number(slice_head.1));
                }
                if prev.map(|p| p.2) != Some(slice_head.2) {
                    pusher.push(track_id, f::TRACK_SHOWN_SLICE_END, number(slice_head.2));
                }
                if prev.map(|p| p.3) != Some(slice_head.3) {
                    pusher.push(track_id, f::TRACK_SHOWN_SLICE_RATE, number(slice_head.3));
                }
            }
            let progress = if is_audio {
                status
                    .map(|status| status.progress)
                    .filter(|progress| progress.cycle_beats > 0.0)
            } else if transport {
                let latched = track < 64 && ((override_mask >> track) & 1) == 1;
                let take_lane = track < 64 && ((take_mask >> track) & 1) == 1;
                if (!song_authority || latched)
                    && !take_lane
                    && !app.state.is_scene_silenced(track)
                    && app
                        .state
                        .with_project_scenes(|scenes| scenes.effective_pattern_id(track))
                        .is_some()
                {
                    app.state.pattern.track_params.get(track).and_then(|params| {
                        // One pass of the pattern's loop (clip-edit-target
                        // spec §5.2): `[loop_start, loop_end)`.
                        let num_steps = params.get_num_steps().clamp(1, sequencer::sequencer::MAX_STEPS);
                        let (loop_start, loop_end) = sequencer::sequencer::effective_loop_window(
                            params.get_loop_start(),
                            params.get_loop_end(),
                            num_steps,
                        );
                        let loop_len = loop_end - loop_start;
                        let step_beats = params.get_timebase().step_beats(loop_len);
                        let cycle_beats = step_beats * loop_len as f64;
                        if !(cycle_beats > 0.0) {
                            return None;
                        }
                        let beats = if clock.playing && clock.block_beat.is_finite() {
                            clock.block_beat.max(0.0)
                        } else {
                            (app.state.track_step(track).saturating_sub(loop_start)) as f64 * step_beats
                        };
                        Some(sequencer::audio_track::ClipProgress {
                            looping: true,
                            cycles: beats / cycle_beats,
                            cycle_beats,
                        })
                    })
                } else {
                    None
                }
            } else {
                None
            };
            let phase = progress.map_or(0, |progress| {
                (progress.cycles.max(0.0).fract() * SESSION_PHASE_STEPS) as u16
            });
            let progress = progress.map(SessionProgress::new);
            if self.song.session_progress[track] != progress {
                let prev = self.song.session_progress[track];
                self.song.session_progress[track] = progress;
                pusher.push(
                    track_id,
                    f::TRACK_SESSION_PROGRESS,
                    progress.map_or(Value::Nil, SessionProgress::value),
                );
                let prev_beats = prev.map_or(0, |p| p.beats);
                let next_beats = progress.map_or(0, |p| p.beats);
                if prev_beats != next_beats {
                    pusher.push(
                        track_id,
                        f::TRACK_SESSION_BEATS,
                        number(f64::from(next_beats) / 64.0),
                    );
                }
                let prev_passes = prev.map_or(0, |p| p.passes);
                let next_passes = progress.map_or(0, |p| p.passes);
                if prev_passes != next_passes {
                    pusher.push(
                        track_id,
                        f::TRACK_SESSION_PASSES,
                        number(f64::from(next_passes)),
                    );
                }
                let prev_looping = prev.is_some_and(|p| p.looping);
                let next_looping = progress.is_some_and(|p| p.looping);
                if prev_looping != next_looping {
                    pusher.push(
                        track_id,
                        f::TRACK_SESSION_LOOPING,
                        Value::Bool(next_looping),
                    );
                }
            }
            if self.song.session_phases[track] != phase {
                self.song.session_phases[track] = phase;
                pusher.push(
                    track_id,
                    f::TRACK_SESSION_PHASE,
                    number(f64::from(phase) / SESSION_PHASE_STEPS),
                );
            }
        }
        // Per-clip slice activity for mixer clip launch squares (`cell.slicing`).
        for &(cell_id, track, clip_id) in &self.song.audio_cells {
            let (heads, count) = board.slice_heads(track);
            let slicing = heads[..count].iter().any(|h| h.clip == clip_id);
            if self.song.cell_slicing.get(&cell_id).copied() != Some(slicing) {
                self.song.cell_slicing.insert(cell_id, slicing);
                pusher.push(cell_id, f::CELL_SLICING, Value::Bool(slicing));
            }
        }
    }

    /// The input side of every audio track (docs/audio-tracks-spec.md §12):
    /// `project.audio-input-options` when the device list moved,
    /// `audio-input` when an input, a monitor mode, an arm or a stream's
    /// state did, then per tick the input meters and the takes being
    /// recorded.
    pub(super) fn sync_audio_inputs(&mut self, pusher: &mut Pusher<'_>, app: &app::App) {
        if !(0..app.tracks.len()).any(|track| app.is_audio_track(track)) {
            self.song.audio_input_key = None;
            return;
        }
        let devices = app.audio_input_devices();
        if self.song.audio_devices.as_ref() != Some(&devices) {
            if let Some(project) = pusher.singleton(PROJECT) {
                let options = devices.iter().flat_map(|device| {
                    let mono = (0..device.channels).map(|channel| (channel, None));
                    let pairs = (0..device.channels / 2).map(|pair| (pair * 2, Some(pair * 2 + 1)));
                    // Pairs first: a stereo interface's 1/2 is the usual pick.
                    pairs.chain(mono).map(|(left, right)| {
                        crate::values::map_value([
                            ("label", text(&sequencer::audio_input::input_label(&device.name, left, right))),
                            ("device", text(&device.name)),
                            ("left", number(left)),
                            ("right", right.map_or(Value::Nil, number)),
                        ])
                    })
                });
                pusher.push(project, f::PROJECT_AUDIO_INPUT_OPTIONS, crate::values::list_value(options));
            }
            self.song.audio_devices = Some(devices);
        }
        let key = (app.audio_input_view_key(), app.graph.record_armed.clone(), self.track_ids.clone());
        if self.song.audio_input_key.as_ref() != Some(&key) {
            let views = app.audio_input_views();
            for (track, id) in self.track_ids.iter().enumerate() {
                let Some(track_id) = *id else { continue };
                let value = match views.get(track).cloned().flatten() {
                    Some(view) => crate::values::map_value([
                        ("device", view.input.as_ref().map_or(Value::Nil, |input| text(&input.device))),
                        ("label", view.input.as_ref().map_or(Value::Nil, |input| text(&input.label()))),
                        ("monitor", view.input.as_ref().map_or(Value::Nil, |input| text(input.monitor.name()))),
                        ("status", text(&view.status)),
                        ("monitoring", Value::Bool(view.monitoring)),
                    ]),
                    None => Value::Nil,
                };
                pusher.push(track_id, f::TRACK_AUDIO_INPUT, value);
            }
            self.song.audio_input_key = Some(key);
        }
        // Meters: the level since the last tick, falling when it drops.
        self.song.input_peaks.resize(self.track_ids.len(), 0.0);
        for (track, id) in self.track_ids.iter().enumerate() {
            let Some(track_id) = *id else { continue };
            let shown = self.song.input_peaks[track];
            let level = app.audio_input_peak(track).unwrap_or(0.0).min(1.0).max(shown * 0.82);
            let level = if level < 0.001 { 0.0 } else { level };
            if level != shown {
                self.song.input_peaks[track] = level;
                pusher.push(track_id, f::TRACK_INPUT_PEAK, number(level));
            }
        }
        // Takes being recorded grow every tick.
        let recording = app.audio_recording_views();
        for track in std::mem::take(&mut self.song.recording_tracks) {
            if !recording.iter().any(|view| view.track == track) {
                if let Some(track_id) = self.track_ids.get(track).copied().flatten() {
                    pusher.push(track_id, f::TRACK_AUDIO_RECORDING, Value::Nil);
                }
            }
        }
        for view in recording {
            let Some(track_id) = self.track_ids.get(view.track).copied().flatten() else { continue };
            let span = crate::values::map_value([
                ("start", number(view.start_beat)),
                ("end", number(view.end_beat)),
                ("sample", text(&view.waveform_key)),
                ("span", number(view.seconds)),
            ]);
            pusher.push(track_id, f::TRACK_AUDIO_RECORDING, span);
            self.song.recording_tracks.push(view.track);
        }
    }

    /// `song.pushes` (eseq-vum0): the push lane's regions as maps the
    /// arrangement draws as curve items, when an arrangement install moved
    /// the committed song revision. Then `song.pending-pushes`: the pushes
    /// the capture take has recorded so far, in the same shape without a
    /// `:cid`, so the lane fills in while the take records.
    pub(super) fn sync_push_lane(&mut self, pusher: &mut Pusher<'_>, app: &app::App) {
        let Some(song) = pusher.singleton(SONG) else {
            return;
        };
        let revision = app.state.committed_song_revision();
        if self.song.pushes_key != Some(revision) {
            let list = app.state.with_committed_arrangement(|arrangement| {
                let lane = arrangement.map_or(&[][..], |arrangement| arrangement.push_lane.as_slice());
                crate::values::list_value(lane.iter().map(|region| {
                    push_region_value(
                        Some(region.id),
                        region.start_beat,
                        region.end_beat,
                        region.target_scene,
                        &region.points,
                    )
                }))
            });
            pusher.push(song, f::SONG_PUSHES, list);
            self.song.pushes_key = Some(revision);
        }
        self.sync_pending_pushes(pusher, app, song);
    }

    /// `song.pending-pushes` (eseq-vum0.5). Rebuilt when the take records a
    /// push step, and while a push is held, when the record head (floored
    /// to a 16th) moves, since the held push grows to it.
    fn sync_pending_pushes(&mut self, pusher: &mut Pusher<'_>, app: &app::App, song: InstanceId) {
        let Some((revision, pushes)) = app.pending_scene_pushes() else {
            self.song.pending_released.clear();
            if self.song.pending_pushes_key != Some(None) {
                pusher.push(song, f::SONG_PENDING_PUSHES, crate::values::list_value(std::iter::empty()));
                self.song.pending_pushes_key = Some(None);
            }
            return;
        };
        let held = pushes.last().is_some_and(|push| push.end_beat.is_none());
        let head = held.then(|| quantized_pending_head(app).unwrap_or(0.0));
        let key = Some((revision, head.map(f64::to_bits)));
        if self.song.pending_pushes_key == Some(key) {
            return;
        }
        let pending_value = |push: &app::song_capture::CapturedPush| {
            let first = push.points.first()?;
            let last = push.points.last()?;
            let end = push.end_beat.unwrap_or_else(|| last.beat.max(head.unwrap_or(0.0)));
            let points = push.region_curve(first.beat, end - first.beat, PENDING_PUSH_THIN_TOLERANCE);
            Some(push_region_value(None, first.beat, end, push.target_scene, &points))
        };
        // Released pushes are immutable: build each once per take (a new
        // take starts with fewer pushes than were cached).
        let released = &pushes[..pushes.len() - usize::from(held)];
        let cache = &mut self.song.pending_released;
        if cache.len() > released.len() {
            cache.clear();
        }
        let built = cache.len();
        cache.extend(released[built..].iter().map(|push| pending_value(push).unwrap_or(Value::Nil)));
        let open = held.then(|| pushes.last().and_then(pending_value)).flatten();
        let list = crate::values::list_value(
            cache.iter().filter(|value| !matches!(value, Value::Nil)).cloned().chain(open),
        );
        pusher.push(song, f::SONG_PENDING_PUSHES, list);
        self.song.pending_pushes_key = Some(key);
    }

    /// The song's `exists`, `end`, `loop` and `spans`, and every track's
    /// clips with their structural fields. Returns the rows whose (track,
    /// source) is new: a new instance, or a moved or re-sourced clip.
    fn sync_song_structure(
        &mut self,
        pusher: &mut Pusher<'_>,
        app: &app::App,
        lanes: &[Vec<ArrClip>],
        spans: &[SceneSpan],
    ) -> Vec<usize> {
        if let Some(song) = pusher.singleton(SONG) {
            let (exists, end, looping, (loop_start, loop_end)) =
                app.state.with_committed_song(|committed| {
                    (
                        committed.is_some(),
                        committed.map_or(0.0, |song| song.end_beat),
                        committed.is_some_and(|song| song.loop_enabled),
                        committed.map_or(sequencer::sequencer::DEFAULT_LOOP_RANGE, |song| song.loop_window()),
                    )
                });
            pusher.push(song, f::SONG_EXISTS, Value::Bool(exists));
            pusher.push(song, f::SONG_END, number(end));
            pusher.push(song, f::SONG_LOOP, Value::Bool(looping));
            pusher.push(song, f::SONG_LOOP_START, number(loop_start));
            pusher.push(song, f::SONG_LOOP_END, number(loop_end));
            let spans = self.sync_spans(pusher, spans);
            pusher.push(song, f::SONG_SPANS, instance_list(spans));
        }
        let before: HashMap<InstanceId, (InstanceId, ClipSource)> = self
            .song
            .clips
            .iter()
            .map(|row| (row.id, (row.track_id, row.source)))
            .collect();
        let mut rows = Vec::new();
        let mut fresh = Vec::new();
        for (track, id) in self.track_ids.iter().enumerate() {
            let Some(track_id) = *id else { continue };
            let clips = lanes.get(track).map_or(&[][..], Vec::as_slice);
            let wanted: Vec<u64> = clips.iter().map(|clip| clip.id.0).collect();
            let ids = pusher.reconcile_children(track_id, CLIP, &wanted);
            let first = rows.len();
            for (clip, id) in clips.iter().zip(ids) {
                let Some(id) = id else { continue };
                pusher.push(id, f::CLIP_TRACK, Value::Instance(track_id));
                pusher.push(id, f::CLIP_CID, number(clip.id.0 as f64));
                pusher.push(id, f::CLIP_START, number(clip.start_beat));
                pusher.push(id, f::CLIP_END, number(clip.end_beat));
                let cell = clip
                    .pattern_id
                    .and_then(|pattern| pusher.rt.keyed_instance(CELL, &[track_id, pattern]));
                pusher.push(id, f::CLIP_CELL, instance_or_nil(cell));
                let take = clip.take_id.map_or(-1.0, |take| take as f64);
                pusher.push(id, f::CLIP_TAKE, number(take));
                pusher.push(id, f::CLIP_OFFSET, number(clip.offset_steps));
                let source = ClipSource::of(clip);
                if before.get(&id) != Some(&(track_id, source)) {
                    fresh.push(rows.len());
                }
                let cid = clip.id.0;
                rows.push(ClipRow {
                    id,
                    track,
                    track_id,
                    cid,
                    source,
                    span: [clip.start_beat, clip.end_beat, clip.offset_steps],
                });
            }
            let list = instance_list(rows[first..].iter().map(|row| row.id));
            pusher.push(track_id, f::TRACK_CLIPS, list);
        }
        self.song.clips = rows;
        fresh
    }

    /// The scene span instances, [`positional`] (a shorter lane drops the
    /// tail and a hot reload's dropped instances are re-registered), their
    /// fields pushed. Returns them in order.
    fn sync_spans(&mut self, pusher: &mut Pusher<'_>, spans: &[SceneSpan]) -> Vec<InstanceId> {
        let ids = positional(pusher, SCENE_SPAN, &mut self.song.spans, spans.len());
        let mut list = Vec::with_capacity(spans.len());
        for (index, (span, id)) in spans.iter().zip(ids).enumerate() {
            let Some(id) = id else { continue };
            pusher.push(id, f::SCENE_SPAN_INDEX, number(index as f64));
            let scene = self.scene_ids.get(span.scene).copied().flatten();
            pusher.push(id, f::SCENE_SPAN_SCENE, instance_or_nil(scene));
            pusher.push(id, f::SCENE_SPAN_START, number(span.start_beat));
            pusher.push(id, f::SCENE_SPAN_END, number(span.end_beat));
            list.push(id);
        }
        list
    }

    /// Each clip's sound dot (`dot`, `dot-color`; the timeline's gray for a
    /// patch without a palette color), from `App::song_clip_sounds_in`
    /// over the lanes in hand.
    fn sync_clip_dots(&mut self, pusher: &mut Pusher<'_>, app: &app::App, lanes: &[Vec<ArrClip>]) {
        if self.song.clips.is_empty() {
            return;
        }
        let sounds: HashMap<u64, (bool, Option<u8>)> = app
            .song_clip_sounds_in(lanes)
            .into_iter()
            .flatten()
            .map(|(clip, dot, color)| (clip, (dot, color)))
            .collect();
        let gray = eseqlisp::widget_render::timeline::SOUND_DOT_GRAY;
        for row in &self.song.clips {
            let (dot, color) = sounds.get(&row.cid).copied().unwrap_or((false, None));
            let rgb = sound_palette_rgb(color).map_or([gray.r, gray.g, gray.b], |(_, rgb)| rgb);
            pusher.push(row.id, f::CLIP_DOT, Value::Bool(dot));
            pusher.push(row.id, f::CLIP_DOT_COLOR, rgb3(rgb));
        }
    }

    /// Each clip's source content (`num-steps`, `length`, `events`): every
    /// row when the content key moved (the cache is cleared), else the
    /// `fresh` rows only. Values come from the cache, or from the previews
    /// (`collect_lane_pattern_events`)
    /// of the lanes holding a missing source, each source built once.
    fn sync_clip_sources(
        &mut self,
        pusher: &mut Pusher<'_>,
        app: &app::App,
        lanes: &[Vec<ArrClip>],
        content: (u64, u64),
        fresh: &[usize],
    ) {
        let song = &mut self.song;
        let all = song.sources_key != Some(content);
        if all {
            song.sources.clear();
            song.take_dots.clear();
            song.sources_key = Some(content);
        } else if !fresh.is_empty() {
            // Drop the sources no clip plays any more.
            let live: HashSet<(InstanceId, ClipSource)> = song
                .clips
                .iter()
                .map(|row| (row.track_id, row.source))
                .collect();
            song.sources.retain(|key, _| live.contains(key));
        }
        let rows: Vec<ClipRow> = if all {
            song.clips.clone()
        } else {
            fresh.iter().map(|&row| song.clips[row]).collect()
        };
        let missing: Vec<&ClipRow> = rows
            .iter()
            .filter(|row| !song.sources.contains_key(&(row.track_id, row.source)))
            .collect();
        if !missing.is_empty() {
            let mut needed = vec![Vec::new(); lanes.len()];
            for row in &missing {
                if needed[row.track].is_empty() {
                    needed[row.track].clone_from(&lanes[row.track]);
                }
            }
            let previews = app
                .state
                .with_project_scenes(|scenes| collect_lane_pattern_events(&needed, scenes));
            for row in missing {
                let mut entries = previews.get(row.track).into_iter().flatten();
                let entry = entries.find(|entry| row.source.previews(entry));
                song.sources
                    .insert((row.track_id, row.source), SourceContent::of(entry));
            }
        }
        for row in &rows {
            let source = &song.sources[&(row.track_id, row.source)];
            pusher.push(row.id, f::CLIP_NUM_STEPS, number(source.num_steps));
            pusher.push(row.id, f::CLIP_LENGTH, number(source.length));
            pusher.push(row.id, f::CLIP_EVENTS, source.events.clone());
        }
    }

    /// Every clip's `note-dots` ([`clip_note_dots`]): a pattern clip's
    /// source cycle, a take clip's window, flattened again only when the
    /// clip's span or its take's content moved.
    fn sync_clip_note_dots(&mut self, pusher: &mut Pusher<'_>) {
        let song = &mut self.song;
        let live: HashSet<InstanceId> = song.clips.iter().map(|row| row.id).collect();
        song.take_dots.retain(|id, _| live.contains(id));
        for row in &song.clips {
            let source = &song.sources[&(row.track_id, row.source)];
            let dots = match row.source {
                ClipSource::Pattern(_) => source.cycle_dots.clone(),
                ClipSource::Take(_) => {
                    let window = row.span.map(f64::to_bits);
                    match song.take_dots.get(&row.id) {
                        Some((kept, dots)) if *kept == window => dots.clone(),
                        _ => {
                            let dots = clip_note_dots(
                                true,
                                row.span,
                                source.num_steps,
                                source.length,
                                &source.notes,
                            );
                            song.take_dots.insert(row.id, (window, dots.clone()));
                            dots
                        }
                    }
                }
            };
            pusher.push(row.id, f::CLIP_NOTE_DOTS, dots);
        }
    }

    /// The song fields the `App` holds without a counter (mode, recording
    /// kind, cursor, edit error, capture state, region, bound clip),
    /// compared every tick with what was last pushed; all re-pushed when the
    /// song or region singleton is a new instance (a project load or schema
    /// reload).
    pub(super) fn sync_song_pushed(&mut self, pusher: &mut Pusher<'_>, app: &app::App) {
        let Some(song) = pusher.singleton(SONG) else {
            return;
        };
        let region_id = pusher.singleton(REGION);
        let pushed = &mut self.song.pushed;
        if pushed.singletons != Some((song, region_id)) {
            *pushed = SongPushed {
                singletons: Some((song, region_id)),
                ..SongPushed::default()
            };
        }
        let mode = app.song_transport_mode.binding_str();
        if pushed.mode != Some(mode) {
            pusher.push(song, f::SONG_MODE, text(mode));
            pushed.mode = Some(mode);
        }
        let kind = song_recording_kind_label(app.recording_kind);
        if pushed.recording_kind != Some(kind) {
            pusher.push(song, f::SONG_RECORDING_KIND, text(kind));
            pushed.recording_kind = Some(kind);
        }
        let cursor = app.arrangement_cursor_beat;
        if pushed.cursor != Some(cursor) {
            pusher.push(song, f::SONG_CURSOR, number(cursor));
            pushed.cursor = Some(cursor);
        }
        let error = app.song_edit_error.as_deref();
        if pushed.edit_error.as_ref().map(Option::as_deref) != Some(error) {
            pusher.push(song, f::SONG_EDIT_ERROR, text(error.unwrap_or_default()));
            pushed.edit_error = Some(app.song_edit_error.clone());
        }
        let failed = app.song_capture_failed;
        let capture_error = app.song_capture_error.as_deref();
        let capture = pushed.capture.as_ref();
        if capture.map(|(failed, error)| (*failed, error.as_deref()))
            != Some((failed, capture_error))
        {
            pusher.push(song, f::SONG_CAPTURE_FAILED, Value::Bool(failed));
            let message = text(capture_error.unwrap_or_default());
            pusher.push(song, f::SONG_CAPTURE_ERROR, message);
            pushed.capture = Some((failed, app.song_capture_error.clone()));
        }
        // Under the groups generation too: which rack rows it covers moves
        // with rack membership.
        // And under the display order: the rows between the ends follow it.
        let region_key = (app.song_region_selection, self.song.generation, self.groups_generation);
        // Compared borrowed: this runs every tick, the order rarely changes.
        let region_stale = pushed.region.as_ref().is_none_or(|(sel, song_gen, groups_gen, order)| {
            (*sel, *song_gen, *groups_gen) != region_key || *order != app.track_order
        });
        if region_stale {
            let region = (region_key.0, region_key.1, region_key.2, app.track_order.clone());
            if let Some(id) = region_id {
                // Cleared, the singleton reads as no tracks over 0..0.
                let (tracks, racks, start, end, scene_lane) = match region.0 {
                    Some(region) => {
                        let tracks = app.region_covered_tracks(&region).into_iter()
                            .filter_map(|track| self.track_ids.get(track).copied());
                        let racks = app.region_racks(&region).into_iter();
                        let racks = racks.filter_map(|gid| self.groups.get(&gid).copied());
                        (
                            instance_list(tracks.flatten()),
                            instance_list(racks),
                            region.start_beat,
                            region.end_beat,
                            region.scene_lane,
                        )
                    }
                    None => (instance_list(Vec::new()), instance_list(Vec::new()), 0.0, 0.0, false),
                };
                pusher.push(id, f::REGION_TRACKS, tracks);
                pusher.push(id, f::REGION_RACKS, racks);
                pusher.push(id, f::REGION_START, number(start));
                pusher.push(id, f::REGION_END, number(end));
                pusher.push(id, f::REGION_SCENE_LANE, Value::Bool(scene_lane));
            }
            let selected = region_id.filter(|_| region.0.is_some());
            pusher.push(song, f::SONG_REGION, instance_or_nil(selected));
            pushed.region = Some(region);
        }
        // The bound clip: one keyed lookup, compared with the cell.
        let bound = app.song_clip_selection.and_then(|selection| {
            let track = self.track_ids.get(selection.track).copied().flatten()?;
            pusher
                .rt
                .keyed_instance(CLIP, &[track, selection.clip_id.0])
        });
        pusher.push(song, f::SONG_BOUND_CLIP, instance_or_nil(bound));
        // A rack member's pattern bound from its rack lane
        // (`select_rack_member_pattern`) names a rack-lane clip, which no
        // `clip` instance stands for: published as the member item's id.
        let rack_item = app
            .song_clip_selection
            .filter(|_| bound.is_none())
            .filter(|selection| {
                app.state.with_committed_arrangement(|arrangement| {
                    arrangement.is_some_and(|arrangement| {
                        arrangement.find_rack_clip(selection.clip_id).is_some()
                    })
                })
            })
            .map(|selection| format!("rack-{}-{}", selection.clip_id.0, selection.track));
        pusher.push(song, f::SONG_BOUND_RACK_ITEM, text(rack_item.as_deref().unwrap_or_default()));
    }

    /// Every group's `arr-clips` (docs/arrangement-rack-lanes-spec.md §6): its
    /// rack lane's clips as [`rack_span_value`] dicts, re-derived only when
    /// [`RackLanesKey`] moved. Empty for a group with no lane.
    pub(super) fn sync_rack_lanes(&mut self, pusher: &mut Pusher<'_>, app: &app::App) {
        let state = &app.state;
        let key = RackLanesKey {
            song: state.committed_song_revision(),
            scenes: state.project_scenes_revision(),
            pattern_epoch: state.transport.pattern_epoch.load(Ordering::Relaxed),
            pool_content: state.pool_content_revision(),
            groups: self.groups_generation,
        };
        if self.song.rack_lanes_key == Some(key) {
            return;
        }
        let mut values: HashMap<u64, Value> = state.with_committed_arrangement(|arrangement| {
            let Some(arrangement) = arrangement else {
                return HashMap::new();
            };
            state.with_project_scenes(|scenes| {
                let mut summaries = RackSummaries::default();
                arrangement
                    .rack_lanes
                    .iter()
                    .map(|(group_id, lane)| {
                        let clips = lane.iter().map(|clip| {
                            let summary = summaries.get(scenes, *group_id, Some(clip.rack_clip));
                            rack_span_value(
                                summary,
                                Some(clip.id),
                                clip.start_beat,
                                Some(clip.end_beat),
                                clip.anchor_beat,
                                Some(clip.rack_clip),
                            )
                        });
                        (*group_id, list_value(clips.collect::<Vec<_>>()))
                    })
                    .collect()
            })
        });
        for group in &app.groups {
            let Some(id) = self.groups.get(&group.id).copied() else {
                continue;
            };
            let value = values
                .remove(&group.id)
                .unwrap_or_else(|| list_value(Vec::<Value>::new()));
            pusher.push(id, f::GROUP_ARR_CLIPS, value);
        }
        self.song.rack_lanes_key = Some(key);
    }

    /// Every group's `pending-arr-clips`: the rack-lane clips the running
    /// capture would write (`content.rack_events`), in time order, with a
    /// launch that repeats the rack's clip merged into the one before, as
    /// the stop-commit merges it. A launch that leaves the rack silent
    /// stays (its `rack-clip` nil) to end the span before it; the view
    /// draws nothing for it. Empty for every group when `content` is `None`
    /// (no capture).
    pub(super) fn push_pending_rack_lanes(
        &self,
        pusher: &mut Pusher<'_>,
        app: &app::App,
        content: Option<&PendingContent>,
    ) {
        let mut values: HashMap<u64, Vec<Value>> = HashMap::new();
        if let Some(content) = content.filter(|content| !content.rack_events.is_empty()) {
            app.state.with_project_scenes(|scenes| {
                let mut summaries = RackSummaries::default();
                let mut last: HashMap<u64, Option<u64>> = HashMap::new();
                for (start, group_id, rack_clip) in &content.rack_events {
                    if last.insert(*group_id, *rack_clip) == Some(*rack_clip) {
                        continue;
                    }
                    let summary = summaries.get(scenes, *group_id, *rack_clip);
                    values.entry(*group_id).or_default().push(rack_span_value(
                        summary,
                        None,
                        *start,
                        None,
                        // As committed: launched lanes play from song beat zero.
                        0.0,
                        *rack_clip,
                    ));
                }
            });
        }
        for (group_id, id) in &self.groups {
            let value = values.remove(group_id).unwrap_or_default();
            pusher.push(*id, f::GROUP_PENDING_ARR_CLIPS, list_value(value));
        }
    }

    /// `track.governed` (`song_take_lane_states`) and `track.held`, re-derived only when
    /// its inputs moved.
    pub(super) fn sync_governed(&mut self, pusher: &mut Pusher<'_>, app: &app::App) {
        let key = GovernKey {
            authority: app.song_playback_authority_active(),
            row: app.song_mirrored_row,
            latch: app.state.song_manual_latch_mask(),
            held: app.arrangement_hold_mask(),
            song: app
                .active_runtime_song
                .as_ref()
                .map_or(0, |song| Arc::as_ptr(song) as usize),
            generation: self.song.generation,
        };
        if self.song.governed == Some(key) {
            return;
        }
        let states = song_take_lane_states(app);
        for (track, id) in self.track_ids.iter().enumerate() {
            if let Some(id) = *id {
                let state = states.get(track).copied().unwrap_or(0);
                pusher.push(id, f::TRACK_GOVERNED, number(state));
                pusher.push(id, f::TRACK_HELD, Value::Bool(track < 64 && key.held >> track & 1 == 1));
            }
        }
        self.song.governed = Some(key);
    }
}

/// The global half of the overriding sync: (some track or the scene is off
/// the timeline, Play would launch the scene).
type OverrideKey = (bool, bool);

impl HostKinds {
    /// `track.overriding`, `song.overriding` and `song.play-launches`: read
    /// each tick, pushed when they moved.
    pub(super) fn sync_overriding(&mut self, pusher: &mut Pusher<'_>, app: &app::App) {
        let tracks = app.arrangement_overrides();
        let any = tracks.iter().any(|&id| id != 0) || app.state.song_scene_latch()
            || app.any_automation_overridden();
        let next = (self.song.generation, (any, app.play_would_launch_scene()), tracks);
        if self.song.overriding.as_ref() == Some(&next) {
            return;
        }
        for (id, &playing) in self.track_ids.iter().zip(&next.2) {
            if let Some(id) = *id {
                pusher.push(id, f::TRACK_OVERRIDING, number(playing as f64));
            }
        }
        if let Some(song) = pusher.singleton(SONG) {
            pusher.push(song, f::SONG_OVERRIDING, Value::Bool(next.1 .0));
            pusher.push(song, f::SONG_PLAY_LAUNCHES, Value::Bool(next.1 .1));
        }
        self.song.overriding = Some(next);
    }
}

/// Warp markers as Lisp `((seconds beat) ...)`: the Clip View's ruler and
/// transport fields read them.
fn markers_value(markers: impl Iterator<Item = (f64, f64)>) -> Value {
    crate::values::list_value(
        markers.map(|(seconds, beat)| crate::values::list_value([number(seconds), number(beat)])),
    )
}
