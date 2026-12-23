use super::super::*;

impl SequencerState {
    pub fn scene_track_pattern_id(&self, scene: usize, track: usize) -> Option<PatternId> {
        self.pattern
            .scenes
            .lock()
            .unwrap()
            .scenes
            .get(scene)?
            .cells
            .get(track)
            .copied()
            .flatten()
    }

    pub fn track_pattern_cells(&self, track: usize) -> Vec<TrackPatternCellView> {
        let mut cells = self
            .pattern
            .scenes
            .lock()
            .unwrap()
            .track_pattern_cells(track);
        self.silence_track_pattern_cells(track, &mut cells);
        cells
    }

    /// Every track's [`Self::track_pattern_cells`] with its scene-bank
    /// membership (`ProjectScenes::track_pattern_bank_indices`), under one
    /// scenes lock.
    pub fn tracks_pattern_cells(
        &self,
        tracks: usize,
    ) -> Vec<(
        Vec<TrackPatternCellView>,
        std::collections::HashMap<PatternId, Vec<usize>>,
    )> {
        let mut all: Vec<_> = {
            let scenes = self.pattern.scenes.lock().unwrap();
            (0..tracks)
                .map(|track| {
                    let cells = scenes.track_pattern_cells(track);
                    (cells, scenes.track_pattern_bank_indices(track))
                })
                .collect()
        };
        for (track, (cells, _)) in all.iter_mut().enumerate() {
            self.silence_track_pattern_cells(track, cells);
        }
        all
    }

    /// No grid clip is "playing" while the lane is silenced (an
    /// explicit-empty song row / deleted timeline clip) or while the
    /// mirrored song row is playing a take on it (takes spec 11.2) — the
    /// scene-cell fallback in `active_effective` would otherwise show the
    /// scene's clip as audible when it isn't.
    fn silence_track_pattern_cells(&self, track: usize, cells: &mut [TrackPatternCellView]) {
        let take_lane = track < 64 && self.song_take_lane_mask() >> track & 1 == 1;
        if take_lane || self.is_scene_silenced(track) {
            for cell in cells {
                cell.active_effective = false;
            }
        }
    }

    /// Repaint the live grid from the current scene's cells, dropping
    /// whatever song playback left there. Song rows own the live lanes while
    /// they play — including silencing a lane the row resolves nothing for
    /// (takes spec 6.1) — and that state is transport state, not the scene's:
    /// leaving song playback with it still applied shows a scene whose clips
    /// are visible but not launched.
    ///
    /// Unlike `launch_scene` this never saves the mirror back: the mirror
    /// holds the song's row content, not this scene's, so capturing it would
    /// write the arrangement over the scene's patterns.
    pub fn resync_live_grid_to_current_scene(&self) {
        // The mirror is about to be rewritten from the scene cells; a
        // borrowed device lane would be silently clobbered (takes spec 16.2).
        // The App rebinds on its next tick.
        self.release_bound_device_state();
        let scene_idx = self.current_scene_index();
        // Latched lanes are the performer's (Ableton back-to-arrangement
        // semantics: the latch survives transport stop) — their live grid
        // must not be re-launched from the scene until the latch clears.
        let latched = self.song_manual_latch_mask();
        let mut scenes = self.pattern.scenes.lock().unwrap();
        // The latch survives the stop, and so must its override pin:
        // `launch_scene` clears every override, but a latched lane that
        // loses its pin is stale with no self-write carve-out — every
        // masked save-back skips it, device edits made while stopped never
        // reach the pool entity, and the next Play re-launches the pool's
        // stale sound over them.
        let pinned: Vec<(usize, PatternId)> = scenes
            .track_overrides
            .iter()
            .enumerate()
            .take(64)
            .filter(|(track, _)| latched >> track & 1 == 1)
            .filter_map(|(track, id)| id.map(|id| (track, id)))
            .collect();
        let Some(launched) = scenes.launch_scene(scene_idx) else {
            return;
        };
        for (track, id) in pinned {
            if let Some(slot) = scenes.track_overrides.get_mut(track) {
                *slot = Some(id);
            }
        }
        for (track, data) in launched.into_iter().enumerate() {
            if latched >> track.min(63) & 1 == 1 {
                continue;
            }
            match data {
                Some(data) => {
                    data.restore_to(self, track);
                    self.set_scene_silenced(track, false);
                }
                None => {
                    self.clear_live_track_note_content(track);
                    self.set_scene_silenced(track, true);
                }
            }
            // View-independent active sound (§2.10): Stop restores the current
            // scene cell's note grid above, while preserving the track's own
            // `active_sound` (`track_sounds[track]`) in the device mirror so
            // stopping playback never snaps an explicitly forked sound back to
            // an older scene. When `track_sounds[track]` shares refs with the
            // cell (the common case), `restore_to` above already installed it.
            if scenes.track_sound_diverges_from_effective(track) {
                if let Some(active) = scenes.track_sound_data(track) {
                    active.restore_device_state_to(self, track);
                }
            }
        }
        self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
        drop(scenes);
        self.schedule_mod_resync();
        self.publish_scheduler_snapshot();
    }

    pub fn launch_scene(
        &self,
        scene_idx: usize,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Option<Vec<(i32, String, u32)>> {
        self.launch_scene_profiled(
            scene_idx,
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        )
        .map(|result| result.sample_ids)
    }

    /// `launch_scene` for the control-side mirror of a scheduler-applied
    /// boundary launch: no pattern-epoch bump (the audio callback drops
    /// in-flight scheduled events whose stamped epoch no longer matches, and
    /// the scheduler already made the scene audible at the boundary from its
    /// prebuilt snapshot — the same contract as `apply_song_row`).
    pub fn launch_scene_mirror(
        &self,
        scene_idx: usize,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Option<Vec<(i32, String, u32)>> {
        self.launch_scene_profiled_with_epoch(
            scene_idx,
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
            false,
        )
        .map(|result| result.sample_ids)
    }

    pub fn launch_scene_profiled(
        &self,
        scene_idx: usize,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Option<PatternSwitchResult> {
        self.launch_scene_profiled_with_epoch(
            scene_idx,
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_scene_profiled_with_epoch(
        &self,
        scene_idx: usize,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
        bump_pattern_epoch: bool,
    ) -> Option<PatternSwitchResult> {
        let total_started = Instant::now();
        let mut profile = PatternSwitchProfile::default();

        let started = Instant::now();
        let current_snapshot = self.capture_current_pattern_snapshot(
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        );
        // The capture no longer releases device loans (takes spec 18.1 step
        // 3: it captures the scene-effective device state for borrowed lanes
        // instead); this path overwrites the mirror below, so drop the loans
        // here — the App re-binds on its next sync.
        // Read BEFORE the release below: the snapshot substituted borrowed
        // lanes' device halves with their cells' (see `masked_save_masks`).
        let save_masks = self.masked_save_masks();
        self.release_bound_device_state();
        profile.capture_current_snapshot = started.elapsed();

        let (sample_ids, snapshot_source) = {
            let started = Instant::now();
            let mut scenes = self.pattern.scenes.lock().unwrap();
            profile.scene_lock_wait = started.elapsed();

            let current_scene = self.current_scene_index();
            if scene_idx >= scenes.scene_count() {
                return None;
            }

            let started = Instant::now();
            scenes.save_scene_snapshot_masked(current_scene, current_snapshot, save_masks.0, save_masks.1, save_masks.2);
            profile.save_current_snapshot = started.elapsed();

            let started = Instant::now();
            let launched = scenes.launch_scene(scene_idx)?;
            // Explicit scene launch updates every track's active sound to the
            // launched scene's sounds (§2.10).
            scenes.sync_all_track_sounds_to_effective();
            profile.launch_scene_data = started.elapsed();

            let started = Instant::now();
            for (track, data) in launched.iter().enumerate() {
                if let Some(data) = data {
                    data.restore_to(self, track);
                    self.set_scene_silenced(track, false);
                } else {
                    // No pattern in this scene (bare/cleared cell): present
                    // an empty step grid, not the previous scene's notes, and
                    // keep the mirror synced with the cell's active sound.
                    self.clear_live_track_note_content(track);
                    self.set_scene_silenced(track, true);
                    if let Some(active) = scenes.track_sound_data(track) {
                        active.restore_device_state_to(self, track);
                    }
                }
            }
            profile.restore_tracks = started.elapsed();

            let started = Instant::now();
            let sample_ids = scenes.scene_sample_ids(scene_idx).unwrap_or_default();
            profile.collect_sample_ids = started.elapsed();

            let started = Instant::now();
            self.pattern
                .current_pattern
                .store(scene_idx as u32, Ordering::Relaxed);
            self.pattern
                .num_patterns
                .store(scenes.scene_count() as u32, Ordering::Relaxed);
            if bump_pattern_epoch {
                self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
            }
            profile.update_pattern_atoms = started.elapsed();

            let metadata = scenes.current_scene_metadata();
            let scene_slots = scenes.current_scene_slots();
            let project_process_chain = scenes.current_project_process_chain();
            let snapshot_source = launched
                .into_iter()
                .collect::<Option<Vec<_>>>()
                .map(|mut tracks| {
                    // The launched scene owns which rack slots play
                    // (docs/rig-spec.md §3.2); the mirror keeps stored flags.
                    for (track, data) in tracks.iter_mut().enumerate() {
                        scenes.resolve_scene_track_pattern(scene_idx, track, data);
                    }
                    (
                        tracks,
                        metadata.0,
                        metadata.1,
                        metadata.2,
                        scene_slots,
                        project_process_chain,
                    )
                });

            (sample_ids, snapshot_source)
        };

        let started = Instant::now();
        self.schedule_mod_resync();
        profile.schedule_mod_resync = started.elapsed();

        let started = Instant::now();
        if let Some((
            tracks,
            mod_connections,
            neural_networks,
            graph_overrides,
            scene_slots,
            project_process_chain,
        )) = snapshot_source
        {
            self.publish_scheduler_snapshot_from_track_pattern_data(
                &tracks,
                mod_connections,
                neural_networks,
                graph_overrides,
                scene_slots,
                project_process_chain,
            );
        } else {
            self.publish_scheduler_snapshot();
        }
        profile.publish_scheduler_snapshot = started.elapsed();
        profile.total = total_started.elapsed();

        Some(PatternSwitchResult {
            sample_ids,
            profile,
        })
    }

    pub fn launch_track_pattern(
        &self,
        track: usize,
        pattern_id: PatternId,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> bool {
        self.launch_track_pattern_with_epoch(
            track, pattern_id, num_tracks, buffer_ids, sample_rates, names, instrument_types, true,
        )
    }

    /// `launch_track_pattern`; the control-side mirror of a launch the
    /// scheduler applied leaves the pattern epoch alone (see
    /// `launch_scene_mirror`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn launch_track_pattern_with_epoch(
        &self,
        track: usize,
        pattern_id: PatternId,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
        bump_pattern_epoch: bool,
    ) -> bool {
        if track >= num_tracks {
            return false;
        }
        let current_snapshot = self.capture_current_pattern_snapshot(
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        );
        // The capture no longer releases device loans (takes spec 18.1 step
        // 3: it captures the scene-effective device state for borrowed lanes
        // instead); this path overwrites the mirror below, so drop the loans
        // here — the App re-binds on its next sync.
        // Read BEFORE the release below: the snapshot substituted borrowed
        // lanes' device halves with their cells' (see `masked_save_masks`).
        let save_masks = self.masked_save_masks();
        self.release_bound_device_state();
        let launched = {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            let current_scene = self.current_scene_index();
            if !scenes.save_scene_snapshot_masked(current_scene, current_snapshot, save_masks.0, save_masks.1, save_masks.2) {
                return false;
            }
            let launched = scenes.launch_track_pattern(track, pattern_id);
            if launched.is_some() {
                scenes.sync_track_sound_to_effective(track);
            }
            launched
        };
        let Some(data) = launched else {
            return false;
        };
        data.restore_to(self, track);
        self.set_scene_silenced(track, false);
        if bump_pattern_epoch {
            self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
        }
        self.publish_scheduler_snapshot();
        true
    }

    pub fn launch_scene_tracks(
        &self,
        scene: usize,
        tracks: &[usize],
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> bool {
        self.launch_scene_tracks_with_epoch(
            scene,
            tracks,
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
            true,
        )
    }

    /// `launch_scene_tracks` for the control-side mirror of a
    /// scheduler-applied boundary launch — no pattern-epoch bump (see
    /// `launch_scene_mirror`).
    #[allow(clippy::too_many_arguments)]
    pub fn launch_scene_tracks_mirror(
        &self,
        scene: usize,
        tracks: &[usize],
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> bool {
        self.launch_scene_tracks_with_epoch(
            scene,
            tracks,
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_scene_tracks_with_epoch(
        &self,
        scene: usize,
        tracks: &[usize],
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
        bump_pattern_epoch: bool,
    ) -> bool {
        if tracks.is_empty() || tracks.iter().any(|track| *track >= num_tracks) {
            return false;
        }
        let current_snapshot = self.capture_current_pattern_snapshot(
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        );
        // The capture no longer releases device loans (takes spec 18.1 step
        // 3: it captures the scene-effective device state for borrowed lanes
        // instead); this path overwrites the mirror below, so drop the loans
        // here — the App re-binds on its next sync.
        // Read BEFORE the release below: the snapshot substituted borrowed
        // lanes' device halves with their cells' (see `masked_save_masks`).
        let save_masks = self.masked_save_masks();
        self.release_bound_device_state();
        let launched = {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            if scene >= scenes.scene_count() {
                return false;
            }
            // Validate the target before saving the current live state. Saving
            // is a mutation too, and a rejected launch must be side-effect free.
            if tracks.iter().any(|track| {
                scenes
                    .scenes
                    .get(scene)
                    .and_then(|scene| scene.cells.get(*track))
                    .copied()
                    .flatten()
                    .and_then(|id| scenes.track_pools.get(*track)?.get(id))
                    .is_none()
            }) {
                return false;
            }
            let current_scene = self.current_scene_index();
            if !scenes.save_scene_snapshot_masked(current_scene, current_snapshot, save_masks.0, save_masks.1, save_masks.2) {
                return false;
            }
            let launched = scenes.launch_scene_tracks(scene, tracks);
            if launched.is_some() {
                for &track in tracks {
                    scenes.sync_track_sound_to_effective(track);
                }
            }
            launched
        };
        let Some(launched) = launched else {
            return false;
        };
        for (track, data) in launched {
            data.restore_to(self, track);
            self.set_scene_silenced(track, false);
        }
        if bump_pattern_epoch {
            self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
        }
        self.publish_scheduler_snapshot();
        true
    }

    /// Apply a `TrackStop` launch (the mixer's clip stop): save the live
    /// state back as any launch does, then silence `track` whatever it
    /// plays — its override drops and its live grid blanks as a cleared
    /// cell's does (track-sound spec §2.3); its devices stay. The scene's
    /// cells are untouched. `bump_pattern_epoch` as for
    /// `launch_scene_tracks` (false for the scheduler-applied mirror).
    #[allow(clippy::too_many_arguments)]
    pub fn stop_track_lane(
        &self,
        track: usize,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
        bump_pattern_epoch: bool,
    ) -> bool {
        if track >= num_tracks {
            return false;
        }
        let current_snapshot = self.capture_current_pattern_snapshot(
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        );
        // Read before the release, as `launch_scene_tracks_with_epoch` does.
        let save_masks = self.masked_save_masks();
        self.release_bound_device_state();
        {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            let current_scene = self.current_scene_index();
            if !scenes.save_scene_snapshot_masked(current_scene, current_snapshot, save_masks.0, save_masks.1, save_masks.2) {
                return false;
            }
            let Some(slot) = scenes.track_overrides.get_mut(track) else {
                return false;
            };
            *slot = None;
        }
        self.clear_live_track_note_content(track);
        self.set_scene_silenced(track, true);
        if bump_pattern_epoch {
            self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
        }
        self.publish_scheduler_snapshot();
        true
    }

    /// Prebuild the scheduler snapshot a quantized launch would make audible
    /// (the per-row preflight pattern, docs/song-mode-spec.md 9, applied to
    /// session launches): the target scene's cells resolved against the
    /// pattern pools, materialized as one complete `Arc<SequencerSnapshot>`
    /// outside the audio path. The scheduler swaps to it exactly at the
    /// quantize boundary; the control-side mirror follows via the due drain.
    ///
    /// Read-only — nothing is launched, saved, or published here; the launch
    /// may still be replaced or canceled before its boundary.
    ///
    /// For a `SceneTracks` target the snapshot still carries the full target
    /// scene; the scheduler merges only the masked tracks over the live base
    /// snapshot per chunk. Returns `None` when the target does not fully
    /// resolve (missing scene, missing masked cell) — the caller falls back
    /// to the legacy control-side apply, which surfaces the launch error.
    pub fn preflight_pattern_launch_snapshot(
        &self,
        target: &crate::quantized_launch::PatternLaunchTarget,
    ) -> Option<Arc<SequencerSnapshot>> {
        use crate::quantized_launch::PatternLaunchTarget;
        let stop_mask;
        let (scene_idx, mask) = match target {
            PatternLaunchTarget::Scene { scene } => (*scene, None),
            PatternLaunchTarget::SceneTracks { scene, tracks } => (*scene, Some(tracks)),
            // A stop is a one-track launch of the playing scene with that
            // lane forced silent (below).
            PatternLaunchTarget::TrackStop { track } => {
                stop_mask = vec![*track];
                (self.current_scene_index(), Some(&stop_mask))
            }
            // A clip launch is a one-track launch too, of a pool pattern
            // rather than the scene's cell.
            PatternLaunchTarget::TrackPattern { track, .. } => {
                stop_mask = vec![*track];
                (self.current_scene_index(), Some(&stop_mask))
            }
        };
        let staged = {
            let scenes = self.pattern.scenes.lock().unwrap();
            let scene = scenes.scenes.get(scene_idx)?;
            let track_count = scenes.track_pools.len();
            let placeholder = PatternSnapshot::new_default(1, &[]).track_pattern_data(0)?;
            let mut track_data = Vec::with_capacity(track_count);
            let mut silenced = Vec::with_capacity(track_count);
            let stopped = match target {
                PatternLaunchTarget::TrackStop { track } => Some(*track),
                _ => None,
            };
            for track in 0..track_count {
                if stopped == Some(track) {
                    track_data.push(placeholder.clone());
                    silenced.push(true);
                    continue;
                }
                let cell = match target {
                    PatternLaunchTarget::TrackPattern { track: launched, pattern }
                        if *launched == track => Some(PatternId(*pattern)),
                    _ => scene.cells.get(track).copied().flatten(),
                };
                match cell {
                    Some(id) => {
                        let Some(data) = scenes
                            .track_pools
                            .get(track)
                            .and_then(|pool| pool.get(id))
                        else {
                            // A launched cell that doesn't resolve: bail so
                            // the control-side apply reports the error.
                            if mask.is_none_or(|tracks| tracks.contains(&track)) {
                                return None;
                            }
                            track_data.push(placeholder.clone());
                            silenced.push(true);
                            continue;
                        };
                        // Which rack slots play follows the scene (rig spec
                        // §3.2); a per-track launch keeps the playing one's.
                        let mut data = data;
                        let owner = if mask.is_some() { scenes.current_scene } else { scene_idx };
                        scenes.resolve_scene_track_pattern(owner, track, &mut data);
                        track_data.push(data);
                        silenced.push(false);
                    }
                    None => {
                        // A track-mask launch requires every masked cell
                        // (`MissingSceneCell` on the apply path).
                        if mask.is_some_and(|tracks| tracks.contains(&track)) {
                            return None;
                        }
                        track_data.push(placeholder.clone());
                        silenced.push(true);
                    }
                }
            }
            // A per-track launch keeps the playing scene's kits and
            // project-owned instances on/off, as it keeps its slot enables;
            // a scene launch takes its target's (docs/rig-spec.md §3.2, §6,
            // §10).
            let parking = scenes.scene_parking(if mask.is_some() {
                scenes.current_scene
            } else {
                scene_idx
            });
            (
                track_data,
                silenced,
                parking,
                scene.mod_connections.clone(),
                scene.neural_networks.clone(),
                // Composed like the live scene's: a rack-owned graph's
                // overrides live in the scene's rack clip.
                scenes.composed_graph_overrides(scene_idx),
                scene.scene_slots.clone(),
                scene.project_process_chain.clone(),
            )
        };
        let (
            track_data,
            silenced,
            parking,
            mod_connections,
            neural_networks,
            graph_overrides,
            scene_slots,
            chain,
        ) = staged;
        let mut snapshot = SequencerSnapshot::capture_from_track_pattern_data(
            self,
            &track_data,
            mod_connections,
            neural_networks,
            graph_overrides,
            scene_slots,
            chain,
            parking,
        );
        // Only ever scheduled while the transport is playing; stamp it so
        // the deterministic clock treats it as playing regardless of the
        // transport state at preflight time (mirrors song-row preflight).
        snapshot.transport.playing = true;
        snapshot.transport.current_pattern = scene_idx;
        for (track, silenced) in silenced.iter().enumerate() {
            if *silenced {
                let mut track_snapshot = (*snapshot.tracks[track]).clone();
                track_snapshot.scene_silenced = true;
                snapshot.tracks[track] = Arc::new(track_snapshot);
            }
        }
        Some(Arc::new(snapshot))
    }

    /// Apply one song row as a single operation (docs/song-mode-spec.md 9):
    /// resolve the scene plus the row's COMPLETE override set (an override
    /// absent from the row is inactive even if one was live), mutate
    /// `ProjectScenes` current scene and overrides atomically, restore every
    /// track's live state, and publish exactly one scheduler snapshot. Never
    /// a launch sequence — a rejected row is side-effect free.
    ///
    /// `bump_pattern_epoch` must be true when applying a row while the
    /// transport is stopped (song start) and false for the control-side
    /// mirror of a scheduler-driven row transition: the audio callback drops
    /// in-flight scheduled events whose stamped epoch no longer matches, and
    /// during song playback the scheduler has already made the row audible
    /// sample-accurately from its prebuilt snapshot.
    ///
    /// Returns the per-track effective sample bindings (buffer id, name,
    /// sample rate) so the caller can rebind sampler buffers, mirroring
    /// `launch_scene`.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_song_row(
        &self,
        scene: usize,
        overrides: &[(usize, Option<PatternId>)],
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
        bump_pattern_epoch: bool,
    ) -> Result<Vec<(i32, String, u32)>, String> {
        self.apply_song_row_latched(
            scene,
            overrides,
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
            bump_pattern_epoch,
            0,
            false,
            0,
        )
    }

    /// `apply_song_row` with a manual-override latch mask (takes spec 10):
    /// latched tracks keep their live state, their session override slot,
    /// and their silencing untouched — the song's mirror leaves them to the
    /// performer until Back to Song clears the latch.
    ///
    /// `scene_latched` marks a manual SCENE launch holding the scene-level
    /// authority too: the session's current scene, the `current_pattern`
    /// atomic, and the row save-back all stay the performer's — only the
    /// per-lane restores for non-latched lanes (take lanes, per-track Back
    /// to Song) still follow the row. Moving the scene identity here would
    /// audibly re-key every scene-indexed reactive binding and misfile the
    /// next save-back into the row's scene.
    ///
    /// `device_hold_mask` marks lanes whose device loan must survive the
    /// apply because the row resolves them to the source already borrowed
    /// (takes spec §17.3's gap hold is the audible case). Releasing those
    /// would repaint their mirror from the lane owner and let the caller's
    /// defaults push hand that to the engine, for the window before the
    /// binding sync re-borrows — an audible snap to a sound the user never
    /// dialed in.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_song_row_latched(
        &self,
        scene: usize,
        overrides: &[(usize, Option<PatternId>)],
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
        bump_pattern_epoch: bool,
        latched_mask: u64,
        scene_latched: bool,
        device_hold_mask: u64,
    ) -> Result<Vec<(i32, String, u32)>, String> {
        let latched = |track: usize| track < 64 && latched_mask >> track & 1 == 1;
        if overrides.iter().any(|(track, _)| *track >= num_tracks) {
            return Err("Song row override targets a track that does not exist".to_string());
        }
        let current_snapshot = (!scene_latched).then(|| {
            self.capture_current_pattern_snapshot(
                num_tracks,
                buffer_ids,
                sample_rates,
                names,
                instrument_types,
            )
        });
        // The capture no longer releases device loans (it captures the
        // scene-effective device state for borrowed lanes instead, takes
        // spec 18.1 step 3); the per-lane restores below overwrite the
        // mirror, so the loans must still be dropped here.
        // Read BEFORE the release below: the snapshot substituted borrowed
        // lanes' device halves with their cells' (see `masked_save_masks`).
        let save_masks = self.masked_save_masks();
        // `device_hold_mask` lanes keep their loan: the row resolves them to
        // the source that is already borrowed, so releasing would repaint
        // the mirror from the lane owner and push that at the engine for the
        // window before the binding sync re-borrows (takes spec §17.3).
        self.release_bound_device_state_except(device_hold_mask);
        let launched = {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            if scene >= scenes.scene_count() {
                return Err(format!("Song row references scene {} which does not exist", scene + 1));
            }
            // Resolve the complete row state before mutating anything so a
            // rejected row leaves scenes, overrides, and live state intact.
            // Per lane: (track, session override id, the pattern whose state
            // the mirror takes, whether the row plays a TAKE there, and — for
            // a take lane — the chunk whose SOUND the lane is actually
            // playing.
            let mut resolved: Vec<(
                usize,
                Option<PatternId>,
                Option<TrackPatternData>,
                bool,
                Option<TrackPatternData>,
            )> = Vec::with_capacity(num_tracks);
            for track in 0..num_tracks {
                if latched(track) {
                    continue;
                }
                // `Some(None)` is an explicit-empty override: the track is
                // silenced for the row and must NOT fall back to the scene
                // cell. Only an absent override resolves through the scene.
                let override_entry = overrides
                    .iter()
                    .find(|(over_track, _)| *over_track == track)
                    .map(|(_, id)| *id);
                // Take-claimed chunks never reach the session surface (takes
                // spec 11.2): the scheduler plays the take from the runtime
                // song's own row snapshots, so the mirror must NOT paint the
                // chunk into the live grid or the session override slot —
                // doing so leaks the take into the step sequencer, and the
                // next row's save-back then writes take content over pool
                // patterns (or mints one for a bare track). A take lane's
                // session identity stays the scene cell.
                let take_lane = matches!(
                    override_entry,
                    Some(Some(id)) if scenes
                        .take_pools
                        .get(track)
                        .is_some_and(|takes| takes.is_claimed(id))
                );
                // The take's own chunk, read BEFORE the take-lane rewrite
                // below drops the override: its device half is the sound the
                // lane is audibly playing (takes spec §17.2 — every chunk
                // shares the take's one Patch/Mix pair).
                let take_sound = take_lane
                    .then(|| override_entry.flatten())
                    .flatten()
                    .and_then(|id| scenes.track_pools.get(track)?.get(id));
                let override_entry = if take_lane { None } else { override_entry };
                let override_id = override_entry.flatten();
                let effective = match override_entry {
                    Some(explicit) => explicit,
                    None => scenes
                        .scenes
                        .get(scene)
                        .and_then(|scene| scene.cells.get(track))
                        .copied()
                        .flatten(),
                };
                let data = match effective {
                    Some(id) => Some(
                        scenes
                            .track_pools
                            .get(track)
                            .and_then(|pool| pool.get(id))
                            .ok_or_else(|| {
                                format!(
                                    "Song row resolves track {} to pattern {} which is not \
                                     in the track's pattern pool",
                                    track + 1,
                                    id.0
                                )
                            })?,
                    ),
                    None => None,
                };
                resolved.push((track, override_id, data, take_lane, take_sound));
            }
            if let Some(current_snapshot) = current_snapshot {
                let current_scene = self.current_scene_index();
                if !scenes.save_scene_snapshot_masked(current_scene, current_snapshot, save_masks.0, save_masks.1, save_masks.2) {
                    return Err("Could not save the outgoing session state".to_string());
                }
                scenes.current_scene = scene;
            }
            for (track, slot) in scenes.track_overrides.iter_mut().enumerate() {
                if !latched(track) {
                    *slot = None;
                }
            }
            for (track, override_id, _, _, _) in &resolved {
                if override_id.is_some() {
                    if let Some(slot) = scenes.track_overrides.get_mut(*track) {
                        *slot = *override_id;
                    }
                }
            }
            let sample_ids: Vec<(i32, String, u32)> = (0..num_tracks)
                .map(|track| {
                    if latched(track) {
                        // Latched lanes keep their current (performer's)
                        // binding.
                        scenes
                            .effective_track_pattern(track)
                            .map(|data| data.sample_id.clone())
                            .unwrap_or((-1, String::new(), 44_100))
                    } else {
                        let entry = resolved.iter().find(|(t, _, _, _, _)| *t == track);
                        match entry {
                            // A take lane plays the TAKE's sound (§17.2), so
                            // it plays the take's sample too — handing the
                            // voices the scene cell's would revert every
                            // sample picked since that cell was seeded, on
                            // every playback (the device half below already
                            // restores the take's, bead eseq-wypz).
                            Some((_, _, _, true, Some(take_sound)))
                                if take_sound.sample_id.0 >= 0 =>
                            {
                                take_sound.sample_id.clone()
                            }
                            Some((_, _, Some(data), _, _)) => data.sample_id.clone(),
                            // A take lane with no scene cell keeps its
                            // current binding — the lane is audibly playing
                            // its take, not being silenced or rebound.
                            Some((_, _, None, true, _)) => scenes
                                .effective_track_pattern(track)
                                .map(|data| data.sample_id.clone())
                                .unwrap_or((-1, String::new(), 44_100)),
                            _ => (-1, String::new(), 44_100),
                        }
                    }
                })
                .collect();
            let launched: Vec<(usize, Option<TrackPatternData>, bool, Option<TrackPatternData>)> =
                resolved
                    .into_iter()
                    .map(|(track, _, data, take_lane, take_sound)| {
                        (track, data, take_lane, take_sound)
                    })
                    .collect();
            (launched, sample_ids)
        };
        let (launched, sample_ids) = launched;
        // Publish which lanes this row plays a take on (takes spec 11.2 UX):
        // the clip grid suppresses its "playing" marker for them. Latched
        // lanes are absent from `launched` and their bits were cleared when
        // the latch was set — the performer's launch is what plays there.
        let mut take_mask = 0u64;
        for (track, _, take_lane, _) in &launched {
            if *take_lane && *track < 64 {
                take_mask |= 1u64 << *track;
            }
        }
        self.set_song_take_lane_mask(take_mask);
        for (track, data, take_lane, take_sound) in launched {
            match data {
                Some(data) => {
                    data.restore_to(self, track);
                    // A take lane's SESSION identity is the scene cell (the
                    // live grid keeps showing the cell's steps), but its
                    // SOUND is the take's — the cell's device half is not
                    // what the lane is playing. Restoring it would put a
                    // sound the user never dialed in behind the panel and,
                    // via the caller's defaults push, at the engine, until
                    // the binding sync re-borrows the take a step later
                    // (bead eseq-wypz). Audible whenever the cell and the
                    // take have diverged.
                    if let Some(take_sound) = take_sound.as_ref() {
                        take_sound.restore_device_state_to(self, track);
                    }
                    self.set_scene_silenced(track, false);
                }
                // A take lane whose scene cell is bare: the lane is audibly
                // playing its take from the runtime song, so it is neither
                // silenced nor repainted — the live grid keeps the track's
                // session (bare/empty) state.
                None if take_lane => self.set_scene_silenced(track, false),
                // Silence WITHOUT blanking the live grid. This mirror saves
                // the live snapshot into the current scene before applying
                // each row, so a lane silenced by an explicit-empty override
                // must keep its live content — blanking here would be saved
                // back over the scene cell's real pattern on the next row
                // application (destroying it). The session-mode launch path
                // blanks empty lanes safely because its save happens before
                // the blank and a bare cell is never written back.
                None => self.set_scene_silenced(track, true),
            }
        }
        if !scene_latched {
            self.pattern
                .current_pattern
                .store(scene as u32, Ordering::Relaxed);
        }
        if bump_pattern_epoch {
            self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
        }
        self.schedule_mod_resync();
        self.publish_scheduler_snapshot();
        Ok(sample_ids)
    }

    pub fn fork_current_track_pattern(
        &self,
        track: usize,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Option<PatternId> {
        if track >= num_tracks {
            return None;
        }
        let current_snapshot = self.capture_current_pattern_snapshot(
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        );
        // The capture no longer releases device loans (takes spec 18.1 step
        // 3: it captures the scene-effective device state for borrowed lanes
        // instead); this path overwrites the mirror below, so drop the loans
        // here — the App re-binds on its next sync.
        // Read BEFORE the release below: the snapshot substituted borrowed
        // lanes' device halves with their cells' (see `masked_save_masks`).
        let save_masks = self.masked_save_masks();
        self.release_bound_device_state();
        let id = {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            let current_scene = self.current_scene_index();
            scenes.save_scene_snapshot_masked(current_scene, current_snapshot, save_masks.0, save_masks.1, save_masks.2);
            scenes.fork_track_pattern(track)?
        };
        self.set_scene_silenced(track, false);
        self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
        self.publish_scheduler_snapshot();
        Some(id)
    }

    pub fn clone_current_scene_track_pattern(
        &self,
        track: usize,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Option<PatternId> {
        if track >= num_tracks {
            return None;
        }
        let current_snapshot = self.capture_current_pattern_snapshot(
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        );
        // The capture no longer releases device loans (takes spec 18.1 step
        // 3: it captures the scene-effective device state for borrowed lanes
        // instead); this path overwrites the mirror below, so drop the loans
        // here — the App re-binds on its next sync.
        // Read BEFORE the release below: the snapshot substituted borrowed
        // lanes' device halves with their cells' (see `masked_save_masks`).
        let save_masks = self.masked_save_masks();
        self.release_bound_device_state();
        let (id, data) = {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            let current_scene = self.current_scene_index();
            scenes.save_scene_snapshot_masked(current_scene, current_snapshot, save_masks.0, save_masks.1, save_masks.2);
            let id = scenes.clone_track_pattern_into_current_scene(track)?;
            let data = scenes.effective_track_pattern(track)?;
            (id, data)
        };
        data.restore_to(self, track);
        self.set_scene_silenced(track, false);
        self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
        self.publish_scheduler_snapshot();
        Some(id)
    }

    pub fn clone_track_pattern_id_into_current_scene(
        &self,
        track: usize,
        source_id: PatternId,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Option<PatternId> {
        if track >= num_tracks {
            return None;
        }
        let current_snapshot = self.capture_current_pattern_snapshot(
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        );
        // The capture no longer releases device loans (takes spec 18.1 step
        // 3: it captures the scene-effective device state for borrowed lanes
        // instead); this path overwrites the mirror below, so drop the loans
        // here — the App re-binds on its next sync.
        // Read BEFORE the release below: the snapshot substituted borrowed
        // lanes' device halves with their cells' (see `masked_save_masks`).
        let save_masks = self.masked_save_masks();
        self.release_bound_device_state();
        let (id, data) = {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            let current_scene = self.current_scene_index();
            scenes.save_scene_snapshot_masked(current_scene, current_snapshot, save_masks.0, save_masks.1, save_masks.2);
            let id = scenes.clone_track_pattern_id_into_current_scene(track, source_id)?;
            let data = scenes.effective_track_pattern(track)?;
            (id, data)
        };
        data.restore_to(self, track);
        self.set_scene_silenced(track, false);
        self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
        self.publish_scheduler_snapshot();
        Some(id)
    }

    /// Move pattern `pattern_id` of `track` to visual clip slot `target_slot`
    /// (`None`: unplaced), swapping with any pattern currently there. Never
    /// alters scene cell assignments or playback.
    pub fn move_track_pattern_slot(
        &self,
        track: usize,
        pattern_id: PatternId,
        target_slot: Option<usize>,
    ) -> bool {
        self.pattern
            .scenes
            .lock()
            .unwrap()
            .move_track_pattern_slot(track, pattern_id, target_slot)
    }

    /// Rename pattern `pattern_id` of `track` (empty clears custom name).
    pub fn rename_track_pattern(
        &self,
        track: usize,
        pattern_id: PatternId,
        name: String,
    ) -> bool {
        self.pattern
            .scenes
            .lock()
            .unwrap()
            .rename_track_pattern(track, pattern_id, name)
    }

    /// Duplicate pattern `source_id` of `track` into the next clip slot below
    /// it, shifting clips below down by one without changing any scene cell or
    /// the live playing clip.
    #[allow(clippy::too_many_arguments)]
    pub fn duplicate_track_pattern_to_next_slot(
        &self,
        track: usize,
        source_id: PatternId,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Option<PatternId> {
        if track >= num_tracks {
            return None;
        }
        let current_snapshot = self.capture_current_pattern_snapshot(
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        );
        let save_masks = self.masked_save_masks();
        let mut scenes = self.pattern.scenes.lock().unwrap();
        let current_scene = self.current_scene_index();
        scenes.save_scene_snapshot_masked(
            current_scene,
            current_snapshot,
            save_masks.0,
            save_masks.1,
            save_masks.2,
        );
        scenes.duplicate_track_pattern_to_next_slot(track, source_id)
    }

    pub fn delete_track_pattern(
        &self,
        track: usize,
        pattern_id: PatternId,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Result<(), String> {
        if track >= num_tracks {
            return Err(format!("Track {} is out of range", track + 1));
        }
        // Deleting a pattern referenced by the committed song is rejected
        // with the referencing row positions (docs/song-mode-spec.md 5.4).
        if let Some(song) = self.committed_song() {
            let rows = song_rows_referencing_track_pattern(&song, track, pattern_id.0);
            if !rows.is_empty() {
                return Err(format!(
                    "Track {} pattern {} is used by song row(s) {}; \
                     update or clear those rows first",
                    track + 1,
                    pattern_id.0,
                    format_song_row_positions(&rows)
                ));
            }
        }
        let current_snapshot = self.capture_current_pattern_snapshot(
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        );
        // The capture no longer releases device loans (takes spec 18.1 step
        // 3: it captures the scene-effective device state for borrowed lanes
        // instead); this path overwrites the mirror below, so drop the loans
        // here — the App re-binds on its next sync.
        // Read BEFORE the release below: the snapshot substituted borrowed
        // lanes' device halves with their cells' (see `masked_save_masks`).
        let save_masks = self.masked_save_masks();
        self.release_bound_device_state();
        let (was_effective, replacement) = {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            let current_scene = self.current_scene_index();
            scenes.save_scene_snapshot_masked(current_scene, current_snapshot, save_masks.0, save_masks.1, save_masks.2);
            let was_effective = scenes.effective_pattern_id(track) == Some(pattern_id);
            if !scenes.delete_track_pattern(track, pattern_id) {
                return Err(format!(
                    "Track {} has no pattern {}",
                    track + 1,
                    pattern_id.0
                ));
            }
            let replacement = if was_effective {
                scenes.effective_track_pattern(track)
            } else {
                None
            };
            (was_effective, replacement)
        };

        if was_effective {
            if let Some(data) = replacement {
                data.restore_to(self, track);
                self.set_scene_silenced(track, false);
            } else {
                // Deletion blanks the live grid (track-sound spec §2.3):
                // silencing alone leaves ghost steps that a later save-back
                // or Play could resurrect. Device/mixer state in the live
                // mirror is retained — it now belongs to the track sound.
                self.clear_live_track_note_content(track);
                self.set_scene_silenced(track, true);
            }
        }
        self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
        self.publish_scheduler_snapshot();
        Ok(())
    }

    pub fn set_scene_cell(
        &self,
        scene: usize,
        track: usize,
        pattern_id: PatternId,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> bool {
        self.set_scene_cell_with_launch(
            scene,
            track,
            pattern_id,
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
            false,
        )
    }

    /// `set_scene_cell` for a quantized clip launch into the current scene:
    /// the cell assignment (the edit) lands now, but the audible restore is
    /// deferred to the pending `SceneTracks` boundary launch. Until that
    /// launch applies, the lane's override stays pinned to the pattern it is
    /// actually playing — the cell already names the new pattern, so an
    /// unpinned lane would let any masked save-back (the boundary launch's
    /// own save included) clone the outgoing pattern's live content over the
    /// newly assigned one.
    #[allow(clippy::too_many_arguments)]
    pub fn set_scene_cell_queued(
        &self,
        scene: usize,
        track: usize,
        pattern_id: PatternId,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> bool {
        self.set_scene_cell_with_launch(
            scene,
            track,
            pattern_id,
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn set_scene_cell_with_launch(
        &self,
        scene: usize,
        track: usize,
        pattern_id: PatternId,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
        defer_launch: bool,
    ) -> bool {
        if track >= num_tracks {
            return false;
        }
        let current_snapshot = self.capture_current_pattern_snapshot(
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        );
        // The capture no longer releases device loans (takes spec 18.1 step
        // 3: it captures the scene-effective device state for borrowed lanes
        // instead); this path overwrites the mirror below, so drop the loans
        // here — the App re-binds on its next sync.
        // Read BEFORE the release below: the snapshot substituted borrowed
        // lanes' device halves with their cells' (see `masked_save_masks`).
        let save_masks = self.masked_save_masks();
        self.release_bound_device_state();
        let restore_current_track = {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            let current_scene = self.current_scene_index();
            if !scenes.save_scene_snapshot_masked(current_scene, current_snapshot, save_masks.0, save_masks.1, save_masks.2) {
                return false;
            }
            // The lane's audible identity before the cell moves — the
            // deferred-launch pin below must name the OUTGOING pattern.
            let playing = scenes.effective_pattern_id(track);
            if !scenes.set_cell(scene, track, pattern_id) {
                return false;
            }
            if scene == current_scene {
                if defer_launch {
                    scenes.pin_override_if_unset(track, playing);
                    None
                } else {
                    if let Some(override_slot) = scenes.track_overrides.get_mut(track) {
                        *override_slot = None;
                    }
                    scenes
                        .track_pools
                        .get(track)
                        .and_then(|pool| pool.get(pattern_id))
                }
            } else {
                None
            }
        };

        if let Some(data) = restore_current_track {
            data.restore_to(self, track);
            self.set_scene_silenced(track, false);
            self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
            self.publish_scheduler_snapshot();
        }
        true
    }

    pub fn clear_scene_cell(
        &self,
        scene: usize,
        track: usize,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Option<PatternId> {
        self.clear_scene_cell_as(
            scene,
            track,
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
            SceneCellClear::Edit,
        )
    }

    /// `clear_scene_cell` with the lane treatment `mode` names when the
    /// cell is the current scene's (see [`SceneCellClear`]).
    #[allow(clippy::too_many_arguments)]
    pub fn clear_scene_cell_as(
        &self,
        scene: usize,
        track: usize,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
        mode: SceneCellClear,
    ) -> Option<PatternId> {
        if track >= num_tracks {
            return None;
        }
        let current_snapshot = self.capture_current_pattern_snapshot(
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        );
        // The capture no longer releases device loans (takes spec 18.1 step
        // 3: it captures the scene-effective device state for borrowed lanes
        // instead); this path overwrites the mirror below, so drop the loans
        // here — the App re-binds on its next sync.
        // Read BEFORE the release below: the snapshot substituted borrowed
        // lanes' device halves with their cells' (see `masked_save_masks`).
        let save_masks = self.masked_save_masks();
        self.release_bound_device_state();
        let (cleared, should_silence) = {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            let current_scene = self.current_scene_index();
            if !scenes.save_scene_snapshot_masked(current_scene, current_snapshot, save_masks.0, save_masks.1, save_masks.2) {
                return None;
            }
            // The lane's audible identity before the cell clears — the
            // deferred-stop pin below must name the OUTGOING pattern.
            let playing = scenes.effective_pattern_id(track);
            let cleared = scenes.clear_cell(scene, track)?;
            if scene == current_scene {
                match mode {
                    SceneCellClear::Edit => {}
                    SceneCellClear::StopNow => {
                        // A stop silences what plays, an override included.
                        if let Some(slot) = scenes.track_overrides.get_mut(track) {
                            *slot = None;
                        }
                    }
                    SceneCellClear::StopAtBoundary => scenes.pin_override_if_unset(track, playing),
                }
            }
            let should_silence = mode != SceneCellClear::StopAtBoundary
                && scene == current_scene
                && scenes.effective_pattern_id(track).is_none();
            (cleared, should_silence)
        };

        if should_silence {
            // Clearing the last cell of a lane blanks the live grid too
            // (track-sound spec §2.3) — same ghost-step reasoning as
            // `delete_track_pattern`. The device mirror is retained.
            self.clear_live_track_note_content(track);
            self.set_scene_silenced(track, true);
            self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
            self.publish_scheduler_snapshot();
        }
        Some(cleared)
    }

    pub fn switch_pattern(
        &self,
        new_idx: usize,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Option<Vec<(i32, String, u32)>> {
        self.switch_pattern_profiled(
            new_idx,
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        )
        .map(|result| result.sample_ids)
    }

    pub fn switch_pattern_profiled(
        &self,
        new_idx: usize,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Option<PatternSwitchResult> {
        let cur = self.current_scene_index();
        if new_idx == cur {
            return None;
        }
        self.launch_scene_profiled(
            new_idx,
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        )
    }

    pub fn clone_pattern(
        &self,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> usize {
        self.clone_pattern_impl(
            None,
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        )
        .expect("the append clone path always has room by creating a bank")
    }

    /// A new scene at the end of `bank`, cloned from the current one; its
    /// swap state (rack slot enables) is taken as `inheritance` says
    /// (docs/rig-spec.md §3.3): a blank `+` scene sounds like its bank.
    #[allow(clippy::too_many_arguments)]
    pub fn clone_pattern_in_scene_bank(
        &self,
        bank: SceneBankId,
        inheritance: SceneSwapInheritance,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Result<usize, String> {
        self.clone_pattern_impl(
            Some((bank, inheritance)),
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn clone_pattern_impl(
        &self,
        bank: Option<(SceneBankId, SceneSwapInheritance)>,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Result<usize, String> {
        let new_idx = {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            let cur = self.current_scene_index();
            let current_metadata = scenes.current_scene_metadata();
            let mut current_snapshot = PatternSnapshot::capture_with_mod_connections(
                self,
                num_tracks,
                buffer_ids,
                sample_rates,
                names,
                instrument_types,
                current_metadata.0,
                current_metadata.1,
                current_metadata.2,
            );
            current_snapshot.scene_slots = scenes.current_scene_slots();
            let save_masks = self.masked_save_masks();
            scenes.save_scene_snapshot_masked(cur, current_snapshot, save_masks.0, save_masks.1, save_masks.2);
            let old_scene_count = scenes.scene_count();
            let new_idx = match bank {
                Some((bank, inheritance)) => scenes.new_scene_in_bank(bank, inheritance)?,
                None => scenes.new_scene(),
            };
            // Scene create clears every override, but a latch outlives it
            // and a latched lane without its pin is stale with no self-write
            // carve-out (see `resync_live_grid_to_current_scene`). Pin each
            // latched lane to the new scene's cell: the clone of what the
            // lane was playing, so the mirror already holds its content.
            let latched = self.song_manual_latch_mask();
            for track in (0..num_tracks.min(64)).filter(|track| latched >> track & 1 == 1) {
                scenes.pin_track_override_to_effective(track);
            }
            if new_idx != old_scene_count {
                self.with_committed_song_mut(|song| {
                    if let Some(song) = song {
                        remap_song_after_scene_move(song, old_scene_count, new_idx);
                    }
                });
                self.with_committed_arrangement_mut(|arrangement| {
                    if let Some(arrangement) = arrangement {
                        remap_arrangement_after_scene_move(
                            arrangement,
                            old_scene_count,
                            new_idx,
                        );
                    }
                });
            }
            self.pattern
                .current_pattern
                .store(new_idx as u32, Ordering::Relaxed);
            self.pattern
                .num_patterns
                .store(scenes.scene_count() as u32, Ordering::Relaxed);
            self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
            new_idx
        };
        self.publish_scheduler_snapshot();
        Ok(new_idx)
    }

    pub fn create_scene_bank(&self) -> Result<SceneBankId, String> {
        self.pattern.scenes.lock().unwrap().create_scene_bank()
    }

    pub fn rename_scene_bank(
        &self,
        bank: SceneBankId,
        name: Option<String>,
    ) -> Result<(), String> {
        self.pattern
            .scenes
            .lock()
            .unwrap()
            .rename_scene_bank(bank, name)
    }

    pub fn delete_scene_bank(&self, bank: SceneBankId) -> Result<(), String> {
        self.pattern.scenes.lock().unwrap().delete_scene_bank(bank)
    }

    pub fn move_scene_to_scene_bank(
        &self,
        scene: usize,
        bank: SceneBankId,
    ) -> Result<usize, String> {
        let (target, current_scene) = {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            let target = scenes.move_scene_to_bank(scene, bank)?;
            if target != scene {
                let _ = self.quantized_launches.cancel_all();
                self.with_committed_song_mut(|song| {
                    if let Some(song) = song {
                        remap_song_after_scene_move(song, scene, target);
                    }
                });
                self.with_committed_arrangement_mut(|arrangement| {
                    if let Some(arrangement) = arrangement {
                        remap_arrangement_after_scene_move(arrangement, scene, target);
                    }
                });
            }
            (target, scenes.current_scene)
        };
        self.pattern
            .current_pattern
            .store(current_scene as u32, Ordering::Relaxed);
        Ok(target)
    }

    pub fn scene_banks(&self) -> Vec<SceneBank> {
        self.pattern.scenes.lock().unwrap().scene_banks().to_vec()
    }

    /// The scene indices bank `bank` spans.
    pub fn scene_bank_range(&self, bank: SceneBankId) -> Option<std::ops::Range<usize>> {
        self.pattern.scenes.lock().unwrap().scene_bank_range(bank)
    }

    pub fn scene_bank_containing(&self, scene: usize) -> Option<SceneBankId> {
        self.pattern.scenes.lock().unwrap().scene_bank_containing(scene)
    }

    pub fn scene_bank_for_insert_position(
        &self,
        insert_position: usize,
    ) -> Result<SceneBankId, String> {
        self.pattern
            .scenes
            .lock()
            .unwrap()
            .scene_bank_for_insert_position(insert_position)
    }

    pub fn scene_bank_insert_position(&self, bank: SceneBankId) -> Option<usize> {
        self.pattern
            .scenes
            .lock()
            .unwrap()
            .scene_bank_insert_position(bank)
    }

    /// Reorder scenes while keeping the currently playing scene active and
    /// leaving all per-track pattern pools untouched. Arrangement and compiled
    /// song references move with scene identity; queued quantized launches are
    /// canceled because their prebuilt snapshots use the old dense indices.
    pub fn reorder_scene(&self, source: usize, target: usize) -> Option<usize> {
        let current_scene = {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            if source >= scenes.scene_count() || target >= scenes.scene_count() {
                return None;
            }
            if source == target {
                return Some(scenes.current_scene);
            }
            let _ = self.quantized_launches.cancel_all();
            let current_scene = scenes.reorder_scene(source, target)?;
            self.with_committed_song_mut(|song| {
                if let Some(song) = song {
                    remap_song_after_scene_move(song, source, target);
                }
            });
            self.with_committed_arrangement_mut(|arrangement| {
                if let Some(arrangement) = arrangement {
                    remap_arrangement_after_scene_move(arrangement, source, target);
                }
            });
            current_scene
        };
        self.pattern
            .current_pattern
            .store(current_scene as u32, Ordering::Relaxed);
        Some(current_scene)
    }

    pub fn rename_scene(&self, scene: usize, name: String) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        let mut scenes = self.pattern.scenes.lock().unwrap();
        let Some(target) = scenes.scenes.get_mut(scene) else {
            return false;
        };
        if target.name == name {
            return false;
        }
        target.name = name.to_string();
        true
    }

    pub fn delete_pattern(
        &self,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> Result<Vec<(i32, String, u32)>, String> {
        let _ = self.quantized_launches.cancel_all();
        // Deleting a scene referenced by the committed song is rejected with
        // the referencing row positions (docs/song-mode-spec.md 5.4).
        {
            let cur = self.current_scene_index();
            if let Some(song) = self.committed_song() {
                let rows = song_rows_referencing_scene(&song, cur);
                if !rows.is_empty() {
                    return Err(format!(
                        "Scene {} is used by song row(s) {}; \
                         reassign or clear those rows first",
                        cur + 1,
                        format_song_row_positions(&rows)
                    ));
                }
            }
        }
        let sample_ids = {
            let mut scenes = self.pattern.scenes.lock().unwrap();
            if scenes.scene_count() <= 1 {
                return Err("The last scene cannot be deleted".to_string());
            }
            let cur = self.current_scene_index();
            let current_metadata = scenes.current_scene_metadata();
            let mut current_snapshot = PatternSnapshot::capture_with_mod_connections(
                self,
                num_tracks,
                buffer_ids,
                sample_rates,
                names,
                instrument_types,
                current_metadata.0,
                current_metadata.1,
                current_metadata.2,
            );
            current_snapshot.scene_slots = scenes.current_scene_slots();
            let save_masks = self.masked_save_masks();
            scenes.save_scene_snapshot_masked(cur, current_snapshot, save_masks.0, save_masks.1, save_masks.2);
            let new_idx = scenes
                .delete_scene(cur)
                .ok_or_else(|| "The last scene cannot be deleted".to_string())?;
            // Higher scene indices shift down; keep song references pointed
            // at the same scenes in the same transaction.
            self.with_committed_song_mut(|song| {
                if let Some(song) = song {
                    remap_song_after_scene_delete(song, cur);
                }
            });
            self.with_committed_arrangement_mut(|arrangement| {
                if let Some(arrangement) = arrangement {
                    remap_arrangement_after_scene_delete(arrangement, cur);
                }
            });
            let launched = scenes
                .launch_scene(new_idx)
                .ok_or_else(|| "Could not launch the replacement scene".to_string())?;
            scenes.sync_all_track_sounds_to_effective();
            for (track, data) in launched.into_iter().enumerate() {
                if let Some(data) = data {
                    data.restore_to(self, track);
                    self.set_scene_silenced(track, false);
                } else {
                    self.set_scene_silenced(track, true);
                }
            }
            let sample_ids = scenes
                .scene_snapshot(new_idx)
                .map(|snapshot| snapshot.sample_ids)
                .unwrap_or_default();
            self.pattern
                .current_pattern
                .store(new_idx as u32, Ordering::Relaxed);
            self.pattern
                .num_patterns
                .store(scenes.scene_count() as u32, Ordering::Relaxed);
            self.transport.pattern_epoch.fetch_add(1, Ordering::Relaxed);
            sample_ids
        };
        self.schedule_mod_resync();
        self.publish_scheduler_snapshot();
        Ok(sample_ids)
    }

    pub fn propagate_track_to_all_patterns(
        &self,
        track: usize,
        num_tracks: usize,
        buffer_ids: &[i32],
        sample_rates: &[u32],
        names: &[String],
        instrument_types: &[InstrumentType],
    ) -> bool {
        let mut scenes = self.pattern.scenes.lock().unwrap();
        let cur = self.current_scene_index();
        if cur >= scenes.scene_count() || track >= num_tracks {
            return false;
        }
        let current_metadata = scenes.current_scene_metadata();
        let mut current_snapshot = PatternSnapshot::capture_with_mod_connections(
            self,
            num_tracks,
            buffer_ids,
            sample_rates,
            names,
            instrument_types,
            current_metadata.0,
            current_metadata.1,
            current_metadata.2,
        );
        current_snapshot.scene_slots = scenes.current_scene_slots();
        let save_masks = self.masked_save_masks();
        scenes.save_scene_snapshot_masked(cur, current_snapshot, save_masks.0, save_masks.1, save_masks.2);
        let Some(source) = scenes.scene_snapshot(cur) else {
            return false;
        };
        let mut snapshots = scenes.snapshots();
        for (pattern_idx, snapshot) in snapshots.iter_mut().enumerate() {
            if pattern_idx != cur {
                snapshot.clone_track_lane_from(&source, track);
            }
        }
        let bus_patterns = scenes
            .scenes
            .iter()
            .map(|scene| scene.bus_patterns.clone())
            .collect::<Vec<_>>();
        let mut rebuilt = ProjectScenes::from_pattern_snapshots(&snapshots, cur);
        rebuilt.copy_scene_bank_model_from(&scenes);
        for (scene, bus_patterns) in rebuilt.scenes.iter_mut().zip(bus_patterns) {
            scene.bus_patterns = bus_patterns;
        }
        *scenes = rebuilt;
        true
    }
}
