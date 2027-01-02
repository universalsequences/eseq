/*!
Chops and combos as saved values, App side (docs/combo-values-spec.md).

The library (`ProjectVoicePool::values`) and each combo's saved strips and
value reference are project state: every function here that changes them is
one undo step, through the instances' recorded mutation, and they save with
the project. The shared pool table carries what the Lisp natives need: the
library, each combo's reference, and the strips (`App::sync_voice_pool`
republishes them whenever the project's copy changed, so an undo is heard).

"Save what's playing" reads the other way: the table knows what each chop
of a combo last played (the scheduler notes every slice it claims a voice
for) and its strip as it stands, and `combo_save_recorded` stores that as
values.
*/

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::combo_values::{normalized_level, ChopValue, ComboValue, ComboValueChop, ValueRef};
use crate::project::{ProjectCombo, ProjectComboStrip, ProjectVoicePool};

use super::history::{EditPatch, InstanceStructurePatch};
use super::App;

/// Level changes of one strip closer together than this are one drag, and
/// one undo step.
const STRIP_DRAG_WINDOW: Duration = Duration::from_millis(700);

/// The last strip edit saved, while it may still grow into a drag.
#[derive(Clone, Debug)]
pub(crate) struct StripDrag {
    /// `UndoManager::current_revision` right after its entry.
    revision: u64,
    combo: u64,
    key: String,
    at: Instant,
}

/// A chop to save, as Lisp gives it: a span of a clip a track holds.
#[derive(Clone, Debug, PartialEq)]
pub struct ChopSpec {
    pub track: usize,
    pub clip: u64,
    /// Source frames from the clip's start.
    pub offset: f64,
    pub len: f64,
    pub rate: f32,
    pub pitch: f32,
    pub gain: f32,
}

/// One chop of a combo to save from data.
#[derive(Clone, Debug, PartialEq)]
pub struct ComboChopSpec {
    pub voice: String,
    pub chop: ChopSource,
    pub mute: bool,
    /// `None`: the default fader.
    pub level: Option<f32>,
}

/// Where a combo's chop comes from: a saved chop, or a span to save.
#[derive(Clone, Debug, PartialEq)]
pub enum ChopSource {
    Saved(ValueRef),
    Span(ChopSpec),
}

/// What a save stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedValue {
    pub hash: String,
    /// The name pointed at it, when one was given.
    pub name: Option<String>,
    /// Whether the project changed (false: it was all there already).
    pub changed: bool,
}

impl SavedValue {
    /// The reference to it: its name, else `#hash`.
    pub fn reference(&self) -> String {
        self.name.clone().unwrap_or_else(|| format!("#{}", self.hash))
    }
}

fn is_default_strip(strip: &ProjectComboStrip) -> bool {
    // At the precision values are stored in, so a level that went through
    // a saved value and came back is still the default.
    !strip.mute && normalized_level(strip.level) == normalized_level(crate::mixer_volume::default_fader())
}

/// `strips` in the one form a set of strips has: by voice, without the
/// strips that say nothing (unmuted at the default level).
pub(super) fn canonical_strips(mut strips: Vec<ProjectComboStrip>) -> Vec<ProjectComboStrip> {
    strips.retain(|strip| !is_default_strip(strip));
    strips.sort_by(|a, b| a.voice.cmp(&b.voice));
    strips
}

impl App {
    /// Change the voice pool's saved state as one undo step; no entry when
    /// `edit` changes nothing. Returns whether it did.
    pub(super) fn edit_voice_pool_recorded(
        &mut self,
        label: &'static str,
        edit: impl FnOnce(&mut ProjectVoicePool) -> Result<(), String>,
    ) -> Result<bool, String> {
        let mut next = self.instances.voice_pool.clone();
        edit(&mut next)?;
        if next == self.instances.voice_pool {
            return Ok(false);
        }
        self.apply_recorded_instance_mutation(label, None, move |app| {
            app.instances.voice_pool = next;
            Ok(())
        })?;
        self.sync_voice_pool(self.state.audio_rendered_sample());
        Ok(true)
    }

    /// The saved value combo `id` refers to: a name, or `#hash`.
    pub fn live_combo_value(&self, id: u64) -> Option<String> {
        self.live_combo(id).ok().and_then(|combo| combo.value.clone())
    }

    fn live_combo(&self, id: u64) -> Result<&ProjectCombo, String> {
        self.instances
            .voice_pool
            .combos
            .iter()
            .find(|combo| combo.id == id)
            .ok_or_else(|| format!("There is no combo {id}"))
    }

    /// The value a chop spec names: the clip's source and the span's
    /// place in it, with the clip it was read from.
    fn chop_value_of(&self, spec: &ChopSpec) -> Result<(ChopValue, u64), String> {
        if !(spec.len > 0.0) || !spec.offset.is_finite() || spec.offset < 0.0 {
            return Err("a chop needs an :offset of 0 or more and a :len above 0".to_string());
        }
        if !spec.rate.is_finite() || spec.rate == 0.0 || !spec.pitch.is_finite() || !spec.gain.is_finite() {
            return Err("a chop's :rate, :pitch and :gain are numbers, the rate not 0".to_string());
        }
        let slots = self.state.audio_player_slots();
        let (source, start) = slots
            .board
            .with_clip(spec.track, spec.clip, |clip| (clip.source.clone(), clip.start_frame as f64))
            .ok_or_else(|| format!("track {} has no clip {}", spec.track, spec.clip))?;
        let chop =
            ChopValue { source, start: start + spec.offset, len: spec.len, rate: spec.rate, pitch: spec.pitch, gain: spec.gain };
        Ok((chop, spec.clip))
    }

    /// Save a chop as a value, under `name` when given (a name that exists
    /// moves to it). One undo step.
    pub fn chop_save_recorded(&mut self, spec: &ChopSpec, name: Option<&str>) -> Result<SavedValue, String> {
        let (chop, clip) = self.chop_value_of(spec)?;
        let name = name.map(crate::combo_values::valid_name).transpose()?;
        let hash = chop.hash();
        let changed = self.edit_voice_pool_recorded("Save chop", |pool| {
            let hash = pool.values.put_chop(&chop, Some(clip));
            if let Some(name) = &name {
                pool.values.name_chop(name, &hash)?;
            }
            Ok(())
        })?;
        Ok(SavedValue { hash, name, changed })
    }

    /// Save what combo `id` is playing as a combo value: each chop that has
    /// a voice now (every chop that has played, when none sounds), the span
    /// it last played and its strip as it stands. Under `name` when given
    /// (a name that exists moves to the new value); the combo then refers
    /// to what was saved. One undo step.
    pub fn combo_save_recorded(&mut self, id: u64, name: Option<&str>) -> Result<SavedValue, String> {
        let combo_name = self.live_combo(id)?.name.clone();
        let name = name.map(crate::combo_values::valid_name).transpose()?;
        // The strips the pass has not saved yet are part of what plays.
        self.save_pending_strip_edits();
        let rendered = self.state.audio_rendered_sample();
        let slots = self.state.audio_player_slots();
        let snapshot = slots.pool.snapshot(rendered, |track| slots.slice_activity(track));
        let mut played = slots.pool.played(id, rendered);
        if played.iter().any(|(key, _)| snapshot.voice_of(id, key).is_some()) {
            played.retain(|(key, _)| snapshot.voice_of(id, key).is_some());
        }
        if played.is_empty() {
            return Err(format!("Nothing has played in the combo {combo_name} yet"));
        }
        let mut chops = Vec::new();
        for (key, chop) in played {
            if !(chop.frames > 0.0) {
                return Err(format!("The chop {key} has no length yet (its audio is still loading)"));
            }
            let strip = slots.pool.strip(id, &key);
            let value = ChopValue {
                source: chop.source,
                start: chop.start_frame,
                len: chop.frames,
                rate: chop.rate,
                pitch: 0.0,
                gain: chop.gain,
            };
            chops.push((key, value, chop.clip, strip.mute, strip.level));
        }
        self.store_combo_value(Some(id), chops, name)
    }

    /// Save a combo value from data: `chops`, each a saved chop or a span
    /// to save with it. Under `name` when given; combo `bind`, when given,
    /// then refers to it. One undo step.
    pub fn combo_save_chops_recorded(
        &mut self,
        bind: Option<u64>,
        chops: &[ComboChopSpec],
        name: Option<&str>,
    ) -> Result<SavedValue, String> {
        if let Some(id) = bind {
            self.live_combo(id)?;
        }
        let name = name.map(crate::combo_values::valid_name).transpose()?;
        if chops.is_empty() {
            return Err("A combo value needs at least one chop".to_string());
        }
        let mut seen = BTreeSet::new();
        let mut resolved = Vec::new();
        for spec in chops {
            if !seen.insert(spec.voice.as_str()) {
                return Err(format!("The voice {} is listed twice", spec.voice));
            }
            let (value, clip) = match &spec.chop {
                ChopSource::Span(span) => {
                    let (value, clip) = self.chop_value_of(span).map_err(|error| format!("voice {}: {error}", spec.voice))?;
                    (value, Some(clip))
                }
                ChopSource::Saved(reference) => {
                    let (_, stored) = self
                        .instances
                        .voice_pool
                        .values
                        .chop(reference)
                        .ok_or_else(|| format!("voice {}: there is no chop {reference}", spec.voice))?;
                    (stored.chop.clone(), stored.clip)
                }
            };
            let level = spec.level.unwrap_or_else(crate::mixer_volume::default_fader);
            resolved.push((spec.voice.clone(), value, clip, spec.mute, level));
        }
        let chops = resolved.into_iter().map(|(voice, value, clip, mute, level)| (voice, value, clip.unwrap_or(0), mute, level));
        self.store_combo_value(bind, chops.collect(), name)
    }

    /// Store a combo value and its chops (`(voice, chop, clip hint, mute,
    /// level)`; clip 0: no hint), name it, and make combo `bind` refer to
    /// it.
    fn store_combo_value(
        &mut self,
        bind: Option<u64>,
        chops: Vec<(String, ChopValue, u64, bool, f32)>,
        name: Option<String>,
    ) -> Result<SavedValue, String> {
        let mut hash = String::new();
        let changed = self.edit_voice_pool_recorded("Save combo", |pool| {
            let mut value = ComboValue::default();
            for (voice, chop, clip, mute, level) in &chops {
                let chop = pool.values.put_chop(chop, (*clip != 0).then_some(*clip));
                value.chops.push(ComboValueChop { voice: voice.clone(), chop, mute: *mute, level: *level });
            }
            hash = pool.values.put_combo(&value)?;
            if let Some(name) = &name {
                pool.values.name_combo(name, &hash)?;
            }
            if let Some(combo) = bind.and_then(|id| pool.combos.iter_mut().find(|combo| combo.id == id)) {
                combo.value = Some(name.clone().unwrap_or_else(|| format!("#{hash}")));
                // The strips that were saved are the combo's saved strips:
                // it now stands exactly at the value.
                combo.strips = canonical_strips(
                    chops
                        .iter()
                        .map(|(voice, _, _, mute, level)| ProjectComboStrip {
                            voice: voice.clone(),
                            mute: *mute,
                            level: normalized_level(*level),
                        })
                        .collect(),
                );
            }
            Ok(())
        })?;
        Ok(SavedValue { hash, name, changed })
    }

    /// Recall a saved combo into combo `id`: its chops take the value's
    /// strips (a chop the value does not list goes back to the default
    /// strip), and the combo refers to the value. The reference is kept as
    /// given, so a combo recalled by name follows the name. One undo step.
    /// Returns the value's hash. While an arrangement pass records, the
    /// recall is noted on the beat it is made
    /// (docs/combo-recording-spec.md).
    pub fn combo_recall_recorded(&mut self, id: u64, reference: &ValueRef) -> Result<String, String> {
        let hash = self.combo_recall_apply(id, reference)?;
        self.note_combo_recall(id, &hash);
        Ok(hash)
    }

    /// [`Self::combo_recall_recorded`] without the note: a launch notes
    /// itself.
    pub(super) fn combo_recall_apply(&mut self, id: u64, reference: &ValueRef) -> Result<String, String> {
        self.live_combo(id)?;
        self.save_pending_strip_edits();
        let (hash, value) = self
            .instances
            .voice_pool
            .values
            .combo(reference)
            .map(|(hash, value)| (hash.to_string(), value.clone()))
            .ok_or_else(|| format!("There is no combo value {reference}"))?;
        // A name as given; a hash in full, whatever prefix named it.
        let kept = match reference {
            ValueRef::Name(name) => name.clone(),
            ValueRef::Hash(_) => format!("#{hash}"),
        };
        self.edit_voice_pool_recorded("Recall combo", |pool| {
            let combo = pool.combos.iter_mut().find(|combo| combo.id == id).ok_or("the combo is gone")?;
            combo.value = Some(kept);
            combo.strips = canonical_strips(
                value
                    .chops
                    .iter()
                    .map(|chop| ProjectComboStrip { voice: chop.voice.clone(), mute: chop.mute, level: chop.level })
                    .collect(),
            );
            Ok(())
        })?;
        Ok(hash)
    }

    /// Point `name` at the combo value `reference` names now (an alias, or
    /// with `combo-forget` a rename). One undo step.
    pub fn combo_value_name_recorded(&mut self, reference: &ValueRef, name: &str) -> Result<String, String> {
        let hash = self
            .instances
            .voice_pool
            .values
            .combo(reference)
            .map(|(hash, _)| hash.to_string())
            .ok_or_else(|| format!("There is no combo value {reference}"))?;
        self.edit_voice_pool_recorded("Name combo", |pool| pool.values.name_combo(name, &hash).map(|_| ()))?;
        Ok(hash)
    }

    /// Forget a combo value: a name is un-pointed and the value stays; a
    /// `#hash` removes the value and its names. One undo step.
    pub fn combo_value_forget_recorded(&mut self, reference: &ValueRef) -> Result<(), String> {
        self.edit_voice_pool_recorded("Forget combo", |pool| pool.values.forget_combo(reference)).map(|_| ())
    }

    /// Forget a chop value, as [`Self::combo_value_forget_recorded`] does a
    /// combo; a chop a saved combo uses stays. One undo step.
    pub fn chop_forget_recorded(&mut self, reference: &ValueRef) -> Result<(), String> {
        self.edit_voice_pool_recorded("Forget chop", |pool| pool.values.forget_chop(reference)).map(|_| ())
    }

    /// Drop every saved value nothing reaches: no name, no combo referring
    /// to it, and for a chop no saved combo using it. One undo step.
    /// Returns how many went.
    pub fn combo_values_prune_recorded(&mut self) -> Result<usize, String> {
        let pool = &self.instances.voice_pool;
        let mut keep: BTreeSet<String> = pool
            .combos
            .iter()
            .filter_map(|combo| ValueRef::parse(combo.value.as_deref()?).ok())
            .filter_map(|reference| pool.values.combo(&reference).map(|(hash, _)| hash.to_string()))
            .collect();
        // What the arrangement recorded is reached too
        // (docs/combo-recording-spec.md §5).
        let (lane_combos, lane_chops) = self
            .state
            .with_committed_arrangement(|arrangement| arrangement.map(|arrangement| arrangement.combo_lane_references()))
            .unwrap_or_default();
        keep.extend(lane_combos);
        let mut dropped = 0;
        self.edit_voice_pool_recorded("Prune saved combos", |pool| {
            dropped = pool.values.prune_keeping(&keep, &lane_chops);
            Ok(())
        })?;
        Ok(dropped)
    }

    /// Save the strip changes made by hand since the last pass
    /// (`combo-voice-set!` in the UI) into the project, as one undo step.
    /// Level changes of one strip in quick succession are one drag: they
    /// grow the step instead of adding more.
    pub(super) fn save_pending_strip_edits(&mut self) {
        let edits = self.state.audio_player_slots().pool.take_strip_edits();
        if edits.is_empty() {
            return;
        }
        let mut combos = self.instances.voice_pool.combos.clone();
        for edit in &edits {
            let Some(combo) = combos.iter_mut().find(|combo| combo.id == edit.combo) else {
                continue;
            };
            let index = match combo.strips.iter().position(|strip| strip.voice == edit.key) {
                Some(index) => index,
                None => {
                    combo.strips.push(ProjectComboStrip {
                        voice: edit.key.clone(),
                        mute: false,
                        level: crate::mixer_volume::default_fader(),
                    });
                    combo.strips.len() - 1
                }
            };
            let strip = &mut combo.strips[index];
            if let Some(mute) = edit.mute {
                strip.mute = mute;
            }
            if let Some(level) = edit.level.filter(|level| level.is_finite()) {
                strip.level = normalized_level(level);
            }
        }
        for combo in &mut combos {
            combo.strips = canonical_strips(std::mem::take(&mut combo.strips));
        }
        if combos == self.instances.voice_pool.combos {
            return;
        }
        // One strip's level and nothing else: a drag may be going on.
        let dragged = edits
            .first()
            .filter(|first| edits.iter().all(|edit| edit.mute.is_none() && edit.combo == first.combo && edit.key == first.key))
            .map(|first| (first.combo, first.key.clone()));
        let continues = match (&dragged, &self.voice_pool_runtime.strip_drag) {
            (Some((combo, key)), Some(drag)) => {
                drag.combo == *combo
                    && drag.key == *key
                    && drag.revision == self.history.current_revision()
                    && drag.at.elapsed() < STRIP_DRAG_WINDOW
            }
            _ => false,
        };
        self.voice_pool_runtime.strip_drag = None;
        let saved = self.apply_recorded_instance_mutation("Combo strip", None, move |app| {
            app.instances.voice_pool.combos = combos;
            Ok(())
        });
        if saved.is_err() {
            return;
        }
        // The table has these already: the edits were applied to it when
        // they were made.
        for combo in &self.instances.voice_pool.combos {
            self.voice_pool_runtime.published_strips.insert(combo.id, combo.strips.clone());
        }
        if continues {
            let merged = self.history.recent_undo_patches(2).and_then(|patches| match (patches[0], patches[1]) {
                (EditPatch::InstanceStructure(first), EditPatch::InstanceStructure(last)) => {
                    Some(InstanceStructurePatch { before: first.before.clone(), after: last.after.clone() })
                }
                _ => None,
            });
            if let Some(patch) = merged {
                let bytes = patch.retained_bytes();
                self.history.squash_recent(2, "Combo strip", EditPatch::InstanceStructure(patch), bytes);
            }
        }
        if let Some((combo, key)) = dragged {
            self.voice_pool_runtime.strip_drag =
                Some(StripDrag { revision: self.history.current_revision(), combo, key, at: Instant::now() });
        }
    }

    /// Give the shared table the project's saved values and strips when
    /// they changed since it last had them (an edit, an undo, a load): the
    /// Lisp natives read the library there, and a strip the project
    /// changed is heard on this pass.
    pub(super) fn publish_combo_values(&mut self) {
        let slots = self.state.audio_player_slots();
        let project = &self.instances.voice_pool;
        if *slots.pool.library() != project.values {
            slots.pool.set_library(Arc::new(project.values.clone()));
        }
        let published = &mut self.voice_pool_runtime.published_strips;
        published.retain(|id, _| project.combos.iter().any(|combo| combo.id == *id));
        for combo in &project.combos {
            let before = published.get(&combo.id).map(Vec::as_slice).unwrap_or(&[]);
            if before == combo.strips.as_slice() {
                continue;
            }
            let set: Vec<(String, bool, f32)> = combo
                .strips
                .iter()
                .filter(|strip| !before.contains(strip))
                .map(|strip| (strip.voice.clone(), strip.mute, strip.level))
                .collect();
            let cleared: Vec<String> = before
                .iter()
                .filter(|old| !combo.strips.iter().any(|strip| strip.voice == old.voice))
                .map(|old| old.voice.clone())
                .collect();
            slots.pool.publish_strips(combo.id, &set, &cleared);
            published.insert(combo.id, combo.strips.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::edit::{redo, undo};
    use crate::app::history::HistoryReplay;
    use crate::audio_track::voice_pool::{PlayedChop, StripEdit};
    use crate::audio_track::ClipIndexEntry;
    use crate::sequencer::{AudioClip, AudioClipId};

    const DRUMS: &str = "samples/1111111111111111111111111111111111111111111111111111111111111111.wav";
    const VOCALS: &str = "samples/2222222222222222222222222222222222222222222222222222222222222222.wav";

    /// A project with a two-voice pool, the combo "A", and a clip of the
    /// drums (id 7, from frame 1000) and of the vocals (id 8) on track 0,
    /// as the clip board lists them.
    fn rig() -> (crate::app::test_rig::Rig, u64) {
        let mut rig = crate::app::test_rig::Rig::new();
        let app = rig.app();
        app.voice_pool_ensure_recorded(2, None, None).unwrap();
        let combo = app.combo_ensure_recorded("A", None).unwrap();
        index_clips(app);
        (rig, combo)
    }

    fn index_clips(app: &mut App) {
        let entry = |id: u64, source: &str, start: u64| {
            let mut clip = AudioClip::new(AudioClipId(id), source);
            clip.start_frame = start;
            ClipIndexEntry { track: 0, id, source: source.to_string(), name: String::new(), pending: false, clip }
        };
        app.state.audio_player_slots().board.replace_index(vec![entry(7, DRUMS, 1000), entry(8, VOCALS, 0)]);
    }

    /// The scheduler plays `frames` of clip `clip` from `start` as the
    /// chop `key` of `combo`.
    fn play(app: &App, combo: u64, key: &str, clip: u64, source: &str, start: f64, frames: f64) {
        let slots = app.state.audio_player_slots();
        slots.pool.claim(combo, key, 0, None, 0, |track| slots.slice_activity(track)).unwrap();
        let chop = PlayedChop { track: 0, clip, source: source.to_string(), start_frame: start, frames, rate: 1.0, gain: 1.0 };
        slots.pool.note_played(combo, key, 0, 0, chop);
    }

    fn strip(app: &App, combo: u64, key: &str) -> (bool, f32) {
        let strip = app.state.audio_player_slots().pool.strip(combo, key);
        (strip.mute, strip.level)
    }

    fn set_by_hand(app: &mut App, combo: u64, key: &str, mute: Option<bool>, level: Option<f32>) {
        let pool = &app.state.audio_player_slots().pool;
        pool.set_strip(combo, key, mute, level, 0.0).unwrap();
        pool.queue_strip_edit(StripEdit { combo, key: key.to_string(), mute, level });
    }

    #[test]
    fn a_strip_set_by_hand_is_saved_with_the_project_and_undone() {
        let (mut rig, combo) = rig();
        let app = rig.app();
        let unity = crate::mixer_volume::default_fader();
        let entries = app.history.undo_len();

        set_by_hand(app, combo, "vocals", Some(true), None);
        app.sync_voice_pool(0);
        assert_eq!(app.history.undo_len(), entries + 1);
        assert_eq!(
            app.live_combo(combo).unwrap().strips,
            vec![ProjectComboStrip { voice: "vocals".into(), mute: true, level: unity }]
        );

        // A fader drag: three level changes of one strip, one undo step.
        for level in [0.6, 0.4, 0.25] {
            set_by_hand(app, combo, "drums", None, Some(level));
            app.sync_voice_pool(0);
        }
        assert_eq!(app.history.undo_len(), entries + 2, "a drag is one step");
        assert_eq!(strip(app, combo, "drums"), (false, 0.25));
        // A strip a tick set (the table only) is not the project's.
        app.state.audio_player_slots().pool.set_strip(combo, "bass", Some(true), None, 0.0).unwrap();
        app.sync_voice_pool(0);
        assert_eq!(app.history.undo_len(), entries + 2);

        // Undo the drag: the drums are back at unity, in the project and
        // in what plays. The vocals stay muted, the tick's bass untouched.
        assert!(matches!(undo(app), HistoryReplay::Applied(_)));
        app.sync_voice_pool(0);
        assert_eq!(strip(app, combo, "drums"), (false, unity));
        assert_eq!(strip(app, combo, "vocals"), (true, unity));
        assert_eq!(strip(app, combo, "bass"), (true, unity));
        assert!(matches!(undo(app), HistoryReplay::Applied(_)));
        app.sync_voice_pool(0);
        assert_eq!(strip(app, combo, "vocals"), (false, unity));
        assert!(app.live_combo(combo).unwrap().strips.is_empty());
        assert!(matches!(redo(app), HistoryReplay::Applied(_)));
        assert!(matches!(redo(app), HistoryReplay::Applied(_)));
        app.sync_voice_pool(0);
        assert_eq!(strip(app, combo, "vocals"), (true, unity));
        assert_eq!(strip(app, combo, "drums"), (false, 0.25));

        // Setting a strip back to the default leaves nothing saved for it.
        set_by_hand(app, combo, "vocals", Some(false), None);
        app.sync_voice_pool(0);
        assert_eq!(app.live_combo(combo).unwrap().strips.len(), 1);

        // Saved and loaded: the strips are there before anything plays.
        let project = app.capture_project("strips").unwrap();
        rig.reload("strips", project);
        let app = rig.app();
        app.sync_voice_pool(0);
        assert_eq!(strip(app, combo, "drums"), (false, 0.25));
        assert_eq!(strip(app, combo, "vocals"), (false, unity));
    }

    #[test]
    fn save_whats_playing_stores_values_by_hash_and_recall_brings_the_strips_back_by_reference() {
        let (mut rig, combo) = rig();
        let app = rig.app();
        let unity = crate::mixer_volume::default_fader();
        assert!(app.combo_save_recorded(combo, Some("verse")).unwrap_err().contains("Nothing has played"));

        play(app, combo, "drums", 7, DRUMS, 1000.0, 48_000.0);
        play(app, combo, "vocals", 8, VOCALS, 24_000.0, 12_000.0);
        set_by_hand(app, combo, "vocals", None, Some(0.5));
        let entries = app.history.undo_len();
        let verse = app.combo_save_recorded(combo, Some("verse")).unwrap();
        assert!(verse.changed);
        assert_eq!(verse.reference(), "verse");
        // The pending strip edit and the save: two steps, in that order.
        assert_eq!(app.history.undo_len(), entries + 2);

        let by_name = ValueRef::parse("verse").unwrap();
        let by_hash = ValueRef::parse(&format!("#{}", verse.hash)).unwrap();
        let (drums_hash, vocals_hash) = {
            let values = &app.instances.voice_pool.values;
            let (hash, value) = values.combo(&by_name).unwrap();
            assert_eq!(hash, verse.hash);
            assert_eq!(value.chops.iter().map(|chop| chop.voice.as_str()).collect::<Vec<_>>(), vec!["drums", "vocals"]);
            assert_eq!(value.chop("vocals").unwrap().level, 0.5);
            let drums = values.chop_by_hash(&value.chop("drums").unwrap().chop).unwrap();
            assert_eq!((drums.chop.source.as_str(), drums.chop.start, drums.chop.len), (DRUMS, 1000.0, 48_000.0));
            assert_eq!(drums.clip, Some(7), "where it was seen, as a hint");
            (value.chop("drums").unwrap().chop.clone(), value.chop("vocals").unwrap().chop.clone())
        };
        // The combo refers to the value; it does not hold a copy.
        assert_eq!(app.live_combo(combo).unwrap().value.as_deref(), Some("verse"));
        // Saving the same again changes nothing and leaves no undo step.
        let again = app.combo_save_recorded(combo, Some("verse")).unwrap();
        assert_eq!((again.hash.as_str(), again.changed), (verse.hash.as_str(), false));
        assert_eq!(app.history.undo_len(), entries + 2);

        // Mute the vocals and save under the same name: the name moves,
        // the first value is still there under its hash, and the drums'
        // chop is shared.
        set_by_hand(app, combo, "vocals", Some(true), None);
        let muted = app.combo_save_recorded(combo, Some("verse")).unwrap();
        assert_ne!(muted.hash, verse.hash);
        {
            let values = &app.instances.voice_pool.values;
            assert_eq!(values.combo(&by_name).unwrap().0, muted.hash);
            assert!(!values.combo(&by_hash).unwrap().1.chop("vocals").unwrap().mute);
            assert_eq!(values.combo(&by_name).unwrap().1.chop("drums").unwrap().chop, drums_hash);
            assert_eq!(values.chops().count(), 2);
        }

        // Recall the first by hash: the vocals are heard again, and the
        // combo refers to that hash from now on.
        assert_eq!(app.combo_recall_recorded(combo, &ValueRef::parse(&format!("#{}", &verse.hash[..8])).unwrap()).unwrap(), verse.hash);
        assert_eq!(strip(app, combo, "vocals"), (false, 0.5));
        assert_eq!(app.live_combo(combo).unwrap().value, Some(format!("#{}", verse.hash)));
        // Undo the recall: muted again.
        assert!(matches!(undo(app), HistoryReplay::Applied(_)));
        app.sync_voice_pool(0);
        assert_eq!(strip(app, combo, "vocals"), (true, 0.5));
        assert_eq!(app.live_combo(combo).unwrap().value.as_deref(), Some("verse"));

        // A recall resets the strip of a chop the value does not list.
        set_by_hand(app, combo, "bass", None, Some(0.1));
        app.combo_recall_recorded(combo, &by_name).unwrap();
        assert_eq!(strip(app, combo, "bass"), (false, unity));
        assert!(app.combo_recall_recorded(combo, &ValueRef::parse("ghost").unwrap()).is_err());

        // Names: an alias, forgetting one, pruning what nothing reaches.
        app.combo_value_name_recorded(&by_hash, "verse dry").unwrap();
        app.combo_value_forget_recorded(&by_name).unwrap();
        assert!(app.instances.voice_pool.values.combo(&by_name).is_none());
        // The combo still refers to "verse", which names nothing now, so
        // only "verse dry" keeps a value: the muted one goes, its vocals
        // chop stays (the dry value uses the same one).
        assert_eq!(app.combo_values_prune_recorded().unwrap(), 1);
        assert!(app.instances.voice_pool.values.combo(&ValueRef::Hash(muted.hash.clone())).is_none());
        assert!(app.instances.voice_pool.values.chop_by_hash(&vocals_hash).is_some());
        assert!(app.chop_forget_recorded(&ValueRef::Hash(drums_hash.clone())).unwrap_err().contains("is used by"));

        // Everything saves and loads; the natives' copy follows.
        let project = app.capture_project("values").unwrap();
        rig.reload("values", project);
        let app = rig.app();
        app.sync_voice_pool(0);
        let library = app.state.audio_player_slots().pool.library();
        assert_eq!(library.combo(&ValueRef::parse("verse dry").unwrap()).unwrap().0, verse.hash);
        assert_eq!(*library, app.instances.voice_pool.values);
    }

    #[test]
    fn chops_and_combos_are_saved_from_data_and_resolve_to_whichever_clip_holds_the_audio() {
        let (mut rig, combo) = rig();
        let app = rig.app();
        let span = |clip: u64, offset: f64| ChopSpec { track: 0, clip, offset, len: 4800.0, rate: 1.0, pitch: -12.0, gain: 0.5 };
        let kick = app.chop_save_recorded(&span(7, 200.0), Some("kick")).unwrap();
        assert!(kick.changed);
        let stored = app.instances.voice_pool.values.chop(&ValueRef::parse("kick").unwrap()).unwrap().1.clone();
        // The clip starts 1000 frames into its source.
        assert_eq!((stored.chop.start, stored.chop.pitch, stored.chop.gain), (1200.0, -12.0, 0.5));
        assert!(app.chop_save_recorded(&span(99, 0.0), None).unwrap_err().contains("has no clip 99"));
        assert!(app.chop_save_recorded(&ChopSpec { len: 0.0, ..span(7, 0.0) }, None).is_err());

        let chops = vec![
            ComboChopSpec { voice: "kick".into(), chop: ChopSource::Saved(ValueRef::parse("kick").unwrap()), mute: false, level: None },
            ComboChopSpec { voice: "vox".into(), chop: ChopSource::Span(span(8, 0.0)), mute: true, level: Some(0.3) },
        ];
        let entries = app.history.undo_len();
        let saved = app.combo_save_chops_recorded(Some(combo), &chops, Some("intro")).unwrap();
        assert_eq!(app.history.undo_len(), entries + 1);
        assert_eq!(app.live_combo(combo).unwrap().value.as_deref(), Some("intro"));
        assert_eq!(strip(app, combo, "vox"), (true, 0.3), "the combo stands at the value it was saved as");
        let twice = [chops[0].clone(), chops[0].clone()];
        assert!(app.combo_save_chops_recorded(None, &twice, None).unwrap_err().contains("listed twice"));

        // The chop is where its audio is: on the clip it was saved from,
        // and after that clip is replaced (new id, starting elsewhere in
        // the same source), on the new one.
        let board = &app.state.audio_player_slots().board;
        let resolved = crate::audio_track::voice_pool::resolve_chop(board, &stored).unwrap();
        assert_eq!((resolved.track, resolved.clip, resolved.offset, resolved.len), (0, 7, 200.0, 4800.0));
        let mut moved = AudioClip::new(AudioClipId(31), format!("/elsewhere/{}", DRUMS.trim_start_matches("samples/")));
        moved.start_frame = 400;
        board.replace_index(vec![ClipIndexEntry { track: 3, id: 31, source: moved.source.clone(), name: String::new(), pending: false, clip: moved }]);
        let resolved = crate::audio_track::voice_pool::resolve_chop(board, &stored).unwrap();
        assert_eq!((resolved.track, resolved.clip, resolved.offset), (3, 31, 800.0));
        board.replace_index(Vec::new());
        assert!(crate::audio_track::voice_pool::resolve_chop(board, &stored).is_none());

        // One undo takes the combo value, its new chop and the reference.
        assert!(matches!(undo(app), HistoryReplay::Applied(_)));
        assert!(app.instances.voice_pool.values.combo(&ValueRef::Hash(saved.hash)).is_none());
        assert_eq!(app.instances.voice_pool.values.chops().count(), 1);
        assert_eq!(app.live_combo(combo).unwrap().value, None);
    }
}
