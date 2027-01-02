/*!
The slice voice pool and its combos, App side (docs/voice-pool-spec.md).

The project names the pool's hidden audio tracks and the combos with their
submix buses (`ProjectInstances::voice_pool`, edited through the recorded
functions here). The shared table (`audio_track::voice_pool::VoicePool`)
hands the tracks out: the scheduler claims a voice for each slice emitted
into a combo. `App::sync_voice_pool` runs on every control pass (the event
loop's frame, an export's block) and makes the mixer agree with the table:
each voice track's output is its combo's bus, and its strip (mute, fader) is
the one its chop was given, with fades run here.
*/

use std::collections::HashMap;

use crate::audio_track::voice_pool::{ComboConfig, PoolVoiceConfig, StealPolicy, MAX_POOL_VOICES};
use crate::project::ProjectCombo;
use crate::sequencer::{BusId, TrackId, TrackOutput};

use super::{App, OwnedTrackKind};

/// A strip's fader on its way to a new level.
#[derive(Clone, Copy, Debug)]
struct StripRamp {
    /// The strip revision this ramp answers.
    revision: u64,
    from: f32,
    to: f32,
    start_sample: u64,
    samples: u64,
}

impl StripRamp {
    fn level_at(&self, sample: u64) -> f32 {
        let elapsed = sample.saturating_sub(self.start_sample);
        if self.samples == 0 || elapsed >= self.samples {
            return self.to;
        }
        self.from + (self.to - self.from) * (elapsed as f32 / self.samples as f32)
    }
}

/// What the App keeps between control passes.
#[derive(Default)]
pub(crate) struct VoicePoolRuntime {
    /// Fader ramps by `(combo, key)`.
    ramps: HashMap<(u64, String), StripRamp>,
    /// `ProjectInstances::generation` the shared table was built for.
    generation: Option<u64>,
    /// `ProjectInstances::revision` the table's saved values and strips
    /// were published for (docs/combo-values-spec.md).
    values_revision: Option<u64>,
    /// Each combo's saved strips as the table last got them.
    pub(super) published_strips: HashMap<u64, Vec<crate::project::ProjectComboStrip>>,
    /// The last strip edit saved, while it may still grow into a drag.
    pub(super) strip_drag: Option<super::combo_values::StripDrag>,
}

impl App {
    /// Whether `track` is one of the pool's hidden voice tracks.
    pub fn is_pool_voice(&self, track: usize) -> bool {
        self.track_registry
            .id_at(track)
            .is_some_and(|id| self.instances.voice_pool.voices.contains(&id.0))
    }

    /// The pool's tracks that exist, as `(track index, track id)` in voice
    /// order.
    pub fn pool_voice_tracks(&self) -> Vec<(usize, TrackId)> {
        self.instances
            .voice_pool
            .voices
            .iter()
            .filter_map(|id| Some((self.track_registry.index_of(TrackId(*id))?, TrackId(*id))))
            .collect()
    }

    /// The combo named `name` whose bus still exists.
    pub fn combo_named(&self, name: &str) -> Option<&ProjectCombo> {
        self.instances
            .voice_pool
            .combos
            .iter()
            .find(|combo| combo.name == name && self.buses.iter().any(|bus| bus.id.0 == combo.bus))
    }

    /// Grow the pool to `size` hidden audio tracks (it never shrinks: a
    /// voice track goes with the instance that owns it, or is deleted like
    /// any track), owned by instance `owner` when given, and set the steal
    /// policy when given. One undo step. Returns the pool's size.
    pub fn voice_pool_ensure_recorded(
        &mut self,
        size: usize,
        owner: Option<u64>,
        steal: Option<StealPolicy>,
    ) -> Result<usize, String> {
        if size > MAX_POOL_VOICES {
            return Err(format!("A voice pool holds at most {MAX_POOL_VOICES} voices"));
        }
        if let Some(owner) = owner {
            if !self.instances.contains(owner) {
                return Err(format!("Instance {owner} does not exist"));
            }
        }
        let live = self.pool_voice_tracks().len();
        let steal_name = steal.map(|steal| match steal {
            StealPolicy::Oldest => String::new(),
            StealPolicy::Quietest => steal.name().to_string(),
        });
        let missing = size.saturating_sub(live);
        let stale = self.instances.voice_pool.voices.len() != live;
        let steal_changes = steal_name.as_ref().is_some_and(|name| *name != self.instances.voice_pool.steal);
        if missing == 0 && !stale && !steal_changes {
            return Ok(live);
        }
        if self.tracks.len() + missing > crate::sequencer::MAX_TRACKS {
            return Err(format!(
                "The project has room for {} more tracks, the pool needs {missing}",
                crate::sequencer::MAX_TRACKS.saturating_sub(self.tracks.len())
            ));
        }
        self.compose_recorded("Voice pool", |app| {
            let mut added = Vec::new();
            for index in 0..missing {
                let track = match owner {
                    Some(owner) => app.add_owned_track_of(owner, OwnedTrackKind::Audio)?,
                    None => {
                        let track = app.add_audio_track()?;
                        app.commit_created_track(track, "Add voice track")?;
                        track
                    }
                };
                app.apply_recorded_track_name(track, &format!("Voice {}", live + index + 1))?;
                let id = app
                    .track_registry
                    .id_at(track)
                    .ok_or_else(|| format!("Track {} has no stable identity", track + 1))?;
                added.push(id.0);
            }
            let existing: Vec<u64> = app.pool_voice_tracks().iter().map(|(_, id)| id.0).collect();
            app.apply_recorded_instance_mutation("Voice pool", None, move |app| {
                let pool = &mut app.instances.voice_pool;
                // Tracks deleted since drop out; new voices join at the end.
                pool.voices.retain(|id| existing.contains(id));
                for id in added {
                    if !pool.voices.contains(&id) {
                        pool.voices.push(id);
                    }
                }
                if let Some(name) = steal_name {
                    pool.steal = name;
                }
                Ok(())
            })?;
            Ok(())
        })?;
        self.sync_voice_pool(self.state.audio_rendered_sample());
        Ok(self.pool_voice_tracks().len())
    }

    /// The combo named `name`, created with a submix bus of that name when
    /// there is none (owned by instance `owner` when given, so it goes with
    /// the instance). One undo step. Returns the combo's id.
    pub fn combo_ensure_recorded(&mut self, name: &str, owner: Option<u64>) -> Result<u64, String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("A combo needs a name".to_string());
        }
        if let Some(combo) = self.combo_named(name) {
            return Ok(combo.id);
        }
        let name = name.to_string();
        let id = self.compose_recorded("Add combo", |app| {
            let bus = match owner {
                Some(owner) => app.add_owned_bus_recorded(owner, name.clone())?,
                None => app.add_bus_recorded(name.clone())?,
            };
            app.apply_recorded_instance_mutation("Add combo", None, move |app| {
                let live: Vec<u64> = app.buses.iter().map(|bus| bus.id.0).collect();
                let pool = &mut app.instances.voice_pool;
                // A combo whose bus is gone (deleted with its instance, or
                // by hand) is gone with it.
                pool.combos.retain(|combo| live.contains(&combo.bus));
                pool.next_combo_id = pool.next_combo_id.max(1);
                let id = pool.next_combo_id;
                pool.next_combo_id += 1;
                pool.combos.push(ProjectCombo { id, name, bus: bus.0, strips: Vec::new(), value: None });
                Ok(id)
            })
        })?;
        self.sync_voice_pool(self.state.audio_rendered_sample());
        Ok(id)
    }

    /// Remove combo `id` and its submix bus. One undo step. Voices routed
    /// into the bus fall back to the mix, as any track on a deleted bus does.
    pub fn combo_remove_recorded(&mut self, id: u64) -> Result<(), String> {
        let Some(combo) = self.instances.voice_pool.combos.iter().find(|combo| combo.id == id).cloned() else {
            return Err(format!("There is no combo {id}"));
        };
        self.compose_recorded("Remove combo", |app| {
            app.apply_recorded_instance_mutation("Remove combo", None, move |app| {
                app.instances.voice_pool.combos.retain(|combo| combo.id != id);
                for owned in app.instances.owned.values_mut() {
                    owned.buses.retain(|bus| *bus != combo.bus);
                }
                Ok(())
            })?;
            if app.buses.iter().any(|bus| bus.id.0 == combo.bus) {
                app.delete_bus_recorded(BusId(combo.bus))?;
            }
            Ok(())
        })?;
        self.sync_voice_pool(self.state.audio_rendered_sample());
        Ok(())
    }

    /// One control pass: publish the project's pool to the shared table,
    /// then route every assigned voice track into its combo's bus and set
    /// its strip to its chop's (docs/voice-pool-spec.md §4). Playback
    /// state, so nothing here is an undo entry.
    pub fn sync_voice_pool(&mut self, rendered: u64) {
        let state = std::sync::Arc::clone(&self.state);
        let slots = state.audio_player_slots();
        if self.voice_pool_runtime.generation != Some(self.instances.generation) {
            // Another project: no assignment or strip carries over.
            slots.pool.reset();
            self.voice_pool_runtime = VoicePoolRuntime { generation: Some(self.instances.generation), ..Default::default() };
        }
        // Strips set by hand since the last pass become the project's.
        self.save_pending_strip_edits();
        let values_changed = self.voice_pool_runtime.values_revision != Some(self.instances.revision);
        let project = &self.instances.voice_pool;
        if !values_changed && project.voices.is_empty() && project.combos.is_empty() && slots.pool.is_unconfigured() {
            return;
        }
        let voices: Vec<PoolVoiceConfig> = self
            .pool_voice_tracks()
            .into_iter()
            .filter(|(track, _)| self.is_audio_track(*track))
            .map(|(track, id)| PoolVoiceConfig { track, track_id: id.0 })
            .collect();
        let combos: Vec<ComboConfig> = project
            .combos
            .iter()
            .filter(|combo| self.buses.iter().any(|bus| bus.id.0 == combo.bus))
            .map(|combo| ComboConfig { id: combo.id, name: combo.name.clone(), bus: combo.bus, value: combo.value.clone() })
            .collect();
        let steal = StealPolicy::parse(&project.steal).unwrap_or_default();
        slots.pool.configure(&voices, &combos, steal);
        if values_changed {
            self.voice_pool_runtime.values_revision = Some(self.instances.revision);
            self.publish_combo_values();
        }
        if voices.is_empty() {
            return;
        }
        let snapshot = slots.pool.snapshot(rendered, |track| slots.slice_activity(track));
        let sample_rate = self.graph.sample_rate.max(1) as f32;
        // Every strip's level now: a changed strip starts its fade here,
        // from wherever its fader stands.
        let mut levels: HashMap<(u64, &str), (bool, f32)> = HashMap::new();
        for combo in &snapshot.combos {
            for strip in &combo.strips {
                let key = (combo.id, strip.key.clone());
                let ramp = match self.voice_pool_runtime.ramps.get(&key).copied() {
                    Some(ramp) if ramp.revision == strip.level_revision => ramp,
                    previous => {
                        let from = previous.map_or_else(crate::mixer_volume::default_fader, |ramp| ramp.level_at(rendered));
                        let ramp = StripRamp {
                            revision: strip.level_revision,
                            from,
                            to: strip.level,
                            start_sample: rendered,
                            samples: (strip.fade_ms / 1000.0 * sample_rate).round().max(0.0) as u64,
                        };
                        self.voice_pool_runtime.ramps.insert(key, ramp);
                        ramp
                    }
                };
                levels.insert((combo.id, strip.key.as_str()), (strip.mute, ramp.level_at(rendered)));
            }
        }
        self.voice_pool_runtime.ramps.retain(|(combo, _), _| snapshot.combo(*combo).is_some());
        for voice in &snapshot.voices {
            let Some((combo, key)) = &voice.owner else {
                continue;
            };
            let Some(bus) = snapshot.combo(*combo).map(|combo| BusId(combo.bus)) else {
                continue;
            };
            let track = voice.track;
            if track >= self.state.active_track_count() {
                continue;
            }
            if self.state.pattern.track_params[track].output() != TrackOutput::Bus(bus) {
                self.set_track_output_all_scenes_unrecorded(track, TrackOutput::Bus(bus));
            }
            let (mute, level) = levels
                .get(&(*combo, key.as_str()))
                .copied()
                .unwrap_or((false, crate::mixer_volume::default_fader()));
            let params = &self.state.pattern.track_params[track];
            if params.is_muted() != mute {
                params.set_mute(mute);
                self.push_track_mute(track);
            }
            if (params.get_volume() - level).abs() > 1e-5 {
                params.set_volume(level);
                self.push_track_volume(track);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// docs/voice-pool-spec.md §2-§4 on a real graph: the pool's tracks are
    /// hidden audio tracks made in one undo step, a claimed voice is routed
    /// into its combo's bus and takes its chop's strip, fades run over
    /// rendered samples, and the structure (not the assignments) survives
    /// save and load.
    #[test]
    fn the_pool_makes_hidden_voice_tracks_and_gives_claimed_voices_their_combos_bus_and_strip() {
        use crate::app::edit::{redo, undo};
        use crate::app::history::HistoryReplay;

        let mut rig = crate::app::test_rig::Rig::new();
        let app = rig.app();
        // An ordinary audio track first: the pool's come after it.
        app.add_audio_track().unwrap();
        let before = app.tracks.len();
        assert_eq!(app.voice_pool_ensure_recorded(2, None, Some(StealPolicy::Quietest)).unwrap(), 2);
        assert_eq!(app.tracks.len(), before + 2);
        let voices: Vec<usize> = app.pool_voice_tracks().iter().map(|(track, _)| *track).collect();
        assert_eq!(voices, vec![before, before + 1]);
        assert!(voices.iter().all(|track| app.is_pool_voice(*track) && app.is_audio_track(*track)));
        assert!(!app.is_pool_voice(0));
        assert_eq!(app.tracks[voices[0]], "Voice 1");
        assert_eq!(app.tracks[voices[1]], "Voice 2");
        // Asking again changes nothing and leaves no undo entry.
        let entries = app.history.undo_len();
        assert_eq!(app.voice_pool_ensure_recorded(2, None, None).unwrap(), 2);
        assert_eq!(app.history.undo_len(), entries);
        assert!(app.voice_pool_ensure_recorded(MAX_POOL_VOICES + 1, None, None).is_err());

        // One undo step takes the pool and its tracks; redo brings both back.
        assert!(matches!(undo(app), HistoryReplay::Applied(_)));
        assert_eq!(app.tracks.len(), before);
        assert!(app.pool_voice_tracks().is_empty());
        assert!(matches!(redo(app), HistoryReplay::Applied(_)));
        assert_eq!(app.pool_voice_tracks().len(), 2);
        assert!(app.is_pool_voice(voices[1]));

        let verse = app.combo_ensure_recorded("verse", None).unwrap();
        let chorus = app.combo_ensure_recorded("chorus", None).unwrap();
        let bus_of = |app: &App, name: &str| BusId(app.combo_named(name).unwrap().bus);
        let (verse_bus, chorus_bus) = (bus_of(app, "verse"), bus_of(app, "chorus"));
        app.sync_audio_clips();

        // A slice of the verse's vocals claims a voice, as the scheduler
        // does; the control pass routes the track and sets its strip.
        let state = std::sync::Arc::clone(&app.state);
        let slots = state.audio_player_slots();
        assert!(slots.pool.is_voice_track(voices[0]) && !slots.pool.is_voice_track(0));
        let claim = slots.pool.claim(verse, "vocals", 0, Some(1000), 0, |track| slots.slice_activity(track)).unwrap();
        assert_eq!(claim.track, voices[0]);
        slots.pool.set_strip(verse, "vocals", Some(true), Some(0.25), 0.0).unwrap();
        app.sync_voice_pool(0);
        let params = |track: usize| &state.pattern.track_params[track];
        assert_eq!(params(voices[0]).output(), TrackOutput::Bus(verse_bus));
        assert!(params(voices[0]).is_muted());
        assert_eq!(params(voices[0]).get_volume(), 0.25);
        // The other voice is untouched: free, on the mix, at its own fader.
        assert_eq!(params(voices[1]).output(), TrackOutput::Mix);
        assert!(!params(voices[1]).is_muted());

        // A fade runs linearly over rendered samples (48 kHz: 1 s), and
        // toggling mute mid-fade does not cancel or snap the ramp.
        slots.pool.set_strip(verse, "vocals", Some(false), Some(0.75), 1000.0).unwrap();
        app.sync_voice_pool(10_000);
        assert!(!params(voices[0]).is_muted());
        assert_eq!(params(voices[0]).get_volume(), 0.25);
        slots.pool.set_strip(verse, "vocals", Some(true), None, 0.0).unwrap();
        app.sync_voice_pool(34_000);
        assert!(params(voices[0]).is_muted());
        assert!((params(voices[0]).get_volume() - 0.5).abs() < 1e-4, "mute must not snap active fade");
        slots.pool.set_strip(verse, "vocals", Some(false), None, 0.0).unwrap();
        app.sync_voice_pool(58_000);
        assert!(!params(voices[0]).is_muted());
        assert_eq!(params(voices[0]).get_volume(), 0.75);
        app.sync_voice_pool(90_000);
        assert_eq!(params(voices[0]).get_volume(), 0.75);

        // The voice is over by sample 1000. A chorus chop takes the unused
        // voice first; with that one busy, the next takes the verse's old
        // voice, which moves to the chorus bus with a default strip.
        let first = slots.pool.claim(chorus, "drums", 2000, None, 2000, |track| slots.slice_activity(track)).unwrap();
        let second = slots.pool.claim(chorus, "bass", 2000, None, 2000, |track| slots.slice_activity(track)).unwrap();
        assert_eq!((first.track, second.track), (voices[1], voices[0]));
        app.sync_voice_pool(90_000);
        assert_eq!(params(voices[1]).output(), TrackOutput::Bus(chorus_bus));
        assert_eq!(params(voices[0]).output(), TrackOutput::Bus(chorus_bus));
        assert_eq!(params(voices[0]).get_volume(), crate::mixer_volume::default_fader());

        // Save and load: the tracks, combos and policy; no assignment.
        let project = app.capture_project("pool").unwrap();
        rig.reload("pool", project);
        let app = rig.app();
        app.sync_voice_pool(0);
        assert_eq!(app.pool_voice_tracks().iter().map(|(track, _)| *track).collect::<Vec<_>>(), voices);
        assert_eq!(app.combo_named("verse").map(|combo| combo.id), Some(verse));
        assert_eq!(app.combo_named("chorus").map(|combo| combo.id), Some(chorus));
        let slots = app.state.audio_player_slots();
        let snapshot = slots.pool.snapshot(0, |track| slots.slice_activity(track));
        assert_eq!(snapshot.steal, StealPolicy::Quietest);
        assert_eq!(snapshot.voices.len(), 2);
        assert!(snapshot.voices.iter().all(|voice| voice.owner.is_none()));
        assert!(snapshot.combos.iter().all(|combo| combo.strips.is_empty()));
    }

    #[test]
    fn a_strip_ramp_runs_linearly_from_its_start_and_holds_its_target() {
        let ramp = StripRamp { revision: 1, from: 0.8, to: 0.0, start_sample: 1000, samples: 4000 };
        assert_eq!(ramp.level_at(0), 0.8);
        assert_eq!(ramp.level_at(1000), 0.8);
        assert!((ramp.level_at(3000) - 0.4).abs() < 1e-6);
        assert_eq!(ramp.level_at(5000), 0.0);
        assert_eq!(ramp.level_at(9000), 0.0);
        let cut = StripRamp { samples: 0, ..ramp };
        assert_eq!(cut.level_at(1000), 0.0);
    }

    #[test]
    fn combos_are_named_once_get_a_bus_each_and_undo_with_it() {
        let mut rig = crate::app::test_rig::Rig::new();
        let app = rig.app();
        let buses = app.buses.len();
        let a = app.combo_ensure_recorded("verse", None).unwrap();
        let b = app.combo_ensure_recorded("chorus", None).unwrap();
        assert_ne!(a, b);
        assert_eq!(app.combo_ensure_recorded(" verse ", None).unwrap(), a, "the same combo by name");
        assert_eq!(app.buses.len(), buses + 2);
        let bus = app.combo_named("verse").unwrap().bus;
        assert_eq!(app.buses.iter().find(|channel| channel.id.0 == bus).unwrap().name, "verse");
        assert!(app.combo_ensure_recorded("  ", None).is_err());

        // The scheduler's table knows them by name and id.
        let pool = &app.state.audio_player_slots().pool;
        assert_eq!(pool.combo_named("chorus"), Some(b));

        app.combo_remove_recorded(a).unwrap();
        assert!(app.combo_named("verse").is_none());
        assert_eq!(app.buses.len(), buses + 1);
        assert_eq!(app.state.audio_player_slots().pool.combo_named("verse"), None);
        // A new combo of the name is a new combo: ids are not reused.
        let again = app.combo_ensure_recorded("verse", None).unwrap();
        assert!(again > b);

        assert!(matches!(crate::app::edit::undo(app), crate::app::history::HistoryReplay::Applied(_)));
        assert!(matches!(crate::app::edit::undo(app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.combo_named("verse").map(|combo| combo.id), Some(a));
        assert_eq!(app.buses.len(), buses + 2);
    }
}
