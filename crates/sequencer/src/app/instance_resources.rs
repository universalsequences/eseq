//! Tracks and buses owned by kind instances (spores-spec §5.5, the
//! "additional resource slots" instance-kinds spec §3 defers to a real second
//! user).
//!
//! An instance's `:sequencer` is the only resource the kind itself declares;
//! a package that builds a rig (Spores: eight stem tracks and three buses)
//! claims what it creates here. Ownership lives in
//! `ProjectInstances::owned` by stable id (`TrackId`, `BusId`), so it is
//! saved with the project, survives reordering, and rides every instance
//! edit's undo snapshot. Deleting the instance through
//! [`App::delete_instance_with_owned_recorded`] removes the owned tracks and
//! buses with it as ONE undo step; undo brings all of it back.

use super::edit::{rollback_history_to, squash_history_since};
use super::*;

/// A resource an instance can own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedResource {
    Track(crate::sequencer::TrackId),
    Bus(crate::sequencer::BusId),
}

/// What [`App::add_owned_track_of`] creates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedTrackKind {
    Sampler,
    Empty,
    Audio,
}

impl App {
    /// What instance `id` owns, resolved to current track indices (tracks
    /// deleted since are left out) and bus ids.
    pub fn instance_owned_resources(&self, id: u64) -> (Vec<usize>, Vec<u64>) {
        let Some(owned) = self.instances.owned.get(&id) else {
            return (Vec::new(), Vec::new());
        };
        let tracks = owned
            .tracks
            .iter()
            .filter_map(|track| self.track_registry.index_of(crate::sequencer::TrackId(*track)))
            .collect();
        let buses = owned
            .buses
            .iter()
            .copied()
            .filter(|bus| self.buses.iter().any(|existing| existing.id.0 == *bus))
            .collect();
        (tracks, buses)
    }

    /// Record that instance `id` owns `resource` (an undoable instance edit;
    /// owning twice is a no-op).
    pub fn instance_own_recorded(&mut self, id: u64, resource: OwnedResource) -> Result<(), String> {
        if !self.instances.contains(id) {
            return Err(format!("Instance {id} does not exist"));
        }
        match resource {
            OwnedResource::Track(track) if self.track_registry.index_of(track).is_none() => {
                return Err(format!("Track {track:?} does not exist"));
            }
            OwnedResource::Bus(bus) if !self.buses.iter().any(|existing| existing.id == bus) => {
                return Err(format!("Bus {bus:?} does not exist"));
            }
            _ => {}
        }
        self.apply_recorded_instance_mutation("Own resource", None, move |app| {
            let owned = app.instances.owned.entry(id).or_default();
            let (list, raw) = match resource {
                OwnedResource::Track(track) => (&mut owned.tracks, track.0),
                OwnedResource::Bus(bus) => (&mut owned.buses, bus.0),
            };
            if !list.contains(&raw) {
                list.push(raw);
            }
            Ok(())
        })
    }

    /// Create a blank sampler (`sampler`) or empty track owned by instance
    /// `id`, as one undo step. Returns the new track index.
    pub fn add_owned_track_recorded(&mut self, id: u64, sampler: bool) -> Result<usize, String> {
        self.add_owned_track_of(id, if sampler { OwnedTrackKind::Sampler } else { OwnedTrackKind::Empty })
    }

    /// Create a track of `kind` owned by instance `id`, as one undo step
    /// (an audio track plays the instance's session clips, spec
    /// docs/audio-session-clips-spec.md §10).
    pub fn add_owned_track_of(&mut self, id: u64, kind: OwnedTrackKind) -> Result<usize, String> {
        if !self.instances.contains(id) {
            return Err(format!("Instance {id} does not exist"));
        }
        self.compose_recorded("Add owned track", |app| {
            let track = match kind {
                OwnedTrackKind::Sampler => app.graph_controller().add_blank_sampler_track()?,
                OwnedTrackKind::Empty => app.graph_controller().add_empty_track()?,
                OwnedTrackKind::Audio => app.add_audio_track()?,
            };
            app.commit_created_track(track, "Add owned track")?;
            let track_id = app
                .track_registry
                .id_at(track)
                .ok_or_else(|| format!("Track {} has no stable identity", track + 1))?;
            app.instance_own_recorded(id, OwnedResource::Track(track_id))?;
            Ok(track)
        })
    }

    /// Create a bus named `name` owned by instance `id`, as one undo step.
    pub fn add_owned_bus_recorded(
        &mut self,
        id: u64,
        name: String,
    ) -> Result<crate::sequencer::BusId, String> {
        if !self.instances.contains(id) {
            return Err(format!("Instance {id} does not exist"));
        }
        self.compose_recorded("Add owned bus", |app| {
            let bus = app.add_bus_recorded(name)?;
            app.instance_own_recorded(id, OwnedResource::Bus(bus))?;
            Ok(bus)
        })
    }

    /// Delete instance `id` and every track and bus it owns, as one undo
    /// step. An instance owning nothing deletes exactly like
    /// [`App::delete_instance_recorded`].
    pub fn delete_instance_with_owned_recorded(
        &mut self,
        id: u64,
    ) -> Result<crate::project::ProjectInstance, String> {
        let owned = self.instances.owned.get(&id).cloned().unwrap_or_default();
        if owned.is_empty() {
            return self.delete_instance_recorded(id);
        }
        let (tracks, buses) = self.instance_owned_resources(id);
        self.compose_recorded("Delete instance", |app| {
            app.apply_recorded_instance_mutation("Release owned", None, move |app| {
                app.instances.owned.remove(&id);
                Ok(())
            })?;
            let removed = app.delete_instance_recorded(id)?;
            for bus in buses {
                app.delete_bus_recorded(crate::sequencer::BusId(bus))?;
            }
            if !tracks.is_empty() {
                // The graph keeps one live track: if the instance owns every
                // track, a fresh blank sampler stays behind (as deleting a
                // group that owns every track does).
                if tracks.len() >= app.tracks.len() {
                    let replacement = app.graph_controller().add_blank_sampler_track()?;
                    app.commit_created_track(replacement, "Replace deleted tracks")?;
                }
                app.delete_tracks_recorded(tracks)?;
            }
            Ok(removed)
        })
    }

    /// Run `apply` (several recorded edits) as one undo entry labelled
    /// `label`; on error, roll history and model back to before it.
    pub(super) fn compose_recorded<T>(
        &mut self,
        label: &'static str,
        apply: impl FnOnce(&mut App) -> Result<T, String>,
    ) -> Result<T, String> {
        let checkpoint = self.history.clone();
        let checkpoint_len = self.history.undo_len();
        match apply(self) {
            Ok(value) => {
                squash_history_since(self, checkpoint_len, label);
                Ok(value)
            }
            Err(error) => match rollback_history_to(self, checkpoint) {
                Ok(()) => Err(error),
                Err(rollback) => Err(format!(
                    "{label} failed ({error}); rolling it back also failed ({rollback:?})"
                )),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::edit::{redo, undo};
    use crate::app::test_rig::Rig;

    const KIND: &str = "scratch:rig";

    fn rig_with_kind() -> Rig {
        crate::lisp_host::clear_kind_registry();
        let mut rig = Rig::new();
        let mut runtime = eseqlisp::Runtime::new();
        crate::lisp_host::register_graph_authoring_natives(&mut runtime, Arc::clone(&rig.app().state));
        runtime.eval_str("(def-kind rig :state ((x 0)))").expect("def-kind");
        rig
    }

    fn bus_ids(app: &App) -> Vec<u64> {
        app.buses.iter().map(|bus| bus.id.0).collect()
    }

    #[test]
    fn owned_tracks_and_buses_go_with_the_instance_and_come_back_on_undo() {
        let mut rig = rig_with_kind();
        let app = rig.app();
        let id = app
            .create_instance_recorded(KIND, crate::project::ProjectInstanceOwner::Project, None)
            .expect("create");
        // One track the instance does not own (the graph keeps at least one).
        app.graph_controller().add_empty_track().unwrap();
        let tracks_before = app.tracks.len();
        let buses_before = bus_ids(app);
        let a = app.add_owned_track_recorded(id, true).expect("track a");
        let b = app.add_owned_track_recorded(id, false).expect("track b");
        let bus = app.add_owned_bus_recorded(id, "Rhythm".to_string()).expect("bus");
        assert_eq!(app.tracks.len(), tracks_before + 2);
        assert_eq!(app.instance_owned_resources(id), (vec![a, b], vec![bus.0]));

        // Each add is one undo step.
        undo(app);
        assert_eq!(bus_ids(app), buses_before);
        assert_eq!(app.instance_owned_resources(id).1, Vec::<u64>::new());
        redo(app);
        assert_eq!(app.instance_owned_resources(id), (vec![a, b], vec![bus.0]));

        // Save/load: ownership is part of the saved instance list.
        let json = serde_json::to_value(&app.instances).unwrap();
        assert!(json.get("owned").is_some(), "{json}");
        let back: crate::project::ProjectInstances = serde_json::from_value(json).unwrap();
        assert_eq!(back, app.instances);

        // Delete: instance, both tracks and the bus, in ONE undo step.
        app.delete_instance_with_owned_recorded(id).expect("delete");
        assert!(!app.instances.contains(id));
        assert_eq!(app.tracks.len(), tracks_before);
        assert_eq!(bus_ids(app), buses_before);
        assert!(app.instances.owned.get(&id).is_none());

        undo(app);
        assert!(app.instances.contains(id));
        assert_eq!(app.tracks.len(), tracks_before + 2);
        assert!(bus_ids(app).contains(&bus.0));
        assert_eq!(app.instance_owned_resources(id), (vec![a, b], vec![bus.0]));

        redo(app);
        assert!(!app.instances.contains(id));
        assert_eq!(app.tracks.len(), tracks_before);
        assert_eq!(bus_ids(app), buses_before);
        crate::lisp_host::clear_kind_registry();
    }

    #[test]
    fn an_instance_owning_nothing_deletes_as_before() {
        let mut rig = rig_with_kind();
        let app = rig.app();
        let id = app
            .create_instance_recorded(KIND, crate::project::ProjectInstanceOwner::Project, None)
            .expect("create");
        let tracks = app.tracks.len();
        app.delete_instance_with_owned_recorded(id).expect("delete");
        assert!(!app.instances.contains(id));
        assert_eq!(app.tracks.len(), tracks);
        undo(app);
        assert!(app.instances.contains(id));
        crate::lisp_host::clear_kind_registry();
    }
}
