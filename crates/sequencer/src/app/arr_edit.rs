//! Arrangement editing primitives (docs/arrangement-lane-model-spec.md 8).
//!
//! The closed primitive set every arrangement edit reduces to: clip ops on a
//! track lane, scene-event ops on the scene lane, and the whole-arrangement
//! ops. Every primitive is guarded by `require_song_edit_unlocked`, commits
//! exactly one `ArrangementStructurePatch`, and ends with validate →
//! recompile → install (`SequencerState::set_committed_arrangement`, which
//! keeps the compiled song and `song_revision` in lockstep). A failed
//! primitive changes nothing and creates no history entry.
//!
//! Existing clip edits occlude overlaps (spec 14): every op that moves or grows
//! a clip first calls `occlude_span`, so the incoming clip always wins and
//! non-overlap stays an invariant the ops maintain. The explicit pattern
//! placement gesture instead requires an empty span, preserving existing clips.

use crate::sequencer::{
    arrangement_scene_spans, insert_clip_sorted, insert_rack_clip_sorted, lower_rows_to_arrangement,
    occlude_rack_span, occlude_span, pattern_play_step, restamp_changed_scene_spans,
    restamped_clip, stamp_scene_clips, ArrClip, ClipId, LaneSpan,
    LaneSource, ProjectArrangement, ProjectScenes, ProjectSongRow, RackArrClip, RackClipId,
    SongCompileContext, SongRowId,
};

use super::edit::finish_active_gesture;
use super::history::{ArrangementStructurePatch, EditPatch, SceneStructurePatch};
use super::song_edit::SongRowSpec;
use super::App;

/// Refusal for `arr_clip_create` with no source. Silence is the absence of a
/// clip (spec 6.1/6.2), so "create a silent clip" asks for nothing at all;
/// the ops that *can* mean something with an empty source (set-source, the
/// clip-create host command) delete or clear instead of erroring.
pub const EMPTY_CLIP_ERROR: &str =
    "A clip must have a source: silence is an empty stretch of lane, not an empty clip — \
     use delete to silence a span";

/// What a script's drag has set so far (`App::arr_script_drag`): per clip
/// id its start and end, and the song end. Ordered by clip id, the order
/// every frame applies them in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ArrangementDragTargets {
    pub clips: std::collections::BTreeMap<u64, ClipDragTarget>,
    pub end: Option<f64>,
}

/// One clip's targets in an [`ArrangementDragTargets`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClipDragTarget {
    pub start: Option<f64>,
    pub end: Option<f64>,
}

/// Reject a beat that cannot address anything on the timeline.
fn finite_beat(name: &str, beat: f64) -> Result<f64, String> {
    if !beat.is_finite() || beat < 0.0 {
        return Err(format!(
            "{name} must be a finite, non-negative beat (got {beat})"
        ));
    }
    Ok(beat)
}

/// The next bar boundary strictly after `beat` — what a scene event landing
/// at or past the arrangement end auto-extends `end_beat` to
/// (empty-arrangement spec 5.6/5.7). Strictly after, because the end must be
/// greater than the last scene event's start.
fn next_bar_end(beat: f64) -> f64 {
    (beat / 4.0).floor() * 4.0 + 4.0
}

impl App {
    /// The arrangement being edited. The arrangement conceptually always
    /// exists (empty-arrangement spec 4.3); a project whose committed slot is
    /// still unset edits the empty one, which the commit tail then installs.
    pub(crate) fn require_arrangement(&self) -> Result<ProjectArrangement, String> {
        self.state
            .reconcile_committed_arrangement_track_lanes()?;
        Ok(self
            .state
            .committed_arrangement()
            .unwrap_or_else(|| self.empty_arrangement()))
    }

    /// The empty arrangement shaped for this project's track topology.
    pub(crate) fn empty_arrangement(&self) -> ProjectArrangement {
        ProjectArrangement::empty(
            self.state
                .with_project_scenes(|scenes| scenes.track_pools.len()),
        )
    }

    /// Locate a clip by id, or report it missing (a stale gesture must never
    /// silently edit a different clip).
    fn locate_clip(
        arrangement: &ProjectArrangement,
        clip_id: ClipId,
    ) -> Result<(usize, ArrClip), String> {
        arrangement
            .find_clip(clip_id)
            .map(|(track, clip)| (track, *clip))
            .ok_or_else(|| format!("Arrangement clip id {} does not exist", clip_id.0))
    }

    /// Remove `clip_id` from its lane, returning the clip. Callers that move
    /// or resize take the clip out first so `occlude_span` cannot truncate the
    /// very clip being edited.
    fn take_clip(arrangement: &mut ProjectArrangement, track: usize, clip_id: ClipId) -> ArrClip {
        let lane = &mut arrangement.track_lanes[track];
        let index = lane
            .iter()
            .position(|clip| clip.id == clip_id)
            .expect("caller located the clip first");
        lane.remove(index)
    }

    /// The last beat a take clip can still play (takes spec 6.1: takes never
    /// wrap, so any span past that is silence). `None` for pattern/empty
    /// clips and for takes with no step mapping.
    fn take_clip_playable_end(&self, track: usize, clip: &ArrClip) -> Option<f64> {
        self.state
            .with_project_scenes(|scenes| Self::take_playable_end_in(scenes, track, clip))
    }

    /// `take_clip_playable_end` against borrowed `scenes`.
    fn take_playable_end_in(scenes: &ProjectScenes, track: usize, clip: &ArrClip) -> Option<f64> {
        let take_id = clip.take_id?;
        let (steps_per_beat, total_len) =
            crate::sequencer::SongCompileContext::song_track_take_step_mapping(
                scenes, track, take_id,
            )?;
        (steps_per_beat > 0.0)
            .then(|| clip.start_beat + (total_len - clip.offset_steps).max(0.0) / steps_per_beat)
    }

    /// Run `edit` against a clone of the committed arrangement inside the
    /// project's live scene context, then install and commit it as one entry.
    pub(super) fn edit_arrangement(
        &mut self,
        label: &'static str,
        edit: impl FnOnce(&mut ProjectArrangement, &ProjectScenes) -> Result<(), String>,
    ) -> Result<(), String> {
        self.require_song_edit_unlocked()?;
        let before = self.require_arrangement()?;
        let mut after = before.clone();
        // Borrow the live scenes for the edit instead of cloning the whole
        // project pattern store: the clone was ~11 ms on a realistic project
        // and ran on every single-clip primitive.
        self.state
            .with_project_scenes(|scenes| edit(&mut after, scenes))?;
        if after == before {
            // Exact no-op: no install, no history entry.
            return Ok(());
        }
        self.commit_arrangement_edit(label, Some(before), Some(after))
    }

    /// `edit_arrangement`, but continuous (clip-edit-target spec 6): frames
    /// sharing `merge_key` coalesce into ONE staged undo entry whose `before`
    /// is the arrangement at the FIRST frame, sealed like any device-knob
    /// gesture. A drag that returns to its start discards the entry.
    fn edit_arrangement_coalesced(
        &mut self,
        label: &'static str,
        merge_key: crate::app::history::MergeKey,
        edit: impl FnOnce(&mut ProjectArrangement, &ProjectScenes) -> Result<(), String>,
    ) -> Result<(), String> {
        self.edit_arrangement_staged(label, merge_key, false, edit)
    }

    /// `edit_arrangement` with an optional coalescing merge key: the
    /// one-shot and continuous variants of the `_impl` primitives.
    pub(super) fn edit_arrangement_keyed(
        &mut self,
        label: &'static str,
        merge_key: Option<crate::app::history::MergeKey>,
        edit: impl FnOnce(&mut ProjectArrangement, &ProjectScenes) -> Result<(), String>,
    ) -> Result<(), String> {
        match merge_key {
            Some(merge_key) => self.edit_arrangement_coalesced(label, merge_key, edit),
            None => self.edit_arrangement(label, edit),
        }
    }

    /// `edit_arrangement_coalesced`'s body. `from_gesture_start` runs `edit`
    /// against the arrangement as the gesture found it rather than the
    /// current one (`arr_script_drag` rebuilds every frame from there).
    fn edit_arrangement_staged(
        &mut self,
        label: &'static str,
        merge_key: crate::app::history::MergeKey,
        from_gesture_start: bool,
        edit: impl FnOnce(&mut ProjectArrangement, &ProjectScenes) -> Result<(), String>,
    ) -> Result<(), String> {
        self.require_song_edit_unlocked()?;
        if self
            .history
            .active_gesture()
            .map(|gesture| &gesture.merge_key)
            != Some(&merge_key)
        {
            finish_active_gesture(self);
        }
        let current = self.require_arrangement()?;
        let gesture_before = self
            .history
            .active_gesture_patch(&merge_key)
            .and_then(|patch| match patch {
                EditPatch::Arrangement(patch) => patch.before.clone(),
                _ => None,
            });
        let mut after = match &gesture_before {
            Some(before) if from_gesture_start => before.clone(),
            _ => current.clone(),
        };
        self.state
            .with_project_scenes(|scenes| edit(&mut after, scenes))?;
        if after == current {
            return Ok(());
        }
        let gesture_before = gesture_before.unwrap_or(current);
        self.state.set_committed_arrangement(Some(after.clone()))?;
        if gesture_before == after {
            self.history.discard_active_gesture_entry(&merge_key);
        } else {
            let patch = ArrangementStructurePatch {
                before: Some(gesture_before),
                after: Some(after),
            };
            let retained_bytes = patch.retained_bytes();
            crate::app::edit::ensure_coalescing_gesture(self, &merge_key);
            self.history.stage_active_gesture(
                label,
                &merge_key,
                EditPatch::Arrangement(patch),
                retained_bytes,
            );
        }
        self.rebuild_active_song_after_arrangement_edit();
        Ok(())
    }

    // --- clip ops (spec 8) ----------------------------------------------

    /// Place a linked pattern cycle without replacing existing arrangement
    /// material. The pattern is resolved again at commit, so a stale UI
    /// preview cannot insert a deleted source or an obsolete cycle length.
    pub fn arr_pattern_place(
        &mut self, track: usize, pattern: crate::sequencer::PatternId, start: f64,
    ) -> Result<ClipId, String> {
        self.require_song_edit_unlocked()?;
        let start = finite_beat("Pattern start beat", start)?;
        let duration = self.state.with_project_scenes(|scenes| {
            let data = scenes.track_pools.get(track).and_then(|pool| pool.get(pattern))
                .ok_or_else(|| "The pattern is no longer available on this track".to_string())?;
            // A placed pattern runs its loop (clip-edit-target spec §5.2).
            let steps = data.track_params.loop_len();
            Ok::<_, String>(data.track_params.timebase.cycle_beats(steps))
        })?;
        let end = start + duration;
        let arrangement = self.require_arrangement()?;
        let lane = arrangement.track_lanes.get(track)
            .ok_or_else(|| "The target track is no longer available".to_string())?;
        if lane.iter().any(|clip| clip.end_beat > start && clip.start_beat < end) {
            return Err("Pattern overlaps an existing clip; choose an empty span".to_string());
        }
        self.arr_clip_create(track, start, end, LaneSource::Pattern(pattern), 0.0)
    }

    /// Create a clip on `track` over `[start_beat, end_beat)`, truncating
    /// whatever it lands on (spec 8/14). Returns the new clip's id.
    pub fn arr_clip_create(
        &mut self,
        track: usize,
        start_beat: f64,
        end_beat: f64,
        source: LaneSource,
        offset_steps: f64,
    ) -> Result<ClipId, String> {
        self.require_song_edit_unlocked()?;
        let start_beat = finite_beat("Clip start beat", start_beat)?;
        let end_beat = finite_beat("Clip end beat", end_beat)?;
        if end_beat <= start_beat {
            return Err(format!(
                "A clip must have a positive span (got [{start_beat}, {end_beat}))"
            ));
        }
        if !offset_steps.is_finite() || offset_steps < 0.0 {
            return Err(format!(
                "Clip offset must be a finite, non-negative step count (got {offset_steps})"
            ));
        }
        let before = self.require_arrangement()?;
        if track >= before.track_lanes.len() {
            return Err(format!("Track {} has no arrangement lane", track + 1));
        }
        let mut after = before.clone();
        let id = after.allocate_clip_id()?;
        let mut clip = ArrClip::new(id, start_beat, end_beat, None);
        match source {
            LaneSource::Empty => return Err(EMPTY_CLIP_ERROR.to_string()),
            LaneSource::Pattern(pattern) => clip.pattern_id = Some(pattern.0),
            LaneSource::Take(take) => clip.take_id = Some(take.0),
        }
        clip.offset_steps = offset_steps;
        self.state.with_project_scenes(|scenes| {
            occlude_span(&mut after, scenes, track, start_beat, end_beat)
        })?;
        insert_clip_sorted(&mut after, track, clip);
        // A clip landing past the end auto-extends it (empty-arrangement
        // spec 5.6), matching move/resize.
        after.end_beat = after.end_beat.max(end_beat);
        self.commit_arrangement_edit("Create clip", Some(before), Some(after))?;
        Ok(id)
    }

    /// Delete a clip. The span becomes SILENT (spec 6.2): the clip is gone
    /// from the timeline and nothing plays there — deleting is exactly the
    /// clip not playing.
    pub fn arr_clip_delete(&mut self, clip_id: ClipId) -> Result<(), String> {
        self.edit_arrangement("Delete clip", |arrangement, _scenes| {
            let (track, _) = Self::locate_clip(arrangement, clip_id)?;
            Self::take_clip(arrangement, track, clip_id);
            Ok(())
        })
    }

    /// Silence `[start_beat, end_beat)` on `track`: remove the clips it
    /// covers and trim the ones it only overlaps, storing nothing.
    ///
    /// This is what "draw an empty clip here" means now (spec 6.2): the
    /// gesture asks for silence over a span, and silence is an absence, so the
    /// span is cleared rather than filled with a sourceless object. One undo
    /// entry, and a span that was already silent is an exact no-op.
    pub fn arr_clip_clear_span(
        &mut self,
        track: usize,
        start_beat: f64,
        end_beat: f64,
    ) -> Result<(), String> {
        let start_beat = finite_beat("Clip start beat", start_beat)?;
        let end_beat = finite_beat("Clip end beat", end_beat)?;
        if end_beat <= start_beat {
            return Err(format!(
                "A cleared span must have positive length (got [{start_beat}, {end_beat}))"
            ));
        }
        self.edit_arrangement("Clear clips", move |arrangement, scenes| {
            if track >= arrangement.track_lanes.len() {
                return Err(format!("Track {} has no arrangement lane", track + 1));
            }
            occlude_span(arrangement, scenes, track, start_beat, end_beat)
        })
    }

    /// Move a clip rigidly to `new_start_beat` (takes spec 7.4): the span
    /// length and `offset_steps` are unchanged, so the clip plays exactly the
    /// same music somewhere else. It truncates whatever it lands on.
    pub fn arr_clip_move(&mut self, clip_id: ClipId, new_start_beat: f64) -> Result<(), String> {
        let new_start_beat = finite_beat("Clip start beat", new_start_beat)?;
        self.edit_arrangement("Move clip", move |arrangement, scenes| {
            Self::move_clip_in(arrangement, scenes, clip_id, new_start_beat)
        })
    }

    /// `arr_clip_move`'s edit on `arrangement`.
    fn move_clip_in(
        arrangement: &mut ProjectArrangement,
        scenes: &ProjectScenes,
        clip_id: ClipId,
        new_start_beat: f64,
    ) -> Result<(), String> {
        let (track, clip) = Self::locate_clip(arrangement, clip_id)?;
        if clip.start_beat == new_start_beat {
            return Ok(());
        }
        let new_end_beat = new_start_beat + (clip.end_beat - clip.start_beat);
        let mut moved = Self::take_clip(arrangement, track, clip_id);
        moved.start_beat = new_start_beat;
        moved.end_beat = new_end_beat;
        occlude_span(arrangement, scenes, track, new_start_beat, new_end_beat)?;
        insert_clip_sorted(arrangement, track, moved);
        arrangement.end_beat = arrangement.end_beat.max(new_end_beat);
        Ok(())
    }

    /// Resize a clip to `[new_start_beat, new_end_beat)`.
    ///
    /// The left edge is a phase edit (spec 8): trimming re-stamps
    /// `offset_steps` by the split rule so the surviving part keeps playing
    /// what it played, and growing left runs the same arithmetic backwards.
    /// The right edge is pure occlusion — the clip loops on, it just stops
    /// later — clamped for takes, which have a finite length and nothing to
    /// play past it. Growing over a neighbour truncates the neighbour.
    pub fn arr_clip_resize(
        &mut self,
        clip_id: ClipId,
        new_start_beat: f64,
        new_end_beat: f64,
    ) -> Result<(), String> {
        self.arr_clip_resize_impl(clip_id, new_start_beat, new_end_beat, None)
    }

    /// `arr_clip_resize` staged under a coalescing merge key (the clip
    /// panel's per-frame picker drags, clip-edit-target spec 6): the whole
    /// drag is one undo entry.
    pub(crate) fn arr_clip_resize_coalesced(
        &mut self,
        clip_id: ClipId,
        new_start_beat: f64,
        new_end_beat: f64,
        merge_key: crate::app::history::MergeKey,
    ) -> Result<(), String> {
        self.arr_clip_resize_impl(clip_id, new_start_beat, new_end_beat, Some(merge_key))
    }

    fn arr_clip_resize_impl(
        &mut self,
        clip_id: ClipId,
        new_start_beat: f64,
        new_end_beat: f64,
        merge_key: Option<crate::app::history::MergeKey>,
    ) -> Result<(), String> {
        let new_start_beat = finite_beat("Clip start beat", new_start_beat)?;
        let new_end_beat = finite_beat("Clip end beat", new_end_beat)?;
        if new_end_beat <= new_start_beat {
            return Err(format!(
                "A clip must have a positive span (got [{new_start_beat}, {new_end_beat}))"
            ));
        }
        if merge_key.is_none() {
            // Dragging a take clip's right edge past its playable end GROWS
            // the take (takes never wrap; the drag asks for more length, so
            // the linear axis extends with silence). One-shot commits only —
            // the coalesced panel pickers stay clamped and route length
            // changes through the Length field instead. Only the RIGHT edge
            // is a length ask: a left-edge drag that lowers the playable end
            // (offset already floored at 0) is phase, and must never mint
            // silence.
            let arrangement = self.require_arrangement()?;
            let (track, clip) = Self::locate_clip(&arrangement, clip_id)?;
            // Re-stamp first: the playable length depends on the offset the
            // trimmed clip will actually carry. Borrow the scenes — cloning
            // the whole pattern store here doubled the cost of every resize.
            let grows = self.state.with_project_scenes(|scenes| {
                let restamped = restamped_clip(scenes, track, &clip, new_start_beat)?;
                let limit = Self::take_playable_end_in(scenes, track, &restamped)?;
                ((new_start_beat - clip.start_beat).abs() < 1e-9
                    && new_end_beat > limit + 1e-9
                    && limit > new_start_beat)
                    .then_some(restamped)
            });
            if let Some(restamped) = grows {
                return self.arr_take_clip_resize_growing(
                    clip_id,
                    track,
                    restamped,
                    new_start_beat,
                    new_end_beat,
                );
            }
        }
        self.edit_arrangement_keyed("Resize clip", merge_key, move |arrangement, scenes| {
            Self::resize_clip_in(arrangement, scenes, clip_id, new_start_beat, new_end_beat)
        })
    }

    /// `arr_clip_resize`'s edit on `arrangement`, a take's right edge
    /// clamped to its playable end (no growing).
    fn resize_clip_in(
        arrangement: &mut ProjectArrangement,
        scenes: &ProjectScenes,
        clip_id: ClipId,
        new_start_beat: f64,
        new_end_beat: f64,
    ) -> Result<(), String> {
        let (track, clip) = Self::locate_clip(arrangement, clip_id)?;
        let restamped = restamped_clip(scenes, track, &clip, new_start_beat);
        let clamped_end = match &restamped {
            Some(restamped) => match Self::take_playable_end_in(scenes, track, restamped) {
                Some(limit) => new_end_beat.min(limit).max(new_start_beat),
                None => new_end_beat,
            },
            // The re-anchored clip would have nothing left to play.
            None => new_start_beat,
        };
        let Some(mut resized) = restamped.filter(|_| clamped_end > new_start_beat) else {
            return Err(
                "Resizing this take clip to a positive span is impossible: its source has no \
                 audio left at that start beat"
                    .to_string(),
            );
        };
        if clip.start_beat == new_start_beat && clip.end_beat == clamped_end {
            return Ok(());
        }
        Self::take_clip(arrangement, track, clip_id);
        resized.end_beat = clamped_end;
        occlude_span(arrangement, scenes, track, new_start_beat, clamped_end)?;
        insert_clip_sorted(arrangement, track, resized);
        arrangement.end_beat = arrangement.end_beat.max(clamped_end);
        Ok(())
    }

    /// A script drag's frame (kind-bindings spec §14.2d): `targets` holds
    /// every clip start / end and the song end the drag has set so far, and
    /// each frame rebuilds the arrangement from where the gesture started
    /// (`merge_key`'s open entry, else the committed one), applying them in
    /// a fixed order: clips by id (a start moves, an end resizes from the
    /// clip's start then), then the song end. One undo entry for the whole
    /// drag however many clips it touches, and a clip dragged across
    /// another only occludes it where it ends up. Take ends clamp (a
    /// one-shot `arr_clip_resize` grows the take instead).
    pub fn arr_script_drag(
        &mut self,
        merge_key: crate::app::history::MergeKey,
        targets: &ArrangementDragTargets,
    ) -> Result<(), String> {
        for target in targets.clips.values() {
            for beat in [target.start, target.end].into_iter().flatten() {
                finite_beat("Clip beat", beat)?;
            }
        }
        if let Some(end) = targets.end {
            finite_beat("Arrangement end beat", end)?;
        }
        let rebuild = |arrangement: &mut ProjectArrangement, scenes: &ProjectScenes| {
            for (&clip_id, target) in &targets.clips {
                let clip_id = ClipId(clip_id);
                if let Some(start) = target.start {
                    Self::move_clip_in(arrangement, scenes, clip_id, start)?;
                }
                if let Some(end) = target.end {
                    let (_, clip) = Self::locate_clip(arrangement, clip_id)?;
                    Self::resize_clip_in(arrangement, scenes, clip_id, clip.start_beat, end)?;
                }
            }
            match targets.end {
                Some(end) => Self::set_end_in(arrangement, end),
                None => Ok(()),
            }
        };
        self.edit_arrangement_staged("Edit arrangement", merge_key, true, rebuild)
    }

    /// Grow a take so a right-edge resize past its playable end means what
    /// the drag asked for: more length. Mints silence-filled chunks through
    /// `resize_track_take` and resizes the clip in the same commit — ONE
    /// composite undo entry (scenes first, so redo restores the longer take
    /// before the arrangement that needs it).
    fn arr_take_clip_resize_growing(
        &mut self,
        clip_id: ClipId,
        track: usize,
        restamped: ArrClip,
        new_start_beat: f64,
        new_end_beat: f64,
    ) -> Result<(), String> {
        use crate::app::take_edit::TAKE_MAX_LEN_STEPS;
        use crate::sequencer::{SongCompileContext, TakeId};

        self.require_song_edit_unlocked()?;
        let take_id = restamped
            .take_id
            .expect("caller resolved a take playable end");
        let (steps_per_beat, current_len) = self
            .state
            .with_project_scenes(|scenes| {
                SongCompileContext::song_track_take_step_mapping(scenes, track, take_id)
            })
            .ok_or_else(|| "The clip's take no longer exists".to_string())?;
        if !(steps_per_beat > 0.0) {
            return Err("The take's timebase is degenerate".to_string());
        }
        let needed =
            restamped.offset_steps + (new_end_beat - new_start_beat) * steps_per_beat;
        // A take recorded past the cap is never shortened by a resize, so the
        // ceiling floats up to whatever it already is: `clamp` panics outright
        // when its min exceeds its max.
        let min_len = current_len.ceil().max(1.0) as u32;
        let max_len = TAKE_MAX_LEN_STEPS.max(min_len);
        let len = ((needed - 1e-6).ceil().max(1.0) as u32).clamp(min_len, max_len);
        // If the length cap bites, the clip end clamps to the capped
        // playable end instead of overhanging silence-past-the-take.
        let end_beat = new_end_beat.min(
            new_start_beat + (len as f64 - restamped.offset_steps).max(0.0) / steps_per_beat,
        );
        if end_beat <= new_start_beat {
            return Err(
                "Resizing this take clip to a positive span is impossible: its source has no \
                 audio left at that start beat"
                    .to_string(),
            );
        }
        let scenes_before = self.capture_synchronized_scene_structure_state()?;
        let arrangement_before = self.require_arrangement()?;
        self.state.resize_track_take(track, TakeId(take_id), len)?;
        let scenes = self.state.capture_project_scenes();
        let mut after = arrangement_before.clone();
        Self::take_clip(&mut after, track, clip_id);
        let mut resized = restamped;
        resized.end_beat = end_beat;
        if let Err(error) = occlude_span(&mut after, &scenes, track, new_start_beat, end_beat) {
            self.restore_scene_structure_state(&scenes_before)?;
            return Err(error);
        }
        insert_clip_sorted(&mut after, track, resized);
        after.end_beat = after.end_beat.max(end_beat);
        if let Err(error) = self
            .state
            .set_committed_arrangement(Some(after.clone()))
        {
            self.restore_scene_structure_state(&scenes_before)?;
            return Err(format!(
                "growing the take left an invalid song and was rolled back: {error}"
            ));
        }
        finish_active_gesture(self);
        let scene_patch = SceneStructurePatch::new(
            scenes_before,
            self.state.capture_project_scenes(),
        );
        let arrangement_patch = ArrangementStructurePatch {
            before: Some(arrangement_before),
            after: Some(after),
        };
        let retained_bytes = scene_patch.retained_bytes() + arrangement_patch.retained_bytes();
        self.history.commit(
            "Resize clip",
            None,
            EditPatch::Composite(vec![
                EditPatch::SceneStructure(scene_patch),
                EditPatch::Arrangement(arrangement_patch),
            ]),
            retained_bytes,
        );
        self.rebuild_active_song_after_arrangement_edit();
        Ok(())
    }

    /// Slide a pattern clip's loop window by `delta_steps` (clip-edit-target
    /// spec 5): the window is the whole pattern today, so sliding it by k is
    /// audibly identical to shifting phase by k — `offset_steps` advances by
    /// `delta_steps`, wrapped through `pattern_play_step`. Take clips never
    /// wrap; their band is read-only and this refuses them.
    pub fn arr_clip_slide_offset(
        &mut self,
        clip_id: ClipId,
        delta_steps: f64,
    ) -> Result<(), String> {
        if !delta_steps.is_finite() {
            return Err("Loop-window slide delta must be finite".to_string());
        }
        self.edit_arrangement("Slide clip loop window", move |arrangement, scenes| {
            let (track, clip) = Self::locate_clip(arrangement, clip_id)?;
            let Some(pattern_id) = clip.pattern_id else {
                return Err(
                    "Only pattern clips have a loop window to slide; a take plays linearly"
                        .to_string(),
                );
            };
            let num_steps = scenes
                .song_track_pattern_geometry(track, pattern_id)
                .ok_or_else(|| "The clip's pattern no longer exists".to_string())?
                .num_steps() as f64;
            let next = pattern_play_step(clip.offset_steps, delta_steps, (0.0, num_steps));
            let slid = arrangement.track_lanes[track]
                .iter_mut()
                .find(|candidate| candidate.id == clip_id)
                .expect("located above");
            slid.offset_steps = next;
            Ok(())
        })
    }

    /// Set a clip's phase anchor to an absolute source step (clip-edit-target
    /// spec 6, the clip panel's Start offset field). Pattern offsets wrap
    /// through `pattern_play_step` (a negative "pickup" entry lands in the
    /// top half); take offsets clamp to `[0, total_len)` and the clip end
    /// re-clamps to the playable end the new offset leaves.
    pub fn arr_clip_set_offset(
        &mut self,
        clip_id: ClipId,
        offset_steps: f64,
    ) -> Result<(), String> {
        self.arr_clip_set_offset_impl(clip_id, offset_steps, None)
    }

    /// `arr_clip_set_offset` staged under a coalescing merge key (the clip
    /// panel's per-frame picker drags): the whole drag is one undo entry.
    pub(crate) fn arr_clip_set_offset_coalesced(
        &mut self,
        clip_id: ClipId,
        offset_steps: f64,
        merge_key: crate::app::history::MergeKey,
    ) -> Result<(), String> {
        self.arr_clip_set_offset_impl(clip_id, offset_steps, Some(merge_key))
    }

    fn arr_clip_set_offset_impl(
        &mut self,
        clip_id: ClipId,
        offset_steps: f64,
        merge_key: Option<crate::app::history::MergeKey>,
    ) -> Result<(), String> {
        if !offset_steps.is_finite() {
            return Err("Clip start offset must be finite".to_string());
        }
        // Take end re-clamp needs App context; compute before the edit.
        let take_end_limit = {
            let arrangement = self.require_arrangement()?;
            let (track, clip) = Self::locate_clip(&arrangement, clip_id)?;
            match clip.take_id {
                Some(take_id) => {
                    let total_len = self
                        .state
                        .with_project_scenes(|scenes| {
                            scenes.song_track_take_step_mapping(track, take_id)
                        })
                        .map(|(_, total_len)| total_len);
                    total_len.and_then(|total_len| {
                        let mut probed = clip;
                        // Probe with the offset the edit will actually store,
                        // or an out-of-range entry yields a limit that never
                        // corresponds to any stored state.
                        probed.offset_steps = offset_steps.clamp(0.0, (total_len - 1.0).max(0.0));
                        self.take_clip_playable_end(track, &probed)
                    })
                }
                None => None,
            }
        };
        // The end re-clamp is measured from the end the clip had when the
        // gesture STARTED, not the running (already shortened) one: a
        // coalesced Offset drag out and back must be lossless.
        let gesture_end_beat = merge_key
            .as_ref()
            .and_then(|merge_key| self.history.active_gesture_patch(merge_key))
            .and_then(|patch| match patch {
                EditPatch::Arrangement(patch) => patch.before.clone(),
                _ => None,
            })
            .and_then(|before| before.find_clip(clip_id).map(|(_, clip)| clip.end_beat));
        let set_offset = move |arrangement: &mut ProjectArrangement,
                               scenes: &ProjectScenes|
              -> Result<(), String> {
            let (track, clip) = Self::locate_clip(arrangement, clip_id)?;
            let next = if let Some(take_id) = clip.take_id {
                let (_, total_len) = scenes
                    .song_track_take_step_mapping(track, take_id)
                    .ok_or_else(|| "The clip's take no longer exists".to_string())?;
                offset_steps.clamp(0.0, (total_len - 1.0).max(0.0))
            } else if let Some(pattern_id) = clip.pattern_id {
                let num_steps = scenes
                    .song_track_pattern_geometry(track, pattern_id)
                    .ok_or_else(|| "The clip's pattern no longer exists".to_string())?
                    .num_steps() as f64;
                pattern_play_step(offset_steps, 0.0, (0.0, num_steps))
            } else {
                return Err("An empty clip has no start offset".to_string());
            };
            let end_limit = take_end_limit
                .map(|limit| limit.max(clip.start_beat + 1.0))
                .unwrap_or(f64::INFINITY);
            let edited = arrangement.track_lanes[track]
                .iter_mut()
                .find(|candidate| candidate.id == clip_id)
                .expect("located above");
            edited.offset_steps = next;
            edited.end_beat = gesture_end_beat.unwrap_or(edited.end_beat).min(end_limit);
            Ok(())
        };
        self.edit_arrangement_keyed("Set clip start offset", merge_key, set_offset)
    }

    /// Split a clip at `beat` into two clips playing the same uninterrupted
    /// music: the left half keeps the id and anchor, the right half gets a
    /// fresh id and `offset += steps(beat - start)`.
    pub fn arr_clip_split(&mut self, clip_id: ClipId, beat: f64) -> Result<ClipId, String> {
        self.require_song_edit_unlocked()?;
        let beat = finite_beat("Split beat", beat)?;
        let before = self.require_arrangement()?;
        let (track, clip) = Self::locate_clip(&before, clip_id)?;
        if beat <= clip.start_beat || beat >= clip.end_beat {
            return Err(format!(
                "Cannot split clip {} at beat {beat}: the beat must fall strictly inside its \
                 span [{}, {})",
                clip_id.0, clip.start_beat, clip.end_beat
            ));
        }
        let mut after = before.clone();
        let right_id = after.allocate_clip_id()?;
        // A right half with nothing left to play (a take past its end) is not
        // stored: that span is silent, and silence is a gap.
        let right = self
            .state
            .with_project_scenes(|scenes| restamped_clip(scenes, track, &clip, beat))
            .map(|mut right| {
                right.id = right_id;
                right
            });
        {
            let lane = &mut after.track_lanes[track];
            let index = lane
                .iter()
                .position(|candidate| candidate.id == clip_id)
                .expect("located above");
            lane[index].end_beat = beat;
            if let Some(right) = right {
                lane.insert(index + 1, right);
            }
        }
        self.commit_arrangement_edit("Split clip", Some(before), Some(after))?;
        Ok(right_id)
    }

    /// Swap a clip's content in place, keeping its span and identity. The
    /// phase anchor resets to the new source's step 0: an offset measured in
    /// the old source's steps means nothing in the new one.
    pub fn arr_clip_set_source(
        &mut self,
        clip_id: ClipId,
        source: LaneSource,
    ) -> Result<(), String> {
        if matches!(source, LaneSource::Empty) {
            // "Make this span silent" and "remove this clip" are the same
            // operation in this model (spec 6.2), so do the operation.
            return self.arr_clip_delete(clip_id);
        }
        self.edit_arrangement("Set clip source", move |arrangement, _scenes| {
            let (track, _) = Self::locate_clip(arrangement, clip_id)?;
            let lane = &mut arrangement.track_lanes[track];
            let clip = lane
                .iter_mut()
                .find(|clip| clip.id == clip_id)
                .expect("located above");
            clip.pattern_id = None;
            clip.take_id = None;
            clip.offset_steps = 0.0;
            match source {
                LaneSource::Empty => {}
                LaneSource::Pattern(pattern) => clip.pattern_id = Some(pattern.0),
                LaneSource::Take(take) => clip.take_id = Some(take.0),
            }
            Ok(())
        })
    }

    // --- rack-lane ops (docs/arrangement-rack-lanes-spec.md §5) ---------
    //
    // A rack-lane clip's phase is its absolute `anchor_beat`, so a trim needs
    // no restamp: the surviving part keeps playing what it played. A move
    // carries the anchor with it, so the clip plays the same music elsewhere.

    /// The rack lane holding `clip_id`, with a copy of the clip.
    fn locate_rack_clip(
        arrangement: &ProjectArrangement,
        clip_id: ClipId,
    ) -> Result<(u64, RackArrClip), String> {
        arrangement
            .find_rack_clip(clip_id)
            .map(|(group_id, clip)| (group_id, *clip))
            .ok_or_else(|| format!("Rack-lane clip id {} does not exist", clip_id.0))
    }

    /// Remove `clip_id` from rack `group_id`'s lane, returning it (taken out
    /// first so an occlusion cannot truncate the clip being edited).
    fn take_rack_clip(
        arrangement: &mut ProjectArrangement,
        group_id: u64,
        clip_id: ClipId,
    ) -> RackArrClip {
        let lane = arrangement
            .rack_lanes
            .get_mut(&group_id)
            .expect("caller located the clip first");
        let index = lane
            .iter()
            .position(|clip| clip.id == clip_id)
            .expect("caller located the clip first");
        lane.remove(index)
    }

    /// Put `clip` on rack `group_id`'s lane, truncating whatever it lands
    /// on, and extend the song to its end.
    fn place_rack_clip(
        arrangement: &mut ProjectArrangement,
        group_id: u64,
        clip: RackArrClip,
    ) -> Result<(), String> {
        occlude_rack_span(arrangement, group_id, clip.start_beat, clip.end_beat)?;
        arrangement.end_beat = arrangement.end_beat.max(clip.end_beat);
        insert_rack_clip_sorted(arrangement, group_id, clip);
        Ok(())
    }

    /// Place one loop of rack `group_id`'s clip `rack_clip` at `start_beat`
    /// (its longest member's cycle, a bar when every member is empty),
    /// anchored at its own start and truncating whatever it lands on.
    /// Returns the new rack-lane clip's id.
    pub fn arr_rack_clip_place(
        &mut self,
        group_id: u64,
        rack_clip: RackClipId,
        start_beat: f64,
    ) -> Result<ClipId, String> {
        let start_beat = finite_beat("Clip start beat", start_beat)?;
        if start_beat < 0.0 {
            return Err(format!("Clip start beat {start_beat} is before the song"));
        }
        let mut placed = None;
        self.edit_arrangement("Place rack clip", |arrangement, scenes| {
            let bank = scenes
                .rack_bank(group_id)
                .ok_or_else(|| "The rack has no clip bank".to_string())?;
            let clip = bank
                .clip(rack_clip)
                .ok_or_else(|| format!("The rack has no clip {rack_clip}"))?;
            let length = bank
                .members
                .iter()
                .zip(&clip.cells)
                .filter_map(|(track, cell)| {
                    let data = scenes.track_pools.get(*track)?.get((*cell)?)?;
                    // A placed pattern runs its loop (clip-edit-target spec §5.2).
            let steps = data.track_params.loop_len();
                    Some(data.track_params.timebase.cycle_beats(steps))
                })
                .fold(0.0f64, f64::max);
            let length = if length > 0.0 { length } else { 4.0 };
            let id = arrangement.allocate_clip_id()?;
            Self::place_rack_clip(
                arrangement,
                group_id,
                RackArrClip {
                    id,
                    start_beat,
                    end_beat: start_beat + length,
                    rack_clip,
                    anchor_beat: start_beat,
                },
            )?;
            placed = Some(id);
            Ok(())
        })?;
        placed.ok_or_else(|| "Placing made no change".to_string())
    }

    /// Delete a rack-lane clip: its members go silent over the span.
    pub fn arr_rack_clip_delete(&mut self, clip_id: ClipId) -> Result<(), String> {
        self.edit_arrangement("Delete rack clip", |arrangement, _scenes| {
            let (group_id, _) = Self::locate_rack_clip(arrangement, clip_id)?;
            Self::take_rack_clip(arrangement, group_id, clip_id);
            Ok(())
        })
    }

    /// Move a rack-lane clip rigidly to `new_start_beat`, anchor included.
    pub fn arr_rack_clip_move(
        &mut self,
        clip_id: ClipId,
        new_start_beat: f64,
    ) -> Result<(), String> {
        let new_start_beat = finite_beat("Clip start beat", new_start_beat)?;
        if new_start_beat < 0.0 {
            return Err(format!("Clip start beat {new_start_beat} is before the song"));
        }
        self.edit_arrangement("Move rack clip", move |arrangement, _scenes| {
            let (group_id, clip) = Self::locate_rack_clip(arrangement, clip_id)?;
            let delta = new_start_beat - clip.start_beat;
            if delta == 0.0 {
                return Ok(());
            }
            let mut moved = Self::take_rack_clip(arrangement, group_id, clip_id);
            moved.start_beat += delta;
            moved.end_beat += delta;
            moved.anchor_beat += delta;
            Self::place_rack_clip(arrangement, group_id, moved)
        })
    }

    /// Resize a rack-lane clip to `[new_start_beat, new_end_beat)`, keeping
    /// its anchor, so either edge trims or extends the same music.
    pub fn arr_rack_clip_resize(
        &mut self,
        clip_id: ClipId,
        new_start_beat: f64,
        new_end_beat: f64,
    ) -> Result<(), String> {
        let new_start_beat = finite_beat("Clip start beat", new_start_beat)?;
        let new_end_beat = finite_beat("Clip end beat", new_end_beat)?;
        if new_start_beat < 0.0 || new_end_beat <= new_start_beat {
            return Err(format!(
                "A clip must have a positive span from beat 0 (got [{new_start_beat}, \
                 {new_end_beat}))"
            ));
        }
        self.edit_arrangement("Resize rack clip", move |arrangement, _scenes| {
            let (group_id, _) = Self::locate_rack_clip(arrangement, clip_id)?;
            let mut resized = Self::take_rack_clip(arrangement, group_id, clip_id);
            resized.start_beat = new_start_beat;
            resized.end_beat = new_end_beat;
            Self::place_rack_clip(arrangement, group_id, resized)
        })
    }

    /// Split a rack-lane clip at `beat`: the right half gets a fresh id and
    /// the same anchor, so the two play the same uninterrupted music.
    pub fn arr_rack_clip_split(&mut self, clip_id: ClipId, beat: f64) -> Result<ClipId, String> {
        let beat = finite_beat("Split beat", beat)?;
        let mut right_id = None;
        self.edit_arrangement("Split rack clip", |arrangement, _scenes| {
            let (group_id, clip) = Self::locate_rack_clip(arrangement, clip_id)?;
            if !clip.contains(beat) || beat == clip.start_beat {
                return Err(format!(
                    "Cannot split rack clip {} at beat {beat}: the beat must fall strictly \
                     inside its span [{}, {})",
                    clip_id.0, clip.start_beat, clip.end_beat
                ));
            }
            let id = arrangement.allocate_clip_id()?;
            let mut left = Self::take_rack_clip(arrangement, group_id, clip_id);
            let right = RackArrClip {
                id,
                start_beat: beat,
                ..left
            };
            left.end_beat = beat;
            insert_rack_clip_sorted(arrangement, group_id, left);
            insert_rack_clip_sorted(arrangement, group_id, right);
            right_id = Some(id);
            Ok(())
        })?;
        right_id.ok_or_else(|| "Split made no change".to_string())
    }

    /// Duplicate a rack-lane clip right after itself (truncating what it
    /// lands on), continuing its phase, as Ableton's Duplicate does.
    /// Returns the copy's id.
    pub fn arr_rack_clip_duplicate(&mut self, clip_id: ClipId) -> Result<ClipId, String> {
        let mut copy_id = None;
        self.edit_arrangement("Duplicate rack clip", |arrangement, _scenes| {
            let (group_id, clip) = Self::locate_rack_clip(arrangement, clip_id)?;
            let span = clip.end_beat - clip.start_beat;
            let id = arrangement.allocate_clip_id()?;
            let copy = RackArrClip {
                id,
                start_beat: clip.end_beat,
                end_beat: clip.end_beat + span,
                anchor_beat: clip.anchor_beat + span,
                ..clip
            };
            Self::place_rack_clip(arrangement, group_id, copy)?;
            copy_id = Some(id);
            Ok(())
        })?;
        copy_id.ok_or_else(|| "Duplicate made no change".to_string())
    }

    /// Change the rack clip a rack-lane clip plays, keeping its span and
    /// anchor (members share one clock, so the phase carries over).
    pub fn arr_rack_clip_set(
        &mut self,
        clip_id: ClipId,
        rack_clip: RackClipId,
    ) -> Result<(), String> {
        self.edit_arrangement("Change rack clip", move |arrangement, scenes| {
            let (group_id, clip) = arrangement
                .find_rack_clip_mut(clip_id)
                .ok_or_else(|| format!("Rack-lane clip id {} does not exist", clip_id.0))?;
            if scenes
                .rack_bank(group_id)
                .and_then(|bank| bank.clip(rack_clip))
                .is_none()
            {
                return Err(format!("The rack has no clip {rack_clip}"));
            }
            clip.rack_clip = rack_clip;
            Ok(())
        })
    }

    // --- scene-lane ops (spec 8) ----------------------------------------

    /// The state span governed by a scene marker, used only by explicit
    /// pattern placement. Marker edits themselves never modify track lanes.
    fn scene_event_span(arrangement: &ProjectArrangement, index: usize) -> (f64, f64) {
        let start = arrangement.scene_lane[index].start_beat;
        let end = arrangement.scene_lane.get(index + 1)
            .map(|next| next.start_beat).unwrap_or(arrangement.end_beat);
        (start, end)
    }

    /// Insert or replace a scene-state marker, preserving all clips.
    /// Markers at/past the end extend the arrangement to the next bar.
    pub fn arr_scene_event_insert(&mut self, beat: f64, scene: usize) -> Result<(), String> {
        let beat = finite_beat("Scene event beat", beat)?;
        self.edit_arrangement("Insert scene event", move |arrangement, _scenes| {
            Self::insert_scene_marker(arrangement, beat, scene);
            Ok(())
        })
    }

    /// Insert a scene marker AND stamp that scene's linked track patterns
    /// and rack clips under its span, as one undo entry: what dropping a
    /// transport scene pill on the timeline means — the same lanes a
    /// recorded launch of that scene would have written.
    pub fn arr_scene_event_insert_placing(
        &mut self,
        beat: f64,
        scene: usize,
    ) -> Result<(), String> {
        let beat = finite_beat("Scene event beat", beat)?;
        self.edit_arrangement("Insert scene", move |arrangement, scenes| {
            // Checked before the marker lands: stamping a missing scene
            // would clear every track lane under the span and print nothing.
            if scene >= scenes.scenes.len() {
                return Err(format!(
                    "Scene {} does not exist ({} scenes)",
                    scene + 1,
                    scenes.scenes.len()
                ));
            }
            let index = Self::insert_scene_marker(arrangement, beat, scene);
            let (start, end) = Self::scene_event_span(arrangement, index);
            stamp_scene_clips(arrangement, scenes, start, end)
        })
    }

    /// Returns the marker's index in the scene lane.
    fn insert_scene_marker(arrangement: &mut ProjectArrangement, beat: f64, scene: usize) -> usize {
        if beat >= arrangement.end_beat {
            arrangement.end_beat = next_bar_end(beat);
        }
        match arrangement
            .scene_lane
            .iter()
            .position(|event| event.start_beat == beat)
        {
            Some(existing) => {
                arrangement.scene_lane[existing].scene = scene;
                existing
            }
            None => {
                let position = arrangement
                    .scene_lane
                    .iter()
                    .position(|event| event.start_beat > beat)
                    .unwrap_or(arrangement.scene_lane.len());
                arrangement.scene_lane.insert(
                    position,
                    crate::sequencer::SceneEvent {
                        start_beat: beat,
                        scene,
                    },
                );
                position
            }
        }
    }

    /// Move a scene-state marker without editing clips. Landing on another
    /// marker replaces it; moving beyond the end extends the arrangement.
    pub fn arr_scene_event_move(&mut self, from_beat: f64, to_beat: f64) -> Result<(), String> {
        let from_beat = finite_beat("Scene event beat", from_beat)?;
        let to_beat = finite_beat("Scene event beat", to_beat)?;
        self.edit_arrangement("Move scene event", move |arrangement, _scenes| {
            Self::move_scene_marker(arrangement, from_beat, to_beat)
        })
    }

    /// Move a scene boundary and re-print the patterns wherever the move
    /// changed which scene plays: what a scene-lane edge drag means.
    pub fn arr_scene_event_move_placing(
        &mut self,
        from_beat: f64,
        to_beat: f64,
    ) -> Result<(), String> {
        self.scene_marker_move_placing("Resize scene", from_beat, to_beat)
    }

    /// `arr_scene_event_move_placing` for a whole-span body drag: the same
    /// edit, recorded in history as a move rather than a resize.
    pub fn arr_scene_span_move_placing(
        &mut self,
        from_beat: f64,
        to_beat: f64,
    ) -> Result<(), String> {
        self.scene_marker_move_placing("Move scene event", from_beat, to_beat)
    }

    fn scene_marker_move_placing(
        &mut self,
        label: &'static str,
        from_beat: f64,
        to_beat: f64,
    ) -> Result<(), String> {
        let from_beat = finite_beat("Scene event beat", from_beat)?;
        let to_beat = finite_beat("Scene event beat", to_beat)?;
        self.edit_arrangement(label, move |arrangement, scenes| {
            let before = arrangement_scene_spans(arrangement);
            Self::move_scene_marker(arrangement, from_beat, to_beat)?;
            restamp_changed_scene_spans(arrangement, scenes, &before)
        })
    }

    fn move_scene_marker(
        arrangement: &mut ProjectArrangement,
        from_beat: f64,
        to_beat: f64,
    ) -> Result<(), String> {
        let index = Self::scene_event_index(arrangement, from_beat)?;
        if from_beat == to_beat {
            return Ok(());
        }
        if to_beat >= arrangement.end_beat {
            arrangement.end_beat = next_bar_end(to_beat);
        }
        let scene = arrangement.scene_lane[index].scene;
        match arrangement
            .scene_lane
            .iter()
            .position(|event| event.start_beat == to_beat)
        {
            Some(_) => {
                // Landing on an occupied beat: the moved marker replaces
                // the target event and its own slot vacates.
                arrangement.scene_lane.remove(index);
                let target = arrangement
                    .scene_lane
                    .iter()
                    .position(|event| event.start_beat == to_beat)
                    .expect("the target event survives removing the moved one");
                arrangement.scene_lane[target].scene = scene;
            }
            None => {
                arrangement.scene_lane[index].start_beat = to_beat;
                arrangement.scene_lane.sort_by(|a, b| {
                    a.start_beat
                        .partial_cmp(&b.start_beat)
                        .expect("scene event beats are finite")
                });
            }
        }
        Ok(())
    }

    /// Change the recalled scene state without modifying any clip.
    pub fn arr_scene_event_set(&mut self, beat: f64, scene: usize) -> Result<(), String> {
        let beat = finite_beat("Scene event beat", beat)?;
        self.edit_arrangement("Set scene event", move |arrangement, _scenes| {
            let index = Self::scene_event_index(arrangement, beat)?;
            arrangement.scene_lane[index].scene = scene;
            Ok(())
        })
    }

    /// Explicitly replace the clips under this marker with its scene's
    /// linked patterns, up to the next marker or arrangement end. One undo
    /// restores all replaced clips. Scene-state edits never call this.
    pub fn arr_scene_patterns_place(&mut self, beat: f64) -> Result<(), String> {
        let beat = finite_beat("Scene event beat", beat)?;
        self.edit_arrangement("Place scene patterns", move |arrangement, scenes| {
            let index = Self::scene_event_index(arrangement, beat)?;
            let (start, end) = Self::scene_event_span(arrangement, index);
            stamp_scene_clips(arrangement, scenes, start, end)
        })
    }

    /// Remove a scene-state marker, preserving all clips.
    pub fn arr_scene_event_remove(&mut self, beat: f64) -> Result<(), String> {
        let beat = finite_beat("Scene event beat", beat)?;
        self.edit_arrangement("Remove scene event", move |arrangement, _scenes| {
            let index = Self::scene_event_index(arrangement, beat)?;
            arrangement.scene_lane.remove(index);
            Ok(())
        })
    }

    fn scene_event_index(arrangement: &ProjectArrangement, beat: f64) -> Result<usize, String> {
        arrangement
            .scene_lane
            .iter()
            .position(|event| event.start_beat == beat)
            .ok_or_else(|| format!("No scene change starts at beat {beat}"))
    }

    // --- whole-arrangement ops ------------------------------------------

    /// Set the arrangement's explicit end beat. Shrinking past the last clip
    /// (or the last scene change) is refused rather than silently dropping
    /// content (spec 15, v1 decision); the UI clamps the handle.
    pub fn arr_set_end(&mut self, end_beat: f64) -> Result<(), String> {
        let end_beat = finite_beat("Arrangement end beat", end_beat)?;
        self.edit_arrangement("Set song end", move |arrangement, _scenes| {
            Self::set_end_in(arrangement, end_beat)
        })
    }

    /// Resize the last scene span's end edge: growing prints its scene's
    /// patterns into the new stretch; shrinking trims every lane at the new
    /// end (those clips belonged to the span being cut) instead of refusing.
    pub fn arr_set_end_placing(&mut self, end_beat: f64) -> Result<(), String> {
        let end_beat = finite_beat("Arrangement end beat", end_beat)?;
        self.edit_arrangement("Resize scene", move |arrangement, scenes| {
            let before = arrangement_scene_spans(arrangement);
            let old_end = arrangement.end_beat;
            if end_beat > 0.0 && end_beat < old_end {
                for track in 0..arrangement.track_lanes.len() {
                    occlude_span(arrangement, scenes, track, end_beat, old_end)?;
                }
                let racks: Vec<u64> = arrangement.rack_lanes.keys().copied().collect();
                for group_id in racks {
                    occlude_rack_span(arrangement, group_id, end_beat, old_end)?;
                }
                arrangement.occlude_scene_push_span(end_beat, old_end)?;
            }
            Self::set_end_in(arrangement, end_beat)?;
            restamp_changed_scene_spans(arrangement, scenes, &before)
        })
    }

    /// `arr_set_end`'s edit on `arrangement`.
    fn set_end_in(arrangement: &mut ProjectArrangement, end_beat: f64) -> Result<(), String> {
        if end_beat <= 0.0 {
            return Err(format!(
                "Arrangement end beat {end_beat} must be greater than zero"
            ));
        }
        let last_clip_end = arrangement
            .track_lanes
            .iter()
            .flatten()
            .map(|clip| clip.end_beat)
            .chain(arrangement.rack_lanes.values().flatten().map(|clip| clip.end_beat))
            .chain(arrangement.push_lane.iter().map(|push| push.end_beat))
            .fold(0.0f64, f64::max);
        if end_beat < last_clip_end {
            return Err(format!(
                "Cannot shorten the arrangement to beat {end_beat}: a clip runs to beat \
                 {last_clip_end}; trim or delete it first"
            ));
        }
        let last_scene_start = arrangement
            .scene_lane
            .last()
            .map(|event| event.start_beat)
            .unwrap_or(0.0);
        if end_beat <= last_scene_start {
            return Err(format!(
                "Cannot shorten the arrangement to beat {end_beat}: a scene change starts at \
                 beat {last_scene_start}; remove it first"
            ));
        }
        arrangement.end_beat = end_beat;
        Ok(())
    }

    /// Enable or disable arrangement looping.
    pub fn arr_set_loop(&mut self, enabled: bool) -> Result<(), String> {
        self.edit_arrangement("Set song loop", move |arrangement, _scenes| {
            arrangement.loop_enabled = enabled;
            Ok(())
        })
    }

    /// Move or resize the loop brace to `[start, end)` (validated by the
    /// arrangement: finite, from beat 0 on, non-empty), turning looping on or
    /// off with it when `enabled` says so (Loop Selection), in one undo step.
    pub fn arr_set_loop_range(
        &mut self,
        start: f64,
        end: f64,
        enabled: Option<bool>,
    ) -> Result<(), String> {
        self.edit_arrangement("Set loop", move |arrangement, _scenes| {
            arrangement.loop_range = Some((start, end));
            if let Some(enabled) = enabled {
                arrangement.loop_enabled = enabled;
            }
            Ok(())
        })
    }

    /// Whether the user is in session mode rather than playing an authored
    /// arrangement: Session view is active, and either manual/scene latching
    /// overrides the arrangement or (while stopped) the arrangement is empty.
    pub fn in_session_without_song(&self) -> bool {
        if self.arrangement_view_visible {
            return false;
        }
        // Audio tracks a session clip plays on count, as `song.manual-latch`
        // (which the loop icon's session look binds) counts them.
        let latched = self.state.arrangement_override_mask() != 0 || self.state.song_scene_latch();
        if self.state.is_playing() {
            latched
        } else {
            latched
                || self
                    .state
                    .with_committed_arrangement(|arr| arr.is_none_or(ProjectArrangement::is_empty))
        }
    }

    /// Snap a `length_beats`-long loop brace around the current song transport
    /// position (using the scheduler lookahead frontier while playing so the
    /// loop end is always strictly ahead of already-scheduled audio) and apply
    /// it to the arrangement.
    pub fn arr_loop_at_playhead(
        &mut self,
        length_beats: f64,
        enabled: Option<bool>,
    ) -> Result<(f64, f64), String> {
        if !length_beats.is_finite() || length_beats <= 0.0 {
            return Err(format!("Loop length {length_beats} must be a positive finite beat count"));
        }
        let beat = if self.state.is_playing() {
            let rendered = self.state.audio_rendered_sample();
            let frontier = rendered.saturating_add(self.state.scheduler_lookahead_samples());
            self.state
                .song_playback()
                .shared()
                .position_beats(frontier)
                .or_else(|| self.state.song_position_beats())
                .unwrap_or(self.arrangement_cursor_beat)
        } else {
            self.arrangement_cursor_beat
        };
        let start = (beat.max(0.0) / length_beats).floor() * length_beats;
        let end = start + length_beats;
        self.arr_set_loop_range(start, end, enabled)?;
        Ok((start, end))
    }

    /// Toggle the transport loop button: turning loop off always leaves the
    /// brace alone; turning it on in session mode (not playing a song) places
    /// a `session_length_beats` loop right where the transport currently sits,
    /// while arrangement mode / song playback keeps the authored loop brace.
    pub fn arr_toggle_transport_loop(&mut self, session_length_beats: f64) -> Result<String, String> {
        let currently_looping = self
            .state
            .with_committed_arrangement(|arr| arr.is_some_and(|arr| arr.loop_enabled));
        if currently_looping {
            self.arr_set_loop(false)?;
            return Ok("Song loop disabled".to_string());
        }
        if self.in_session_without_song() {
            let (start, end) = self.arr_loop_at_playhead(session_length_beats, Some(true))?;
            Ok(format!("Loop from beat {start} to {end}"))
        } else {
            self.arr_set_loop(true)?;
            Ok("Song loop enabled".to_string())
        }
    }

    /// While session looping is already engaged, resize the live loop brace
    /// around the current transport position when the loop length selector
    /// changes. A no-op when not looping in session mode.
    pub fn arr_update_session_loop_length(
        &mut self,
        length_beats: f64,
    ) -> Result<Option<String>, String> {
        let currently_looping = self
            .state
            .with_committed_arrangement(|arr| arr.is_some_and(|arr| arr.loop_enabled));
        if !currently_looping || !self.in_session_without_song() {
            return Ok(None);
        }
        let (start, end) = self.arr_loop_at_playhead(length_beats, None)?;
        Ok(Some(format!("Loop from beat {start} to {end}")))
    }
}

impl App {
    /// Restore the committed arrangement to `target` (undo/redo replay).
    /// Recompiles, so the compiled song is restored with it and the two can
    /// never come back out of step.
    pub(crate) fn restore_committed_arrangement_state(
        &mut self,
        target: &Option<ProjectArrangement>,
    ) -> Result<(), String> {
        self.state
            .set_committed_arrangement(target.clone())
            .map_err(|error| format!("Arrangement history no longer matches the project: {error}"))?;
        self.rebuild_active_song_after_arrangement_edit();
        Ok(())
    }

    /// Re-preflight structural arrangement edits on the control thread and
    /// hand the scheduler an immutable replacement. The scheduler decides
    /// whether the current row is identity-compatible or must remain pending
    /// until its next boundary.
    pub(super) fn rebuild_active_song_after_arrangement_edit(&mut self) {
        if !self.song_playback_authority_active() {
            return;
        }
        let Ok(song) = self.state.preflight_runtime_song() else {
            return;
        };
        if self.state.rebuild_song_playback(std::sync::Arc::clone(&song)).is_ok() {
            self.active_runtime_song = Some(song);
            // A structural remap can change the current row's ordinal without
            // re-entering it. Do not let the old ordinal suppress the next
            // real scheduler-authoritative RowApplied notice.
            self.song_mirrored_row = None;
        }
    }

    /// Shared primitive tail: install the candidate (validating and
    /// recompiling it) and commit exactly one history entry. On any error the
    /// committed arrangement is untouched and no history entry is created.
    pub(super) fn commit_arrangement_edit(
        &mut self,
        label: &'static str,
        before: Option<ProjectArrangement>,
        after: Option<ProjectArrangement>,
    ) -> Result<(), String> {
        self.state.set_committed_arrangement(after.clone())?;
        finish_active_gesture(self);
        let patch = ArrangementStructurePatch { before, after };
        let retained_bytes = patch.retained_bytes();
        self.history
            .commit(label, None, EditPatch::Arrangement(patch), retained_bytes);
        self.rebuild_active_song_after_arrangement_edit();
        Ok(())
    }

    /// Replace the arrangement wholesale (`def-song`, later capture commit).
    pub fn arr_replace(&mut self, arrangement: ProjectArrangement) -> Result<(), String> {
        self.require_song_edit_unlocked()?;
        let before = self.state.committed_arrangement();
        self.commit_arrangement_edit("Replace arrangement", before, Some(arrangement))
    }

    /// Reset the arrangement to empty (empty-arrangement spec 4.3): no scene
    /// events, no clips, the default length. The clip-id allocator is
    /// preserved — ids are never reused within a project. Clearing an
    /// already-empty arrangement is a no-op.
    pub fn arr_clear(&mut self) -> Result<(), String> {
        self.require_song_edit_unlocked()?;
        let before = self.state.committed_arrangement();
        let mut empty = self.empty_arrangement();
        if let Some(before) = &before {
            empty.next_clip_id = before.next_clip_id;
            empty.inherit_audio_sources(before);
        }
        if before.as_ref().is_none_or(|before| *before == empty) {
            return Ok(());
        }
        self.commit_arrangement_edit("Clear arrangement", before, Some(empty))
    }

    /// Lower a declarative row list (`def-song`, spec 8 last paragraph) to an
    /// arrangement and commit it. Clip ids continue from the previous
    /// arrangement's allocator (`next_clip_id` is monotonic within a project
    /// and ids are never reused).
    pub fn arr_replace_rows(
        &mut self,
        rows: Vec<SongRowSpec>,
        end_beat: f64,
        loop_enabled: bool,
    ) -> Result<(), String> {
        self.require_song_edit_unlocked()?;
        let before = self.state.committed_arrangement();
        let next_clip_id = before
            .as_ref()
            .map(|arrangement| arrangement.next_clip_id)
            .unwrap_or(0);
        let mut arrangement = self.state.with_project_scenes(|scenes| {
            lower_row_specs_to_arrangement(
                rows,
                end_beat,
                loop_enabled,
                self.tracks.len(),
                next_clip_id,
                scenes,
            )
        })?;
        // Rows say nothing about audio, scene pushes or the loop brace: those
        // lanes (and the audio sources) and the brace carry over unchanged.
        if let Some(before) = &before {
            arrangement.loop_range = before.loop_range;
            arrangement.audio_lanes = before.audio_lanes.clone();
            arrangement.push_lane = before.push_lane.clone();
            arrangement.inherit_audio_sources(before);
        }
        self.commit_arrangement_edit("Replace arrangement", before, Some(arrangement))
    }
}

/// Validate a declarative row list (`def-song`) exactly as the retired
/// `song_replace` primitive did, then lower it to lanes with
/// `lower_rows_to_arrangement`.
///
/// What lives here is the *declarative* input contract: `SongRowSpec` is
/// unvalidated caller data, while the lowering assumes everything
/// `ProjectSong::validate` guarantees. Each check below is a verbatim port of
/// the row path's, message included, so a definition the row path refused is
/// refused identically here.
fn lower_row_specs_to_arrangement<C: crate::sequencer::ArrangementContext>(
    rows: Vec<SongRowSpec>,
    end_beat: f64,
    loop_enabled: bool,
    track_count: usize,
    next_clip_id: u64,
    ctx: &C,
) -> Result<ProjectArrangement, String> {
    if rows.is_empty() {
        return Err(
            "def-song requires at least one row; use song-clear to remove the arrangement"
                .to_string(),
        );
    }
    let mut rows = rows;
    for row in &rows {
        if !row.start_beat.is_finite() || row.start_beat < 0.0 {
            return Err(format!(
                "Song row start beat must be a finite, non-negative beat (got {})",
                row.start_beat
            ));
        }
    }
    for row in &mut rows {
        row.overrides.sort_by_key(|over| over.track);
        for pair in row.overrides.windows(2) {
            if pair[0].track == pair[1].track {
                return Err(format!(
                    "More than one override was given for track {}",
                    pair[0].track + 1
                ));
            }
        }
    }
    rows.sort_by(|a, b| {
        a.start_beat
            .partial_cmp(&b.start_beat)
            .expect("row start beats are finite")
    });
    for (idx, pair) in rows.windows(2).enumerate() {
        if pair[0].scene == pair[1].scene && pair[0].overrides == pair[1].overrides {
            return Err(format!(
                "Song rows {} and {} contain identical launch states; \
                 normalization removes the redundant later row",
                idx + 1,
                idx + 2
            ));
        }
    }

    // Row ids are irrelevant to the lowering (clips get their own identity),
    // so the placeholder id below is never read.
    let rows: Vec<ProjectSongRow> = rows
        .into_iter()
        .map(|spec| ProjectSongRow {
            id: SongRowId(0),
            start_beat: spec.start_beat,
            scene: Some(spec.scene),
            overrides: spec.overrides,
            rack_clips: Vec::new(),
        })
        .collect();
    lower_rows_to_arrangement(&rows, end_beat, loop_enabled, track_count, next_clip_id, ctx)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::app::edit::{redo, undo};
    use crate::app::history::HistoryReplay;
    use crate::app::AudioBuses;
    use crate::audiograph::LiveGraphPtr;
    use crate::recorder::MasterRecorder;
    use crate::sequencer::{
        compile_arrangement, default_empty_effect_chain, ArrClip, ClipId, LaneSource, PatternId,
        PatternSnapshot, ProjectSong, ProjectSongRow, ProjectSongTrackOverride, SceneEvent,
        SequencerState, SongRowId,
    };

    /// Two-track app with three scenes; per-track pattern-pool ids are 1..=3
    /// with scene j's cell holding PatternId(j + 1). Every pattern is the
    /// default 16 sixteenth-note steps, so a pattern is four beats long.
    fn test_app() -> App {
        let state = SequencerState::new(2, vec![default_empty_effect_chain(), default_empty_effect_chain()]);
        state.replace_pattern_repository(
            vec![
                PatternSnapshot::new_default(2, &[]),
                PatternSnapshot::new_default(2, &[]),
                PatternSnapshot::new_default(2, &[]),
            ],
            0,
        );
        let (keyboard_tx, _keyboard_rx) = std::sync::mpsc::channel();
        let mut app = App::new(
            Arc::new(state),
            LiveGraphPtr(std::ptr::null_mut()),
            44_100,
            AudioBuses {
                bus_l_id: 0,
                bus_r_id: 0,
                default_bus_nodes: Vec::new(),
                bus_effect_runtime: Arc::new(Mutex::new(Arc::new(Vec::new()))),
                reverb_bus_id: 0,
                reverb_node_id: 0,
            },
            Arc::new(MasterRecorder::new(44_100, 2)),
            keyboard_tx,
        );
        app.tracks = vec!["Track 1".to_string(), "Track 2".to_string()];
        app.track_registry = crate::sequencer::TrackRegistry::for_legacy_track_count(2).unwrap();
        app
    }

    fn ov(track: usize, pattern_id: u64) -> ProjectSongTrackOverride {
        ProjectSongTrackOverride::new(track, Some(pattern_id))
    }

    fn spec(start_beat: f64, scene: usize, overrides: Vec<ProjectSongTrackOverride>) -> SongRowSpec {
        SongRowSpec {
            start_beat,
            scene,
            overrides,
        }
    }

    /// Compile `arrangement` the way `set_committed_arrangement` does.
    fn compiled(app: &App, arrangement: &ProjectArrangement) -> ProjectSong {
        compile_arrangement(arrangement, &app.state.capture_project_scenes())
            .expect("arrangement compiles")
    }

    /// The invariant `set_committed_arrangement` exists to hold (spec 7).
    #[track_caller]
    fn assert_song_matches_arrangement(app: &App) {
        match app.state.committed_arrangement() {
            Some(arrangement) => assert_eq!(
                app.state.committed_song(),
                Some(compiled(app, &arrangement)),
                "the committed song must be the compiled arrangement"
            ),
            None => assert_eq!(app.state.committed_song(), None),
        }
    }

    #[test]
    fn set_committed_arrangement_installs_the_compiled_song_and_bumps_the_revision() {
        let app = test_app();
        let arrangement = ProjectArrangement {
            scene_lane: vec![SceneEvent {
                start_beat: 0.0,
                scene: 0,
            }],
            track_lanes: vec![vec![ArrClip::new(ClipId(0), 4.0, 8.0, Some(2))], Vec::new()],
            rack_lanes: std::collections::BTreeMap::new(),
            end_beat: 16.0,
            loop_enabled: true,
            loop_range: None,
            next_clip_id: 1,
        audio_lanes: Vec::new(),
        audio_sources: std::collections::BTreeMap::new(),
        next_audio_source_id: 0,
        push_lane: Vec::new(),
        };
        let revision = app.state.committed_song_revision();
        app.state
            .set_committed_arrangement(Some(arrangement.clone()))
            .expect("arrangement installs");
        assert_eq!(app.state.committed_arrangement(), Some(arrangement.clone()));
        assert_eq!(
            app.state.committed_song(),
            Some(compiled(&app, &arrangement))
        );
        assert!(app.state.committed_song_revision() > revision);

        // Clearing clears both.
        app.state
            .set_committed_arrangement(None)
            .expect("clearing always succeeds");
        assert_eq!(app.state.committed_arrangement(), None);
        assert_eq!(app.state.committed_song(), None);
    }

    /// A compile failure must install nothing: song and arrangement can never
    /// be left disagreeing.
    #[test]
    fn set_committed_arrangement_installs_nothing_when_the_compile_fails() {
        let app = test_app();
        let good = ProjectArrangement::new(2, 16.0);
        app.state
            .set_committed_arrangement(Some(good.clone()))
            .expect("empty arrangement installs");
        let song = app.state.committed_song();

        let mut bad = good.clone();
        bad.scene_lane[0].scene = 9; // no such scene
        let error = app
            .state
            .set_committed_arrangement(Some(bad))
            .expect_err("an invalid arrangement must be rejected");
        assert!(error.contains("references scene 10"), "{error}");
        assert_eq!(app.state.committed_arrangement(), Some(good));
        assert_eq!(app.state.committed_song(), song);
    }

    #[test]
    fn arrangement_edit_repairs_lanes_missing_for_already_appended_tracks() {
        let mut app = test_app();
        let mut arrangement = ProjectArrangement::new(2, 16.0);
        arrangement.scene_lane.push(SceneEvent {
            start_beat: 8.0,
            scene: 1,
        });
        app.state
            .set_committed_arrangement(Some(arrangement))
            .expect("two-track arrangement");

        // Reproduce the regression state: project topology grew from two
        // tracks to four while the committed arrangement stayed at two lanes.
        app.state.replace_pattern_repository(
            vec![
                PatternSnapshot::new_default(4, &[]),
                PatternSnapshot::new_default(4, &[]),
                PatternSnapshot::new_default(4, &[]),
            ],
            0,
        );
        app.tracks.extend(["Track 3".to_string(), "Track 4".to_string()]);
        app.track_registry =
            crate::sequencer::TrackRegistry::for_legacy_track_count(4).unwrap();

        app.arr_set_loop(true)
            .expect("the edit boundary repairs missing arrangement lanes");

        let arrangement = app.state.committed_arrangement().expect("arrangement");
        assert_eq!(arrangement.track_lanes.len(), 4);
        for track in 2..4 {
            assert_eq!(
                arrangement.track_lanes[track]
                    .iter()
                    .map(|clip| (clip.start_beat, clip.end_beat, clip.pattern_id))
                    .collect::<Vec<_>>(),
                vec![(0.0, 8.0, Some(1)), (8.0, 16.0, Some(2))]
            );
        }
        assert!(arrangement.loop_enabled);
        assert_song_matches_arrangement(&app);
    }

    /// The row model is compiled output, not an authoring path: installing a
    /// song directly (project reset, playback tests) must not leave an
    /// arrangement standing that did not compile to it.
    #[test]
    fn set_committed_song_clears_the_arrangement() {
        let app = test_app();
        app.state
            .set_committed_arrangement(Some(ProjectArrangement::new(2, 16.0)))
            .expect("arrangement installs");
        let song = ProjectSong {
            rows: vec![ProjectSongRow {
                id: SongRowId(0),
                start_beat: 0.0,
                scene: Some(0),
                overrides: vec![ov(0, 2)],
                rack_clips: Vec::new(),
            }],
            end_beat: 16.0,
            loop_enabled: false,
            loop_range: None,
            next_row_id: 1,
        };
        app.state.set_committed_song(Some(song.clone()));
        assert_eq!(app.state.committed_song(), Some(song));
        assert_eq!(
            app.state.committed_arrangement(),
            None,
            "a directly installed song can never be the compile of a stored arrangement"
        );

        app.state.set_committed_song(None);
        assert_eq!(app.state.committed_song(), None);
        assert_eq!(app.state.committed_arrangement(), None);
    }

    #[test]
    fn arr_replace_and_clear_commit_one_entry_each_and_undo_restores_both() {
        let mut app = test_app();
        let arrangement = ProjectArrangement {
            scene_lane: vec![
                SceneEvent {
                    start_beat: 0.0,
                    scene: 0,
                },
                SceneEvent {
                    start_beat: 8.0,
                    scene: 1,
                },
            ],
            track_lanes: vec![vec![ArrClip::new(ClipId(0), 2.0, 6.0, Some(3))], Vec::new()],
            rack_lanes: std::collections::BTreeMap::new(),
            end_beat: 16.0,
            loop_enabled: false,
            loop_range: None,
            next_clip_id: 1,
        audio_lanes: Vec::new(),
        audio_sources: std::collections::BTreeMap::new(),
        next_audio_source_id: 0,
        push_lane: Vec::new(),
        };
        let depth = app.history.undo_len();
        app.arr_replace(arrangement.clone()).expect("arr_replace");
        assert_eq!(app.history.undo_len(), depth + 1, "exactly one entry");
        let song = app.state.committed_song().expect("compiled song installed");
        assert_song_matches_arrangement(&app);

        app.arr_clear().expect("arr_clear");
        // Clearing resets to the EMPTY arrangement, never to "no
        // arrangement" (empty-arrangement spec 4.3). The clip-id allocator
        // survives the clear: ids are never reused within a project.
        let mut cleared = ProjectArrangement::empty(2);
        cleared.next_clip_id = 1;
        assert_eq!(app.state.committed_arrangement(), Some(cleared.clone()));
        let cleared_song = app.state.committed_song().expect("empty still compiles");
        assert_eq!(cleared_song.rows.len(), 1, "one silent row");
        assert_eq!(cleared_song.rows[0].scene, None);

        assert!(matches!(undo(&mut app), HistoryReplay::Applied(_)), "undo the clear");
        assert_eq!(app.state.committed_arrangement(), Some(arrangement.clone()));
        assert_eq!(app.state.committed_song(), Some(song.clone()));

        assert!(matches!(undo(&mut app), HistoryReplay::Applied(_)), "undo the replace");
        assert_eq!(app.state.committed_arrangement(), None);
        assert_eq!(app.state.committed_song(), None);

        assert!(matches!(redo(&mut app), HistoryReplay::Applied(_)), "redo the replace");
        assert_eq!(app.state.committed_arrangement(), Some(arrangement));
        assert_eq!(app.state.committed_song(), Some(song));
        assert_song_matches_arrangement(&app);

        assert!(matches!(redo(&mut app), HistoryReplay::Applied(_)), "redo the clear");
        assert_eq!(app.state.committed_arrangement(), Some(cleared));
    }

    #[test]
    fn arr_clear_on_an_empty_project_is_a_no_op_without_a_history_entry() {
        let mut app = test_app();
        let depth = app.history.undo_len();
        app.arr_clear().expect("clearing nothing is a no-op");
        assert_eq!(app.history.undo_len(), depth);
    }

    #[test]
    fn arrangement_primitives_are_rejected_while_song_editing_is_locked() {
        let mut app = test_app();
        app.song_transport_mode =
            crate::app::song_transport::SongTransportMode::ArrangementCapture;
        let error = app
            .arr_replace(ProjectArrangement::new(2, 16.0))
            .expect_err("locked");
        assert_eq!(error, crate::app::song_edit::SONG_EDITS_LOCKED_ERROR);
        let error = app.arr_clear().expect_err("locked");
        assert_eq!(error, crate::app::song_edit::SONG_EDITS_LOCKED_ERROR);
        let error = app
            .arr_replace_rows(vec![spec(0.0, 0, Vec::new())], 16.0, false)
            .expect_err("locked");
        assert_eq!(error, crate::app::song_edit::SONG_EDITS_LOCKED_ERROR);
        assert_eq!(app.state.committed_arrangement(), None);
    }

    /// The `def-song` contract (spec 8): lowering the declarative rows and
    /// compiling the result must reproduce what the row path SOUNDED like —
    /// same beats, same scenes, same per-track resolution.
    ///
    /// Raw override lists are deliberately no longer comparable: the row model
    /// left an unmentioned lane to be resolved from the row's scene cell,
    /// while the lane model stamps that cell as a clip and compiles it to an
    /// explicit override. Both play the same pattern at the same phase, which
    /// is what these fixtures assert.
    /// The `ProjectSong` the declarative rows describe verbatim — what the
    /// retired row primitive built: sorted by start beat, overrides in
    /// canonical track order, ids positional.
    fn song_from_specs(rows: &[SongRowSpec], end_beat: f64, loop_enabled: bool) -> ProjectSong {
        let mut sorted = rows.to_vec();
        sorted.sort_by(|a, b| {
            a.start_beat
                .partial_cmp(&b.start_beat)
                .expect("row start beats are finite")
        });
        ProjectSong {
            rows: sorted
                .into_iter()
                .enumerate()
                .map(|(idx, spec)| {
                    let mut overrides = spec.overrides;
                    overrides.sort_by_key(|over| over.track);
                    ProjectSongRow {
                        id: SongRowId(idx as u64),
                        start_beat: spec.start_beat,
                        scene: Some(spec.scene),
                        overrides,
                        rack_clips: Vec::new(),
                    }
                })
                .collect(),
            end_beat,
            loop_enabled,
            loop_range: None,
            next_row_id: rows.len() as u64,
        }
    }

    /// What one row resolves each track to at its own start beat, under the
    /// PLAYBACK rule in `preflight_runtime_song`: the override if there is
    /// one, else the row's scene cell at phase 0.
    fn row_resolution(
        app: &App,
        row: &ProjectSongRow,
        track_count: usize,
    ) -> Vec<Option<(u64, f64)>> {
        app.state.with_project_scenes(|scenes| {
            (0..track_count)
                .map(|track| match row.overrides.iter().find(|over| over.track == track) {
                    Some(over) => over.pattern_id.map(|id| (id, over.offset_steps)),
                    None => row
                        .scene
                        .and_then(|scene| {
                            crate::sequencer::SongCompileContext::song_scene_cell(
                                scenes, scene, track,
                            )
                        })
                        .map(|id| (id, 0.0)),
                })
                .collect()
        })
    }

    #[track_caller]
    fn assert_def_song_round_trips(rows: Vec<SongRowSpec>, end_beat: f64, loop_enabled: bool) {
        let from_rows = song_from_specs(&rows, end_beat, loop_enabled);

        let mut arr_app = test_app();
        arr_app
            .arr_replace_rows(rows, end_beat, loop_enabled)
            .expect("arr_replace_rows succeeds");
        let from_lanes = arr_app.state.committed_song().expect("compiled song");

        // Row ids are positional in the compiled model and allocated by the
        // row path, so compare everything else field by field.
        assert_eq!(from_lanes.end_beat, from_rows.end_beat);
        assert_eq!(from_lanes.loop_enabled, from_rows.loop_enabled);
        let lanes: Vec<_> = from_lanes
            .rows
            .iter()
            .map(|row| (row.start_beat, row.scene, row_resolution(&arr_app, row, 2)))
            .collect();
        let rows: Vec<_> = from_rows
            .rows
            .iter()
            .map(|row| (row.start_beat, row.scene, row_resolution(&arr_app, row, 2)))
            .collect();
        assert_eq!(
            lanes, rows,
            "def-song must compile back to the same audible song"
        );
    }

    #[test]
    fn def_song_lowering_round_trips_to_the_row_path_song() {
        // Scene changes only.
        assert_def_song_round_trips(
            vec![
                spec(0.0, 0, Vec::new()),
                spec(4.0, 1, Vec::new()),
                spec(8.0, 2, Vec::new()),
            ],
            16.0,
            true,
        );
        // Overrides that persist across rows, are dropped, and go explicitly
        // empty — every boundary is a whole number of four-beat patterns, so
        // no backdrop phase is materialized.
        assert_def_song_round_trips(
            vec![
                spec(0.0, 0, Vec::new()),
                spec(16.0, 0, vec![ov(0, 2)]),
                spec(24.0, 0, vec![ov(0, 2), ProjectSongTrackOverride::new(1, None)]),
                spec(32.0, 0, vec![ProjectSongTrackOverride::new(1, None)]),
                spec(40.0, 0, Vec::new()),
            ],
            48.0,
            false,
        );
        // A scene that repeats after a change is a second scene event.
        assert_def_song_round_trips(
            vec![
                spec(0.0, 0, Vec::new()),
                spec(8.0, 1, vec![ov(1, 3)]),
                spec(16.0, 0, vec![ov(1, 3)]),
            ],
            24.0,
            false,
        );
    }

    /// The clip merge rule: a repeated override merges into the open clip
    /// only when the clip would compile to exactly that override, so a
    /// re-anchored (retriggering) row stays a row.
    #[test]
    fn def_song_lowering_merges_phase_continuous_rows_and_splits_retriggers() {
        // Patterns are four beats; rows eight beats apart, so the open clip's
        // phase at the second row is 0 — exactly the declared override, so
        // the two rows are one clip. (The rows differ by scene because the
        // row model rejects adjacent identical launch states.)
        let mut app = test_app();
        app.arr_replace_rows(
            vec![
                spec(0.0, 0, vec![ov(0, 2)]),
                spec(8.0, 1, vec![ov(0, 2)]),
                spec(16.0, 1, Vec::new()),
            ],
            24.0,
            false,
        )
        .expect("lowers");
        let arrangement = app.state.committed_arrangement().expect("arrangement");
        // One DECLARED clip spanning both rows, then the clip the scene event
        // at beat 8 stamped, surviving where the declared run ended.
        assert_eq!(
            lane(&app, 0),
            vec![(0.0, 16.0, Some(2), 0.0), (16.0, 24.0, Some(2), 0.0)],
            "phase-continuous rows merge into one clip: {:?}",
            arrangement.track_lanes[0]
        );

        // Two beats apart the pattern is mid-cycle, so re-declaring it at
        // offset 0 is a retrigger and must stay two clips. (The rows differ
        // by scene: the row model rejects adjacent identical launch states,
        // and so does the lowering.)
        let rows = vec![
            spec(0.0, 0, vec![ov(0, 2)]),
            spec(2.0, 1, vec![ov(0, 2)]),
            spec(16.0, 1, Vec::new()),
        ];
        let mut app = test_app();
        app.arr_replace_rows(rows.clone(), 24.0, false)
            .expect("lowers");
        let arrangement = app.state.committed_arrangement().expect("arrangement");
        assert_eq!(
            lane(&app, 0),
            vec![
                // the retrigger stays its own clip, re-anchored at step 0 ...
                (0.0, 2.0, Some(2), 0.0),
                (2.0, 16.0, Some(2), 0.0),
                // ... and past it the scene-1 stamp shows through. It was
                // stamped free-run at beat 2 (8 steps) and left-trimmed to
                // beat 16, so 8 + 56 == 64 steps == step 0: beat 16 is on the
                // global grid, and the stamp is locked to it.
                (16.0, 24.0, Some(2), 0.0),
            ],
            "a retrigger keeps its own clip: {:?}",
            arrangement.track_lanes[0]
        );
        let _ = rows;
    }

    /// A def-song whose scene changes land off the pattern grid still leaves
    /// every stamped clip GRID-LOCKED: the phase at any beat is
    /// `steps(beat) mod L`, so scene 1 launching at beat 2 does not shift the
    /// rhythm of the lanes it stamps.
    #[test]
    fn def_song_lowering_keeps_stamped_clips_grid_locked() {
        let rows = vec![
            spec(0.0, 0, vec![ov(0, 2)]),
            spec(2.0, 1, vec![ov(0, 2)]),
            spec(16.0, 1, Vec::new()),
        ];
        let mut app = test_app();
        app.arr_replace_rows(rows, 24.0, false).expect("lowers");
        let song = app.state.committed_song().expect("compiled song");
        let last = song.rows.last().expect("a row at beat 16");
        assert_eq!(last.start_beat, 16.0);
        // Beat 16 is 64 steps on the global grid, and 64 mod 16 == 0: both
        // lanes are exactly on a pattern boundary there, regardless of the
        // scene change having landed at beat 2.
        assert_eq!(
            last.overrides
                .iter()
                .map(|over| (over.track, over.pattern_id, over.offset_steps))
                .collect::<Vec<_>>(),
            vec![(0, Some(2), 0.0), (1, Some(2), 0.0)]
        );
        assert_song_matches_arrangement(&app);
    }

    #[test]
    fn def_song_lowering_rejects_rows_at_or_past_the_end_beat() {
        let mut app = test_app();
        let rows = vec![spec(0.0, 0, Vec::new()), spec(100.0, 1, vec![ov(0, 2)])];
        let error = app
            .arr_replace_rows(rows, 50.0, false)
            .expect_err("a row past the end must be rejected, not silently dropped");
        assert!(error.contains("greater than the last row's start beat"), "{error}");
        assert_eq!(app.state.committed_arrangement(), None);
    }

    /// The row model rejects adjacent identical launch states; the lowering
    /// must reject exactly the same definitions.
    #[test]
    fn def_song_lowering_rejects_adjacent_identical_rows() {
        let mut app = test_app();
        let error = app
            .arr_replace_rows(
                vec![spec(0.0, 0, vec![ov(0, 2)]), spec(2.0, 0, vec![ov(0, 2)])],
                16.0,
                false,
            )
            .expect_err("identical adjacent rows are rejected");
        assert!(error.contains("identical launch states"), "{error}");
        assert_eq!(app.state.committed_arrangement(), None);
    }

    #[test]
    fn def_song_lowering_collapses_the_scene_lane_to_actual_changes() {
        let mut app = test_app();
        app.arr_replace_rows(
            vec![
                spec(0.0, 0, Vec::new()),
                spec(8.0, 0, vec![ov(0, 2)]),
                spec(16.0, 1, vec![ov(0, 2)]),
                spec(24.0, 1, Vec::new()),
            ],
            32.0,
            false,
        )
        .expect("lowers");
        let arrangement = app.state.committed_arrangement().expect("arrangement");
        assert_eq!(
            arrangement
                .scene_lane
                .iter()
                .map(|event| (event.start_beat, event.scene))
                .collect::<Vec<_>>(),
            vec![(0.0, 0), (16.0, 1)],
            "one event per scene *change*, not one per row"
        );
        assert_song_matches_arrangement(&app);
    }

    #[test]
    fn def_song_lowering_rejects_duplicate_track_overrides() {
        let mut app = test_app();
        let error = app
            .arr_replace_rows(
                vec![spec(0.0, 0, vec![ov(0, 2), ov(0, 3)])],
                16.0,
                false,
            )
            .expect_err("duplicate overrides are rejected");
        assert!(error.contains("More than one override"), "{error}");
        assert_eq!(app.state.committed_arrangement(), None);
    }

    #[test]
    fn def_song_lowering_continues_the_clip_id_allocator() {
        let mut app = test_app();
        app.arr_replace_rows(
            vec![spec(0.0, 0, vec![ov(0, 2)]), spec(2.0, 0, Vec::new())],
            16.0,
            false,
        )
        .expect("lowers");
        let first = app.state.committed_arrangement().expect("arrangement");
        assert!(first.next_clip_id > 0, "the lowering allocated ids");
        app.arr_replace_rows(
            vec![spec(0.0, 0, vec![ov(1, 2)]), spec(2.0, 0, Vec::new())],
            16.0,
            false,
        )
        .expect("lowers again");
        let second = app.state.committed_arrangement().expect("arrangement");
        assert!(
            second.next_clip_id > first.next_clip_id,
            "the allocator only ever moves forward"
        );
        assert!(
            second
                .track_lanes
                .iter()
                .flatten()
                .all(|clip| clip.id.0 >= first.next_clip_id),
            "ids are never reused across lowerings: {:?}",
            second.track_lanes
        );
    }
    // --- clip + scene primitives (spec 8) -------------------------------

    /// A two-track app holding one scene event and, on track 0, the clips
    /// `[0,4)` P1 and `[8,16)` P2 — a lane with a gap in the middle, which
    /// is where the interesting truncation cases live.
    fn app_with_clips() -> App {
        let mut app = test_app();
        let mut arrangement = ProjectArrangement::new(2, 32.0);
        for (start, end, pattern) in [(0.0, 4.0, 1u64), (8.0, 16.0, 2)] {
            let id = arrangement.allocate_clip_id().expect("clip id");
            arrangement.track_lanes[0].push(ArrClip::new(id, start, end, Some(pattern)));
        }
        app.arr_replace(arrangement).expect("arrangement installs");
        app
    }

    /// The id of the clip covering `beat` on `track`. Tests address clips
    /// positionally for convenience; the UI addresses them by id (spec 12).
    fn clip_at(app: &App, track: usize, beat: f64) -> ClipId {
        app.state
            .committed_arrangement()
            .expect("arrangement")
            .track_lanes[track]
            .iter()
            .find(|clip| clip.contains(beat))
            .unwrap_or_else(|| panic!("no clip covers beat {beat} on track {track}"))
            .id
    }

    fn lane(app: &App, track: usize) -> Vec<(f64, f64, Option<u64>, f64)> {
        app.state
            .committed_arrangement()
            .expect("arrangement")
            .track_lanes[track]
            .iter()
            .map(|clip| (clip.start_beat, clip.end_beat, clip.pattern_id, clip.offset_steps))
            .collect()
    }

    /// The phase (in steps) the COMMITTED SONG puts `track` at on `beat`.
    /// The fixture's patterns are all 16 steps at four steps per beat, so the
    /// arithmetic is spelled out rather than borrowed from the compiler.
    fn phase_at(app: &App, track: usize, beat: f64) -> f64 {
        let song = app.state.committed_song().expect("committed song");
        let row = song
            .rows
            .iter()
            .rev()
            .find(|row| row.start_beat <= beat)
            .expect("a row governs every beat");
        let over = row
            .overrides
            .iter()
            .find(|over| over.track == track)
            .expect("every lane states its resolution");
        assert!(over.pattern_id.is_some(), "the fixture uses pattern clips");
        (over.offset_steps + (beat - row.start_beat) * 4.0).rem_euclid(16.0)
    }

    fn scene_lane(app: &App) -> Vec<(f64, usize)> {
        app.state
            .committed_arrangement()
            .expect("arrangement")
            .scene_lane
            .iter()
            .map(|event| (event.start_beat, event.scene))
            .collect()
    }

    /// Every primitive is exactly one history entry, and undo restores BOTH
    /// the arrangement and the compiled song (they can never drift apart).
    #[track_caller]
    fn assert_one_entry_and_undoable(app: &mut App, run: impl FnOnce(&mut App)) {
        let arrangement_before = app.state.committed_arrangement();
        let song_before = app.state.committed_song();
        let depth = app.history.undo_len();
        run(app);
        assert_eq!(app.history.undo_len(), depth + 1, "exactly one history entry");
        let arrangement_after = app.state.committed_arrangement();
        let song_after = app.state.committed_song();
        assert_ne!(arrangement_after, arrangement_before, "the edit did something");
        assert_song_matches_arrangement(app);

        assert!(matches!(undo(app), HistoryReplay::Applied(_)));
        assert_eq!(app.state.committed_arrangement(), arrangement_before);
        assert_eq!(app.state.committed_song(), song_before);
        assert!(matches!(redo(app), HistoryReplay::Applied(_)));
        assert_eq!(app.state.committed_arrangement(), arrangement_after);
        assert_eq!(app.state.committed_song(), song_after);
    }

    #[test]
    fn pattern_placement_is_linked_atomic_and_rejects_overlap() {
        let mut app = test_app();
        app.state.set_committed_arrangement(Some(app.empty_arrangement())).unwrap();
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_pattern_place(0, PatternId(1), 8.0).unwrap();
        });
        let arrangement = app.state.committed_arrangement().unwrap();
        let clip = &arrangement.track_lanes[0][0];
        assert_eq!(clip.pattern_id, Some(1));
        assert_eq!(clip.take_id, None);
        assert_eq!((clip.start_beat, clip.end_beat), (8.0, 12.0));
        let depth = app.history.undo_len();
        assert!(app.arr_pattern_place(0, PatternId(1), 10.0).is_err());
        assert!(app.arr_pattern_place(0, PatternId(999), 20.0).is_err());
        assert!(app.arr_pattern_place(0, PatternId(1), f64::NAN).is_err());
        assert_eq!(app.history.undo_len(), depth);
        assert_eq!(app.state.committed_arrangement(), Some(arrangement));
        app.arr_pattern_place(0, PatternId(1), 12.0).unwrap();
        let arrangement = app.state.committed_arrangement().unwrap();
        assert!(arrangement.track_lanes[0].iter().all(|clip| clip.pattern_id == Some(1)));
    }

    #[test]
    fn clip_create_lands_in_the_gap_as_one_entry() {
        let mut app = app_with_clips();
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_clip_create(0, 4.0, 8.0, LaneSource::Pattern(PatternId(3)), 0.0)
                .expect("clip creates");
        });
        assert_eq!(
            lane(&app, 0),
            vec![
                (0.0, 4.0, Some(1), 0.0),
                (4.0, 8.0, Some(3), 0.0),
                (8.0, 16.0, Some(2), 0.0),
            ]
        );
    }

    /// Spec 14, locked: the incoming clip always wins. One create exercises
    /// all four truncation cases at once.
    #[test]
    fn clip_create_truncates_everything_it_lands_on() {
        let mut app = test_app();
        let mut arrangement = ProjectArrangement::new(2, 64.0);
        for (start, end) in [(0.0, 8.0), (8.0, 12.0), (12.0, 16.0), (16.0, 32.0)] {
            let id = arrangement.allocate_clip_id().expect("clip id");
            arrangement.track_lanes[0].push(ArrClip::new(id, start, end, Some(1)));
        }
        app.arr_replace(arrangement).expect("installs");

        app.arr_clip_create(0, 6.0, 20.0, LaneSource::Pattern(PatternId(3)), 0.0)
            .expect("clip creates");
        assert_eq!(
            lane(&app, 0),
            vec![
                // right-trimmed at the incoming start (anchor untouched)
                (0.0, 6.0, Some(1), 0.0),
                (6.0, 20.0, Some(3), 0.0),
                // left-trimmed at the incoming end; 4 beats == 16 steps,
                // which wraps to 0 in the 16-step pattern
                (20.0, 32.0, Some(1), 0.0),
            ],
            "the two fully covered clips are gone, the edges trimmed"
        );
    }

    /// A create landing strictly inside one clip splits it around itself,
    /// and the right fragment re-stamps its phase.
    #[test]
    fn clip_create_splits_a_clip_it_lands_inside() {
        let mut app = test_app();
        let mut arrangement = ProjectArrangement::new(2, 32.0);
        let id = arrangement.allocate_clip_id().expect("clip id");
        arrangement.track_lanes[0].push(ArrClip::new(id, 0.0, 16.0, Some(1)));
        app.arr_replace(arrangement).expect("installs");

        app.arr_clip_create(0, 6.0, 10.0, LaneSource::Pattern(PatternId(3)), 0.0)
            .expect("clip creates");
        assert_eq!(
            lane(&app, 0),
            vec![
                (0.0, 6.0, Some(1), 0.0),
                (6.0, 10.0, Some(3), 0.0),
                // 10 beats == 40 steps, 40 mod 16 == 8
                (10.0, 16.0, Some(1), 8.0),
            ]
        );
    }

    #[test]
    fn clip_delete_removes_one_object_and_leaves_the_rest() {
        let mut app = app_with_clips();
        let id = clip_at(&app, 0, 8.0);
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_clip_delete(id).expect("clip deletes");
        });
        assert_eq!(lane(&app, 0), vec![(0.0, 4.0, Some(1), 0.0)]);
        let error = app.arr_clip_delete(id).expect_err("already gone");
        assert!(error.contains("does not exist"), "{error}");
    }

    /// Takes spec 7.4: a move is RIGID — same length, same offset, so the
    /// clip plays exactly the same music somewhere else.
    #[test]
    fn clip_move_is_rigid_and_truncates_what_it_lands_on() {
        let mut app = app_with_clips();
        let id = clip_at(&app, 0, 8.0);
        app.arr_clip_resize(id, 8.0, 16.0).expect("no-op resize");
        // Give it a nonzero anchor so rigidity is observable.
        app.arr_clip_split(id, 10.0).expect("split");
        let right = clip_at(&app, 0, 10.0);
        assert_eq!(lane(&app, 0)[2], (10.0, 16.0, Some(2), 8.0));

        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_clip_move(right, 2.0).expect("clip moves");
        });
        assert_eq!(
            lane(&app, 0),
            vec![
                // the [0,4) clip is right-trimmed by the arrival
                (0.0, 2.0, Some(1), 0.0),
                (2.0, 8.0, Some(2), 8.0),
                (8.0, 10.0, Some(2), 0.0),
            ],
            "the moved clip keeps its length and its offset"
        );
    }

    /// Spec 8: a left trim re-stamps the phase (the clip keeps playing what
    /// it played there); the right edge is pure occlusion.
    #[test]
    fn clip_resize_restamps_the_left_edge_and_occludes_the_right() {
        let mut app = app_with_clips();
        let id = clip_at(&app, 0, 8.0);
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_clip_resize(id, 10.0, 14.0).expect("clip resizes");
        });
        // 2 beats into the clip == 8 sixteenth steps.
        assert_eq!(lane(&app, 0)[1], (10.0, 14.0, Some(2), 8.0));

        // Growing left runs the same arithmetic backwards, and growing right
        // truncates the neighbour it eats into.
        app.arr_clip_resize(id, 2.0, 20.0).expect("clip grows");
        assert_eq!(
            lane(&app, 0),
            vec![(0.0, 2.0, Some(1), 0.0), (2.0, 20.0, Some(2), 8.0)],
            "8 beats back == -32 steps, and 8 - 32 wraps to 8 in 16 steps"
        );
    }

    /// The right edge of a take clip is a LENGTH ask: a one-shot resize past
    /// the playable end grows the take's linear axis with silence instead of
    /// clamping (the coalesced panel pickers still clamp — covered in
    /// `take_edit`).
    #[test]
    fn clip_resize_grows_a_take_past_its_playable_length() {
        let mut app = test_app();
        let chunk = app
            .state
            .with_project_scenes(|scenes| scenes.track_pools[0].get(PatternId(1)))
            .expect("pool pattern");
        // 40 steps at four per beat == 10 beats of content.
        let take = app
            .state
            .register_track_take(0, Some("Take".to_string()), vec![chunk], 40, None)
            .expect("take registers");
        let mut arrangement = ProjectArrangement::new(2, 64.0);
        let id = arrangement.allocate_clip_id().expect("clip id");
        arrangement.track_lanes[0].push(ArrClip::new_take(id, 0.0, 4.0, take.0, 0.0));
        app.arr_replace(arrangement).expect("installs");

        app.arr_clip_resize(id, 0.0, 32.0).expect("clip grows");
        assert_eq!(
            app.state.committed_arrangement().unwrap().track_lanes[0][0].end_beat,
            32.0,
            "the drag asked for length, so the take grew to cover it"
        );
        assert_eq!(
            app.state.track_take(0, take).expect("take").total_len_steps,
            128,
            "32 beats at four steps per beat"
        );
    }

    #[test]
    fn clip_split_keeps_the_music_uninterrupted() {
        let mut app = app_with_clips();
        let id = clip_at(&app, 0, 8.0);
        let depth = app.history.undo_len();
        let right = app.arr_clip_split(id, 10.0).expect("clip splits");
        assert_eq!(app.history.undo_len(), depth + 1, "exactly one entry");
        assert_eq!(
            lane(&app, 0),
            vec![
                (0.0, 4.0, Some(1), 0.0),
                (8.0, 10.0, Some(2), 0.0),
                // 2 beats == 8 sixteenth steps into the pattern
                (10.0, 16.0, Some(2), 8.0),
            ]
        );
        assert_ne!(right, id, "the right half is its own object");
        assert_song_matches_arrangement(&app);

        // A split beat outside the clip is rejected, not clamped.
        for beat in [8.0, 16.0, 20.0] {
            let error = app.arr_clip_split(id, beat).expect_err("outside the span");
            assert!(error.contains("strictly inside"), "{error}");
        }
    }

    #[test]
    fn clip_set_source_swaps_content_in_place() {
        let mut app = app_with_clips();
        let id = clip_at(&app, 0, 8.0);
        app.arr_clip_split(id, 10.0).expect("split for a nonzero anchor");
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_clip_set_source(id, LaneSource::Pattern(PatternId(3)))
                .expect("source swaps");
        });
        assert_eq!(
            lane(&app, 0)[1],
            (8.0, 10.0, Some(3), 0.0),
            "the span survives, the anchor resets to the new source's step 0"
        );

        // "Make this span silent" and "remove this clip" are the same
        // operation (spec 6.2), so setting an empty source DELETES the clip.
        let depth = app.history.undo_len();
        app.arr_clip_set_source(id, LaneSource::Empty)
            .expect("an empty source silences the span");
        assert_eq!(app.history.undo_len(), depth + 1, "one undo entry");
        assert_eq!(
            lane(&app, 0),
            vec![(0.0, 4.0, Some(1), 0.0), (10.0, 16.0, Some(2), 8.0)],
            "the clip is gone from the timeline, leaving silence"
        );
    }

    // --- scene lane -----------------------------------------------------

    #[test]
    fn scene_events_insert_move_set_and_remove() {
        let mut app = app_with_clips();
        let clips = app.state.committed_arrangement().unwrap().track_lanes;
        for (beat, scene) in [(8.0, 1), (8.0, 2)] {
            assert_one_entry_and_undoable(&mut app, |app| {
                app.arr_scene_event_insert(beat, scene).expect("insert/replace");
            });
            assert_eq!(app.state.committed_arrangement().unwrap().track_lanes, clips);
        }
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_scene_event_set(8.0, 1).expect("set");
        });
        assert_eq!(app.state.committed_arrangement().unwrap().track_lanes, clips);
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_scene_event_move(8.0, 20.0).expect("move");
        });
        assert_eq!(scene_lane(&app), vec![(0.0, 0), (20.0, 1)]);
        assert_eq!(app.state.committed_arrangement().unwrap().track_lanes, clips);
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_scene_event_remove(20.0).expect("remove");
        });
        assert_eq!(app.state.committed_arrangement().unwrap().track_lanes, clips);
        assert_song_matches_arrangement(&app);
    }

    /// Removing scene state preserves even explicitly placed scene patterns.
    #[test]
    fn scene_event_remove_merges_into_the_predecessor_and_never_touches_clips() {
        let mut app = app_with_clips();
        app.arr_scene_event_insert(8.0, 1).expect("insert");
        app.arr_scene_patterns_place(8.0).expect("explicit placement");
        // Scene 1's cell (P2) is stamped from the event to the song end,
        // truncating the clip that was there.
        assert_eq!(
            lane(&app, 0),
            vec![(0.0, 4.0, Some(1), 0.0), (8.0, 32.0, Some(2), 0.0)]
        );
        let clips_before = lane(&app, 0);

        app.arr_scene_event_remove(8.0).expect("remove");
        assert_eq!(scene_lane(&app), vec![(0.0, 0)], "the span merges back");
        assert_eq!(
            lane(&app, 0),
            clips_before,
            "the clips the removed scene stamped survive it — what plays is \
             the clips, and only the marker was deleted"
        );

        // The first scene event removes like any other (empty-arrangement
        // spec 5.1): its span joins the unscened prefix and the clips stay.
        app.arr_scene_event_remove(0.0).expect("event zero removes");
        assert_eq!(scene_lane(&app), vec![], "the lane is genuinely empty");
        assert_eq!(
            lane(&app, 0),
            clips_before,
            "removing the last marker leaves the clips playing unscened"
        );
        let song = app.state.committed_song().expect("still compiles");
        assert_eq!(song.rows[0].scene, None, "the rows are unscened");
    }

    /// Moving a scene boundary preserves both clip geometry and rhythm.
    #[test]
    fn shortening_a_scene_span_never_moves_the_rhythm_of_the_clips_below() {
        let mut app = test_app();
        // Scenes at 0/8/16 over 32 beats; patterns are 16 steps at four
        // steps per beat, so a cycle is 4 beats and source step 0 lands on
        // every multiple of 4.
        app.arr_replace_rows(
            vec![spec(0.0, 0, Vec::new()), spec(8.0, 1, Vec::new()), spec(16.0, 2, Vec::new())],
            32.0,
            false,
        )
        .expect("lowers");
        let before: Vec<f64> = (0..32).map(|q| phase_at(&app, 0, q as f64)).collect();

        // Drag the scene-1 boundary from 8 back to 5 — three beats shorter,
        // and deliberately off the 4-beat cycle.
        app.arr_scene_event_move(8.0, 5.0).expect("boundary moves");
        assert_eq!(scene_lane(&app), vec![(0.0, 0), (5.0, 1), (16.0, 2)]);
        // Clip edges and source offsets are independent of this boundary.
        assert_eq!(
            lane(&app, 0),
            vec![
                (0.0, 8.0, Some(1), 0.0),
                (8.0, 16.0, Some(2), 0.0),
                (16.0, 32.0, Some(3), 0.0),
            ]
        );

        // The rhythm is untouched everywhere the SOURCE did not change: each
        // lane still reaches step 0 on the same absolute beats.
        for q in 0..32 {
            let beat = q as f64;
            assert_eq!(
                phase_at(&app, 0, beat),
                before[q],
                "the scene resize moved the rhythm at beat {beat}"
            );
        }
        for beat in [4.0, 8.0, 12.0, 16.0, 20.0] {
            assert_eq!(phase_at(&app, 0, beat), 0.0, "beat {beat} is still step 0");
        }
    }

    #[test]
    fn scene_patterns_place_replaces_only_the_chosen_span_and_is_undoable() {
        let mut app = app_with_clips();
        app.arr_scene_event_insert(8.0, 1).expect("insert");
        assert_eq!(scene_lane(&app), vec![(0.0, 0), (8.0, 1)]);

        app.arr_scene_event_insert(8.0, 2).expect("replace");
        assert_eq!(scene_lane(&app), vec![(0.0, 0), (8.0, 2)]);
        let clips = app.state.committed_arrangement().unwrap().track_lanes;
        app.arr_scene_event_insert(24.0, 0).expect("next marker");
        assert_eq!(app.state.committed_arrangement().unwrap().track_lanes, clips);
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_scene_patterns_place(8.0).expect("place patterns");
        });
        // Scene 2's cell for track 0 is pool pattern 3, stamped over the
        // event's whole span.
        assert_eq!(
            lane(&app, 0),
            vec![(0.0, 4.0, Some(1), 0.0), (8.0, 24.0, Some(3), 0.0)]
        );
    }

    /// A transport-pill drop: the marker and its scene's patterns land as
    /// ONE undo entry, stamped only up to the next marker.
    #[test]
    fn scene_insert_placing_stamps_the_new_span_in_one_undo_entry() {
        let mut app = app_with_clips();
        app.arr_scene_event_insert(24.0, 0).expect("next marker");
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_scene_event_insert_placing(8.0, 2).expect("drop scene");
        });
        assert_eq!(scene_lane(&app), vec![(0.0, 0), (8.0, 2), (24.0, 0)]);
        assert_eq!(
            lane(&app, 0),
            vec![(0.0, 4.0, Some(1), 0.0), (8.0, 24.0, Some(3), 0.0)]
        );
    }

    /// A span body drag and an edge drag make the same edit but read
    /// differently in history: a move is not a resize.
    #[test]
    fn scene_span_move_placing_is_recorded_as_a_move() {
        let mut app = app_with_clips();
        app.arr_scene_event_insert_placing(16.0, 2).expect("drop scene");
        app.arr_scene_span_move_placing(16.0, 20.0).expect("move span");
        match undo(&mut app) {
            HistoryReplay::Applied(step) => assert_eq!(step.label, "Move scene event"),
            _ => panic!("the span move is undoable"),
        }
        app.arr_scene_event_move_placing(16.0, 20.0).expect("resize span");
        match undo(&mut app) {
            HistoryReplay::Applied(step) => assert_eq!(step.label, "Resize scene"),
            _ => panic!("the edge drag is undoable"),
        }
    }

    /// Dropping a scene that does not exist is refused before the marker
    /// lands, so the clips under the would-be span survive untouched.
    #[test]
    fn scene_insert_placing_refuses_a_missing_scene() {
        let mut app = app_with_clips();
        let before = lane(&app, 0);
        let markers = scene_lane(&app);
        let err = app
            .arr_scene_event_insert_placing(8.0, 99)
            .expect_err("missing scene is refused");
        assert!(err.contains("does not exist"), "{err}");
        assert_eq!(lane(&app, 0), before);
        assert_eq!(scene_lane(&app), markers);
    }

    /// Scene-edge drags re-print patterns only where the boundary swept:
    /// the hand-made clips and the gap in scene 0's untouched stretch
    /// survive every step.
    #[test]
    fn scene_edge_drags_reprint_only_the_swept_stretch() {
        let mut app = app_with_clips();
        app.arr_scene_event_insert_placing(16.0, 2).expect("drop scene");
        assert_eq!(
            lane(&app, 0),
            vec![(0.0, 4.0, Some(1), 0.0), (8.0, 16.0, Some(2), 0.0), (16.0, 32.0, Some(3), 0.0)]
        );
        // Grow scene 2 leftwards: [12, 16) now plays scene 2.
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_scene_event_move_placing(16.0, 12.0).expect("move boundary");
        });
        assert_eq!(
            lane(&app, 0),
            vec![
                (0.0, 4.0, Some(1), 0.0),
                (8.0, 12.0, Some(2), 0.0),
                (12.0, 16.0, Some(3), 0.0),
                (16.0, 32.0, Some(3), 0.0),
            ]
        );
        // Grow scene 0 rightwards past it: [12, 20) now plays scene 0.
        app.arr_scene_event_move_placing(12.0, 20.0).expect("move boundary back");
        assert_eq!(
            lane(&app, 0),
            vec![
                (0.0, 4.0, Some(1), 0.0),
                (8.0, 12.0, Some(2), 0.0),
                (12.0, 20.0, Some(1), 0.0),
                (20.0, 32.0, Some(3), 0.0),
            ]
        );
        // The last span's end edge: growing prints, shrinking trims.
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_set_end_placing(40.0).expect("grow the last span");
        });
        assert_eq!(lane(&app, 0).last(), Some(&(32.0, 40.0, Some(3), 0.0)));
        app.arr_set_end_placing(24.0).expect("shrink the last span");
        assert_eq!(app.state.committed_arrangement().unwrap().end_beat, 24.0);
        assert_eq!(
            lane(&app, 0),
            vec![
                (0.0, 4.0, Some(1), 0.0),
                (8.0, 12.0, Some(2), 0.0),
                (12.0, 20.0, Some(1), 0.0),
                (20.0, 24.0, Some(3), 0.0),
            ]
        );
    }

    #[test]
    fn scene_event_moves_freely_over_beat_zero_and_replaces_on_landing() {
        // Empty-arrangement spec 5.2/5.3: beat 0 is an ordinary beat — the
        // first event may move away (its span becomes unscened), and landing
        // on another event replaces it with the moved marker's scene.
        let mut app = app_with_clips();
        app.arr_scene_event_insert(8.0, 1).expect("insert");

        app.arr_scene_event_move(0.0, 4.0).expect("event zero moves");
        assert_eq!(scene_lane(&app), vec![(4.0, 0), (8.0, 1)]);
        let song = app.state.committed_song().expect("compiles");
        assert_eq!(song.rows[0].scene, None, "the vacated prefix is unscened");

        app.arr_scene_event_move(8.0, 4.0).expect("lands on the other");
        assert_eq!(
            scene_lane(&app),
            vec![(4.0, 1)],
            "the moved marker's scene replaces the target; its slot vacates"
        );
    }

    #[test]
    fn scene_event_ops_reject_missing_events_and_auto_extend_past_the_end() {
        let mut app = app_with_clips();
        app.arr_scene_event_insert(8.0, 1).expect("insert");

        let error = app.arr_scene_event_set(9.0, 1).expect_err("no event there");
        assert!(error.contains("No scene change starts at beat 9"), "{error}");

        // Landing past the end auto-extends to the next bar strictly after
        // the beat (empty-arrangement spec 5.7) — never "extend it first".
        app.arr_scene_event_insert(64.0, 1).expect("past the end");
        let arrangement = app.state.committed_arrangement().expect("arrangement");
        assert_eq!(arrangement.end_beat, 68.0);
        assert_eq!(scene_lane(&app).last(), Some(&(64.0, 1)));

        app.arr_scene_event_move(64.0, 70.0).expect("move past the end");
        let arrangement = app.state.committed_arrangement().expect("arrangement");
        assert_eq!(arrangement.end_beat, 72.0);
        assert_eq!(scene_lane(&app).last(), Some(&(70.0, 1)));
    }

    // --- whole-arrangement ops ------------------------------------------

    /// Spec 15 (v1): the end refuses to shrink past the last clip rather
    /// than silently dropping it. The UI clamps the handle.
    #[test]
    fn set_end_refuses_to_shrink_past_the_last_clip() {
        let mut app = app_with_clips();
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_set_end(64.0).expect("grows");
        });

        let depth = app.history.undo_len();
        let error = app.arr_set_end(12.0).expect_err("a clip runs to 16");
        assert!(error.contains("a clip runs to beat 16"), "{error}");
        assert_eq!(app.history.undo_len(), depth);
        app.arr_set_end(16.0).expect("exactly the last clip end is fine");

        // The last scene change is the other floor: insert it, then clear
        // every clip so only the scene marker can block.
        app.arr_scene_event_insert(12.0, 1).expect("insert");
        loop {
            let ids: Vec<ClipId> = app
                .state
                .committed_arrangement()
                .expect("arrangement")
                .track_lanes
                .iter()
                .flatten()
                .map(|clip| clip.id)
                .collect();
            let Some(id) = ids.first().copied() else { break };
            app.arr_clip_delete(id).expect("clip deletes");
        }
        let error = app.arr_set_end(12.0).expect_err("a scene change is there");
        assert!(error.contains("scene change starts at beat 12"), "{error}");
    }

    #[test]
    fn set_loop_commits_once_and_no_ops_when_unchanged() {
        let mut app = app_with_clips();
        assert_one_entry_and_undoable(&mut app, |app| {
            app.arr_set_loop(true).expect("loop on");
        });
        let depth = app.history.undo_len();
        app.arr_set_loop(true).expect("already on");
        assert_eq!(app.history.undo_len(), depth, "a no-op commits nothing");
    }

    #[test]
    fn transport_loop_places_session_loop_at_playhead_and_preserves_song_brace() {
        // 1. Session mode on an empty arrangement: stopped at cursor beat 6.5,
        // enabling loop snaps a 1-bar brace [4, 8) around the cursor.
        let mut app = test_app();
        app.arrangement_view_visible = false;
        app.arrangement_cursor_beat = 6.5;
        assert!(app.in_session_without_song());
        app.arr_toggle_transport_loop(4.0).expect("enable session loop");
        let arr = app.state.committed_arrangement().expect("arrangement");
        assert!(arr.loop_enabled);
        assert_eq!(arr.loop_window(), (4.0, 8.0));

        // Resizing length while looping in session mode updates the brace live.
        app.arr_update_session_loop_length(2.0).expect("resize to 1/2");
        let arr = app.state.committed_arrangement().expect("arrangement");
        assert!(arr.loop_enabled);
        assert_eq!(arr.loop_window(), (6.0, 8.0));

        // Clicking loop again disables it without clobbering.
        app.arr_toggle_transport_loop(2.0).expect("disable session loop");
        let arr = app.state.committed_arrangement().expect("arrangement");
        assert!(!arr.loop_enabled);

        // 2. While playing in session mode (auto-latched), loop uses the
        // live transport frontier so the loop end is strictly ahead of audio.
        app.arrangement_cursor_beat = 0.0;
        app.song_transport_play(false).expect("play session");
        assert!(app.in_session_without_song());
        // Simulate scheduler publishing beat 0 at sample 0 (24_000 spq = 120 BPM)
        // and audio advancing to beat 13.7 (328_800 samples).
        let song = app.active_runtime_song.clone().expect("runtime song");
        let mut rt = crate::sequencer::SongPlaybackRuntime::new(song, 0.0, 24_000.0).expect("rt");
        rt.set_open_ended(true);
        let _ = rt.next_chunk(0, 0.0, 512, app.state.song_playback());
        app.state.set_audio_rendered_sample((13.7 * 24_000.0) as u64);
        app.state.set_scheduler_lookahead_samples(0);
        app.arr_toggle_transport_loop(4.0).expect("loop 1 bar at 13.7");
        let arr = app.state.committed_arrangement().expect("arrangement");
        assert!(arr.loop_enabled);
        assert_eq!(arr.loop_window(), (12.0, 16.0));
        // Tightening to 1/4 while playing at 13.7 snaps to [13, 14).
        app.arr_update_session_loop_length(1.0).expect("resize to 1/4");
        let arr = app.state.committed_arrangement().expect("arrangement");
        assert_eq!(arr.loop_window(), (13.0, 14.0));
        app.song_transport_stop().expect("stop");

        // 3. Authored song playing unlatched: toggling loop preserves the
        // authored loop brace both in Session view and in Arrangement view.
        let mut song_app = app_with_clips();
        song_app.arr_set_loop_range(2.0, 10.0, Some(false)).expect("set authored brace");
        song_app.arrangement_view_visible = false;
        assert!(!song_app.in_session_without_song());
        song_app.arr_toggle_transport_loop(4.0).expect("enable song loop");
        let arr = song_app.state.committed_arrangement().expect("arrangement");
        assert!(arr.loop_enabled);
        assert_eq!(arr.loop_window(), (2.0, 10.0), "authored song loop brace must not move");

        // Arrangement view also preserves the brace even if latched.
        song_app.arr_set_loop(false).expect("loop off");
        song_app.state.latch_song_manual_override([0]);
        song_app.arrangement_view_visible = true;
        assert!(!song_app.in_session_without_song());
        song_app.arr_toggle_transport_loop(4.0).expect("enable arrangement loop");
        let arr = song_app.state.committed_arrangement().expect("arrangement");
        assert!(arr.loop_enabled);
        assert_eq!(arr.loop_window(), (2.0, 10.0));
    }

    /// Every new primitive is refused while a transport mode locks song
    /// editing, and refusing commits nothing.
    #[test]
    fn clip_and_scene_primitives_are_rejected_while_song_editing_is_locked() {
        let mut app = app_with_clips();
        let id = clip_at(&app, 0, 8.0);
        let before = app.state.committed_arrangement();
        let depth = app.history.undo_len();
        app.song_transport_mode =
            crate::app::song_transport::SongTransportMode::ArrangementCapture;

        let locked = crate::app::song_edit::SONG_EDITS_LOCKED_ERROR;
        let errors: Vec<String> = vec![
            app.arr_clip_create(0, 4.0, 6.0, LaneSource::Empty, 0.0)
                .map(|_| ())
                .unwrap_err(),
            app.arr_clip_delete(id).unwrap_err(),
            app.arr_clip_move(id, 20.0).unwrap_err(),
            app.arr_clip_resize(id, 8.0, 12.0).unwrap_err(),
            app.arr_clip_split(id, 10.0).map(|_| ()).unwrap_err(),
            app.arr_clip_set_source(id, LaneSource::Pattern(PatternId(1)))
                .unwrap_err(),
            app.arr_clip_clear_span(0, 4.0, 6.0).unwrap_err(),
            app.arr_scene_event_insert(8.0, 1).unwrap_err(),
            app.arr_scene_event_move(0.0, 4.0).unwrap_err(),
            app.arr_scene_event_set(0.0, 1).unwrap_err(),
            app.arr_scene_event_remove(0.0).unwrap_err(),
            app.arr_scene_patterns_place(0.0).unwrap_err(),
            app.arr_set_end(64.0).unwrap_err(),
            app.arr_set_loop(true).unwrap_err(),
        ];
        for error in errors {
            assert_eq!(error, locked);
        }
        assert_eq!(app.state.committed_arrangement(), before);
        assert_eq!(app.history.undo_len(), depth);
    }

    /// The arrangement always exists (empty-arrangement spec 4.3): a project
    /// whose committed slot was never seeded edits the empty one, and the
    /// first successful primitive installs it.
    #[test]
    fn primitives_edit_the_empty_arrangement_when_none_was_committed() {
        let mut app = test_app();
        assert_eq!(app.state.committed_arrangement(), None, "never seeded");

        app.arr_scene_event_insert(4.0, 1).expect("first edit works");
        let arrangement = app
            .state
            .committed_arrangement()
            .expect("the edit installed the arrangement");
        assert_eq!(arrangement.scene_lane.len(), 1);
        assert_eq!(arrangement.scene_lane[0].start_beat, 4.0);
        assert_eq!(
            arrangement.end_beat,
            crate::sequencer::DEFAULT_ARRANGEMENT_END
        );

        app.arr_clip_create(0, 0.0, 4.0, LaneSource::Pattern(PatternId(1)), 0.0)
            .expect("clip lands on the unscened prefix");
        assert_eq!(lane(&app, 0)[0], (0.0, 4.0, Some(1), 0.0));
    }
}
