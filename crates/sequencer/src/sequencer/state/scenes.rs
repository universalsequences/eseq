use super::*;

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct PatternId(pub u64);

/// Stable logical identity for a project scene.
///
/// Scene indices are presentation order and can change when scenes are
/// inserted, deleted, or reordered. Long-lived authoring references use this
/// identity instead.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct SceneId(pub u64);

/// Stable identity for an ordered scene bank.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct SceneBankId(pub u64);

pub const MAX_SCENES_PER_BANK: usize = 24;

/// One contiguous span in the flat scene presentation order.
///
/// The offset is deliberately derived from the lengths of preceding banks;
/// storing it here would create a second, fallible source of truth.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneBank {
    pub id: SceneBankId,
    pub name: Option<String>,
    pub len: usize,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct TrackPatternId {
    pub track: TrackId,
    pub pattern: PatternId,
}

/// What clearing a cell of the CURRENT scene does to its lane
/// (`SequencerState::clear_scene_cell_as`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SceneCellClear {
    /// A plain edit: the lane falls silent only when it is left with no
    /// pattern (no override either).
    Edit,
    /// The mixer's clip stop, unquantized: the lane falls silent now, an
    /// override it plays included.
    StopNow,
    /// The mixer's clip stop, quantized: the cell clears now but the lane
    /// plays on, its override pinned to the pattern it plays (see
    /// `ProjectScenes::pin_override_if_unset`), until the caller's pending
    /// `TrackStop` boundary launch silences it.
    StopAtBoundary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackPatternCellView {
    pub pattern_id: PatternId,
    pub assigned_to_current_scene: bool,
    pub active_effective: bool,
    pub overridden: bool,
    pub slot: Option<usize>,
    pub name: String,
}

/// One track's pattern pool, in the split storage form (takes spec §17.2):
/// patterns hold sequence data plus `(patch_ref, mix_ref)`, and the device
/// state lives in the co-located entity pools. The pool API composes and
/// decomposes `TrackPatternData` (the working type) at its edge, so a
/// `store`/`edit` writes the device half through the pattern's refs.
#[derive(Clone, Debug)]
pub struct TrackPatternPool {
    /// `Arc` for structural sharing with history snapshots: cloning a pool
    /// (undo capture at every scene-structure edit, including clip launches)
    /// bumps refcounts instead of deep-copying every pattern, and mutation
    /// sites copy-on-write exactly the patterns they touch via
    /// `Arc::make_mut`. At 20-clip pools the eager deep clone cost ~30ms per
    /// capture (×2 per edit, plus the same again freeing evicted patches).
    pub patterns: HashMap<PatternId, Arc<StoredPattern>>,
    /// Visual clip-slot row per pattern in the mixer (independent of which
    /// scenes play the pattern, matching `AudioClip::slot`). `Some(None)` means
    /// explicitly unplaced; absent means not yet placed (resolved on read).
    pub slots: HashMap<PatternId, Option<usize>>,
    /// Optional user-assigned clip name per pattern (empty/absent -> default
    /// `Pattern N` label).
    pub names: HashMap<PatternId, String>,
    pub next_id: u64,
    pub sounds: TrackSoundPool,
    pub(crate) rack_binding_sync: RackBindingSyncCache,
}

/// A successful binding check applies only to this exact immutable patch and
/// descriptor layout. Weak references do not retain device data. `Arc::make_mut`
/// dissociates them even with one strong owner, so every mutation invalidates
/// the check automatically, including edits, imports and history restoration.
#[derive(Clone, Debug, Default)]
pub(crate) struct RackBindingSyncCache {
    pub layouts: Vec<crate::effects::EffectSlotBindingLayout>,
    pub patches: HashMap<PatchId, std::sync::Weak<Patch>>,
}

#[derive(Clone, Debug)]
pub struct SceneTrackReferenceState {
    pub mod_connections: Vec<ModConnection>,
    pub neural_networks: Vec<ProjectNeuralNetwork>,
    pub graph_overrides: Vec<ProjectGraphOverrides>,
}

#[derive(Clone, Debug)]
pub struct TrackSidechainPatternState {
    pub owner_track: usize,
    pub pattern: PatternId,
    pub slots: Vec<(usize, EffectSlotSnapshot)>,
}

#[derive(Clone, Debug)]
pub struct TrackPatternLaneState {
    pub pool: TrackPatternPool,
    pub scene_cells: Vec<Option<PatternId>>,
    /// Per-scene cell sound refs for this lane, parallel to `scene_cells`.
    pub cell_sounds: Vec<SoundRefs>,
    /// The lane's track-sound carrier pattern (track-sound spec §2.1); its
    /// entities travel inside `pool`.
    pub track_sound: Option<PatternId>,
    pub track_override: Option<PatternId>,
    pub scene_references: Vec<SceneTrackReferenceState>,
    pub sidechains: Vec<TrackSidechainPatternState>,
    /// The lane's `slot_enable` entries by scene identity (rig spec §3.2),
    /// so undoing a track delete restores its device sets.
    pub scene_slot_enable: Vec<(SceneId, SlotEnable)>,
}

impl Default for TrackPatternPool {
    fn default() -> Self {
        Self {
            patterns: HashMap::new(),
            slots: HashMap::new(),
            names: HashMap::new(),
            // Reserve 0 for atomic/sentinel uses; real track pattern ids start at 1.
            next_id: 1,
            sounds: TrackSoundPool::default(),
            rack_binding_sync: RackBindingSyncCache::default(),
        }
    }
}

impl TrackPatternPool {
    /// Insert a pattern, minting a private Patch + Mix for it (today's copy
    /// semantics — §18.1 step 4: in S1 a fresh pattern always forks).
    pub fn insert(&mut self, data: TrackPatternData) -> PatternId {
        let (seq, patch, mix) = data.split();
        let sound = self.sounds.insert(patch, mix);
        self.insert_stored(StoredPattern { seq, sound })
    }

    /// Insert a pattern whose sound is an existing entity pair (take chunks
    /// share their take's Patch/Mix). The device half of `data` is dropped —
    /// the shared entities are already the sound — unless a ref is somehow
    /// unpopulated, in which case it seeds the entity.
    pub fn insert_with_refs(&mut self, data: TrackPatternData, sound: SoundRefs) -> PatternId {
        let (seq, patch, mix) = data.split();
        self.sounds.patches.entry(sound.patch).or_insert_with(|| Arc::new(patch));
        self.sounds.mixes.entry(sound.mix).or_insert_with(|| Arc::new(mix));
        // If the defensive seed above actually fired, keep the mint cursors
        // ahead of the seeded ids — a later mint colliding with one would
        // silently replace the entity under every referent sharing it.
        self.sounds.next_patch_id = self.sounds.next_patch_id.max(sound.patch.0.saturating_add(1));
        self.sounds.next_mix_id = self.sounds.next_mix_id.max(sound.mix.0.saturating_add(1));
        self.insert_stored(StoredPattern { seq, sound })
    }

    fn insert_stored(&mut self, stored: StoredPattern) -> PatternId {
        let id = PatternId(self.next_id.max(1));
        self.next_id = id.0.saturating_add(1).max(1);
        self.patterns.insert(id, Arc::new(stored));
        id
    }

    /// Insert a hidden carrier pattern for an existing entity pair — the
    /// track-sound representation (track-sound spec §2.1): a pool pattern
    /// with an empty default sequence whose only job is to name the track's
    /// own Patch/Mix so the whole device-edit machinery (capture, restore,
    /// undo, re-link) works on the track sound through an ordinary
    /// `PatternId`. Never assigned to a cell, hidden from the clip grid.
    pub fn insert_bare_sound_pattern(&mut self, sound: SoundRefs) -> Option<PatternId> {
        if !self.sounds.resolves(sound) {
            return None;
        }
        Some(self.insert_stored(StoredPattern {
            seq: TrackPatternSeq::new_default(),
            sound,
        }))
    }

    pub fn contains(&self, id: PatternId) -> bool {
        self.patterns.contains_key(&id)
    }

    /// Compose the working form of a pattern (sequence half + resolved
    /// Patch/Mix). Owned: the split storage has no contiguous
    /// `TrackPatternData` to hand out by reference.
    pub fn get(&self, id: PatternId) -> Option<TrackPatternData> {
        let stored = self.patterns.get(&id)?;
        let patch = self.sounds.patches.get(&stored.sound.patch)?;
        let mix = self.sounds.mixes.get(&stored.sound.mix)?;
        Some(TrackPatternData::compose(&stored.seq, patch, mix))
    }

    pub fn seq(&self, id: PatternId) -> Option<&TrackPatternSeq> {
        self.patterns.get(&id).map(|stored| &stored.seq)
    }

    pub fn refs(&self, id: PatternId) -> Option<SoundRefs> {
        self.patterns.get(&id).map(|stored| stored.sound)
    }

    pub fn patch(&self, id: PatternId) -> Option<&Patch> {
        self.sounds
            .patches
            .get(&self.patterns.get(&id)?.sound.patch)
            .map(Arc::as_ref)
    }

    /// Mutable access to the Patch entity a pattern references. Device edits
    /// through this write the entity — every pattern sharing it hears them.
    pub fn patch_mut(&mut self, id: PatternId) -> Option<&mut Patch> {
        let sound = self.patterns.get(&id)?.sound;
        self.sounds.patches.get_mut(&sound.patch).map(Arc::make_mut)
    }

    /// Compose only the rack macro controls, without cloning device grids.
    pub fn rack_macros(&self, id: PatternId) -> Option<Vec<RackMacro>> {
        let mut macros = self.patch(id)?.rack_track.as_ref()?.macros.clone();
        let seq = self.seq(id)?;
        for rack_macro in &mut macros {
            rack_macro.plocks = seq.rack_macro_plocks.get(rack_macro.id.index())
                .cloned().unwrap_or_else(|| vec![None; MAX_STEPS]);
        }
        Some(macros)
    }

    pub fn set_rack_macros(&mut self, id: PatternId, mut macros: Vec<RackMacro>) -> bool {
        if self.patch(id).and_then(|patch| patch.rack_track.as_ref()).is_none() {
            return false;
        }
        let mut plocks = vec![vec![None; MAX_STEPS]; RACK_MACRO_COUNT];
        for rack_macro in &mut macros {
            plocks[rack_macro.id.index()] =
                std::mem::replace(&mut rack_macro.plocks, vec![None; MAX_STEPS]);
        }
        Arc::make_mut(self.patterns.get_mut(&id).unwrap()).seq.rack_macro_plocks = plocks;
        self.patch_mut(id).unwrap().rack_track.as_mut().unwrap().macros = macros;
        true
    }

    /// Replace a pattern wholesale: the sequence half lands on the stored
    /// pattern, the device half writes through its refs (§18.1 step 3 —
    /// this is the write path that makes every save-back an entity write).
    pub fn store(&mut self, id: PatternId, data: TrackPatternData) -> bool {
        let Some(stored) = self.patterns.get_mut(&id) else {
            return false;
        };
        let (seq, patch, mix) = data.split();
        let sound = stored.sound;
        self.store_seq(id, seq);
        self.sounds.patches.insert(sound.patch, Arc::new(patch));
        self.sounds.mixes.insert(sound.mix, Arc::new(mix));
        true
    }

    /// Replace only the sequence half of a stored pattern, leaving its
    /// Patch/Mix entities untouched (track-sound spec §2.10: sequence saves
    /// target the cell pattern while device/mix saves target the track's
    /// active sound).
    pub fn store_seq(&mut self, id: PatternId, seq: TrackPatternSeq) -> bool {
        let Some(stored) = self.patterns.get_mut(&id) else {
            return false;
        };
        let sound = stored.sound;
        // A full replacement need not clone the outgoing sequence just to
        // discard it when a history snapshot shares this stored pattern.
        if let Some(stored) = Arc::get_mut(stored) {
            stored.seq = seq;
        } else {
            *stored = Arc::new(StoredPattern { seq, sound });
        }
        true
    }

    /// Compose, run `edit`, decompose-store. In S1 every entity has one
    /// pattern, so this coincides with an in-place mutation.
    pub fn edit(&mut self, id: PatternId, edit: impl FnOnce(&mut TrackPatternData)) -> bool {
        let Some(mut data) = self.get(id) else {
            return false;
        };
        edit(&mut data);
        self.store(id, data)
    }

    /// Compose-edit-store every pattern in the pool. Only for IDEMPOTENT
    /// edits: patterns sharing a sound (a take's chunks) write the same
    /// entities once per pattern. Non-idempotent device transforms (index
    /// remaps, structural pushes) must iterate `sounds` entities instead.
    pub fn edit_all(&mut self, mut edit: impl FnMut(PatternId, &mut TrackPatternData)) {
        let ids: Vec<PatternId> = self.patterns.keys().copied().collect();
        for id in ids {
            self.edit(id, |data| edit(id, data));
        }
    }

    /// Re-link a pattern's sound to an existing entity pair (§17.3 re-link /
    /// repoint). Reference semantics: future edits to those entities follow.
    /// Returns whether the refs actually moved; refuses dangling refs (the
    /// always-resolves invariant).
    pub fn relink_sound(&mut self, id: PatternId, refs: SoundRefs) -> bool {
        if !self.sounds.resolves(refs) {
            return false;
        }
        match self.patterns.get_mut(&id) {
            Some(stored) if stored.sound != refs => {
                Arc::make_mut(stored).sound = refs;
                true
            }
            _ => false,
        }
    }

    /// Remove a pattern, returning its composed form. Its entities stay in
    /// the pool (§17.4: never GC'd behind the user's back mid-session;
    /// unreferenced entities are pruned at save).
    pub fn remove(&mut self, id: PatternId) -> Option<TrackPatternData> {
        let composed = self.get(id)?;
        self.patterns.remove(&id);
        self.slots.remove(&id);
        self.names.remove(&id);
        Some(composed)
    }

    pub fn name(&self, id: PatternId) -> &str {
        self.names.get(&id).map(String::as_str).unwrap_or("")
    }

    pub fn set_name(&mut self, id: PatternId, name: String) -> bool {
        if !self.patterns.contains_key(&id) {
            return false;
        }
        if name.trim().is_empty() {
            self.names.remove(&id);
        } else {
            self.names.insert(id, name);
        }
        true
    }

    /// Every `(patch_ref, mix_ref)` reachable from a pattern in this pool.
    pub fn referenced_sounds(&self) -> HashSet<SoundRefs> {
        self.patterns.values().map(|stored| stored.sound).collect()
    }

    /// Compose a sound's content onto an empty default sequence — the save
    /// carrier for entities referenced only by bare cells, which no pattern
    /// or take chunk serializes.
    pub fn compose_bare_sound(&self, refs: SoundRefs) -> Option<TrackPatternData> {
        let patch = self.sounds.patches.get(&refs.patch)?;
        let mix = self.sounds.mixes.get(&refs.mix)?;
        Some(TrackPatternData::compose(
            &TrackPatternSeq::new_default(),
            patch,
            mix,
        ))
    }
}

#[derive(Clone, Debug)]
pub struct Scene {
    pub id: SceneId,
    pub name: String,
    pub cells: Vec<Option<PatternId>>,
    /// Per-track sound refs (takes spec §17.2 "scene cell" referent), kept
    /// parallel to `cells`. Always resolves — "no steps" never means "no
    /// sound": a cell with a pattern shares that pattern's refs; a cell
    /// without one keeps the last adopted refs (or a minted default).
    pub cell_sounds: Vec<SoundRefs>,
    pub bus_patterns: Vec<BusPatternSnapshot>,
    // These are scene-level because per-track launches must not swap project-wide
    // modulation, neural, or graph routing state.
    pub mod_connections: Vec<ModConnection>,
    pub neural_networks: Vec<ProjectNeuralNetwork>,
    pub graph_overrides: Vec<ProjectGraphOverrides>,
    /// Per rack, by group id: the clip this scene points at (rack-clips spec
    /// §2). A rack with no entry is silent in this scene; a rack with no clip
    /// bank at all is legacy and resolves through `cells` as before.
    pub rack_clips: Vec<(u64, RackClipId)>,
    /// Per track (by index): the Instrument Rack slot ids this scene plays
    /// (docs/rig-spec.md §3.2). Overrides the pattern's stored slot
    /// `enabled` flags; a track with no entry falls back to them. Remapped
    /// with `cells` when tracks are deleted or moved.
    pub slot_enable: std::collections::BTreeMap<usize, SlotEnable>,
    /// The kits (drum rack group ids) switched off in this scene
    /// (docs/rig-spec.md §3.2, §6). Independent of `rack_clips`: a kit plays
    /// when the scene points at one of its clips and does not park it.
    pub parked_kits: ParkedKits,
    /// The project-owned kind instances (density, jaki, graph kinds…)
    /// switched off in this scene (docs/rig-spec.md §10,
    /// `super::instance_parking`): they do not tick or fire here, and the
    /// processes they own do not apply.
    pub parked_instances: ParkedInstances,
    /// Pattern-scoped portable values declared through `defscene`.
    pub scene_slots: SceneSlotStore,
    /// Project-level default process chain: composed ahead of every track's
    /// own chain at snapshot capture, so present and future tracks inherit it.
    pub project_process_chain: crate::process::TrackProcessChain,
}

#[derive(Clone, Debug)]
pub struct ProjectScenes {
    pub track_pools: Vec<TrackPatternPool>,
    /// Per-track take ownership over pool patterns (takes spec 6.1). Grown
    /// alongside `track_pools`; chunk patterns live in the pattern pool and
    /// are hidden from the clip grid because a take claims them.
    pub take_pools: Vec<TrackTakePool>,
    pub scenes: Vec<Scene>,
    pub current_scene: usize,
    pub track_overrides: Vec<Option<PatternId>>,
    /// Per-track **track sound** (track-sound spec §2.1): the hidden carrier
    /// pattern whose Patch/Mix pair is the sound a bare lane monitors, edits,
    /// and records with. Owned by the track, never resolved through
    /// `current_scene`, unaffected by transport and scene launches. Kept
    /// parallel to `track_pools`; `ensure_track_sounds` repairs gaps.
    pub track_sounds: Vec<Option<PatternId>>,
    /// Ordered contiguous spans over `scenes`. Always non-empty.
    pub banks: Vec<SceneBank>,
    /// Per-rack clip banks (rack-clips spec §3). A rack absent here — or
    /// present with no clips — is legacy: the composition step is skipped.
    pub rack_banks: Vec<RackClipBank>,
    /// Per rack, the clip pointer the LIVE grid was installed from. Pointing a
    /// scene at another clip without relaunching would otherwise let the next
    /// save-back clone the stale live lanes over the newly pointed clip — the
    /// same hazard `stale_mask` covers for song-latched lanes.
    pub live_rack_clips: Vec<(u64, Option<RackClipId>)>,
    /// Instance id -> owning rack, for every rack-owned kind instance. Set
    /// by the App from its instance list (never serialized): it decides
    /// which `:document` slots live in rack clips (`document_slot_rack`).
    pub instance_racks: std::collections::BTreeMap<u64, u64>,
    pub(super) next_scene_id: u64,
    pub(super) next_bank_id: u64,
}

impl ProjectScenes {
    pub fn from_pattern_snapshots(
        snapshots: &[PatternSnapshot],
        current_scene: usize,
    ) -> ProjectScenes {
        let track_count = snapshots
            .iter()
            .map(|snapshot| snapshot.track_bits.len())
            .max()
            .unwrap_or(0);
        let mut track_pools = vec![TrackPatternPool::default(); track_count];
        let mut scenes = Vec::with_capacity(snapshots.len().max(1));

        for (scene_idx, snapshot) in snapshots.iter().enumerate() {
            let mut cells = vec![None; track_count];
            let mut cell_sounds = Vec::with_capacity(track_count);
            for track in 0..track_count {
                match snapshot.track_pattern_data(track) {
                    Some(data) => {
                        let id = track_pools[track].insert(data);
                        track_pools[track].slots.insert(id, Some(scene_idx));
                        cells[track] = Some(id);
                        cell_sounds.push(
                            track_pools[track].refs(id).expect("pattern just inserted"),
                        );
                    }
                    // No pattern lane in the snapshot: the cell still needs
                    // a resolving sound (§17.2 always-resolves invariant).
                    None => cell_sounds.push(
                        track_pools[track]
                            .sounds
                            .insert(Patch::new_default(), Mix::default()),
                    ),
                }
            }
            scenes.push(Scene {
                id: SceneId(scene_idx as u64 + 1),
                name: format!("Scene {}", scene_idx + 1),
                cells,
                cell_sounds,
                bus_patterns: Vec::new(),
                mod_connections: snapshot.mod_connections.clone(),
                neural_networks: snapshot.neural_networks.clone(),
                graph_overrides: snapshot.graph_overrides.clone(),
                rack_clips: Vec::new(),
                slot_enable: Default::default(),
                parked_kits: Default::default(),
                parked_instances: Default::default(),
                scene_slots: snapshot.scene_slots.clone(),
                project_process_chain: {
                    let mut chain = snapshot.project_process_chain.clone();
                    crate::process::ensure_default_project_layer(&mut chain);
                    chain
                },
            });
        }

        if scenes.is_empty() {
            let cell_sounds = (0..track_count)
                .map(|track| {
                    track_pools[track]
                        .sounds
                        .insert(Patch::new_default(), Mix::default())
                })
                .collect();
            scenes.push(Scene {
                id: SceneId(1),
                name: "Scene 1".to_string(),
                cells: vec![None; track_count],
                cell_sounds,
                bus_patterns: Vec::new(),
                mod_connections: Vec::new(),
                neural_networks: Vec::new(),
                graph_overrides: Vec::new(),
                rack_clips: Vec::new(),
                slot_enable: Default::default(),
                parked_kits: Default::default(),
                parked_instances: Default::default(),
                scene_slots: SceneSlotStore::default(),
                project_process_chain: crate::process::default_project_layer(),
            });
        }

        let (default_banks, default_next_bank_id) = Self::default_scene_banks(scenes.len());
        let mut built = Self {
            take_pools: vec![TrackTakePool::default(); track_pools.len()],
            track_pools,
            scenes,
            current_scene: current_scene.min(snapshots.len().saturating_sub(1)),
            track_overrides: vec![None; track_count],
            track_sounds: vec![None; track_count],
            banks: default_banks,
            rack_banks: Vec::new(),
            live_rack_clips: Vec::new(),
            instance_racks: std::collections::BTreeMap::new(),
            next_scene_id: u64::try_from(snapshots.len().max(1))
                .expect("scene count exceeds stable identity space")
                .checked_add(1)
                .expect("scene identity space exhausted"),
            next_bank_id: default_next_bank_id,
        };
        built.ensure_track_sounds();
        built
    }

    /// Default partition for scenes carrying no usable bank metadata:
    /// consecutive unnamed banks of at most `MAX_SCENES_PER_BANK` scenes, ids
    /// minted from 1. Chunking (rather than one bank of everything) matters
    /// because a legacy project may hold far more than 24 scenes, and a
    /// fallback that violates the capacity invariant would poison every later
    /// validation of the model.
    fn default_scene_banks(scene_count: usize) -> (Vec<SceneBank>, u64) {
        let bank_count = scene_count.div_ceil(MAX_SCENES_PER_BANK).max(1);
        let banks = (0..bank_count)
            .map(|idx| SceneBank {
                id: SceneBankId(idx as u64 + 1),
                name: None,
                len: (scene_count - idx * MAX_SCENES_PER_BANK).min(MAX_SCENES_PER_BANK),
            })
            .collect();
        (banks, bank_count as u64 + 1)
    }

    /// Replace the default bank layout with serialized bank metadata when it
    /// forms a valid partition. Invalid or legacy metadata deliberately
    /// repairs to the default chunked layout, so organization data can never
    /// make an otherwise usable project fail to load.
    pub fn install_scene_banks(&mut self, banks: Vec<SceneBank>) {
        let next_bank_id = banks
            .iter()
            .map(|bank| bank.id.0)
            .max()
            .and_then(|id| id.checked_add(1));
        if self.validate_scene_banks(&banks).is_ok() && next_bank_id.is_some() {
            self.banks = banks;
            self.next_bank_id = next_bank_id.expect("checked above");
        } else {
            let (banks, next_bank_id) = Self::default_scene_banks(self.scenes.len());
            self.banks = banks;
            self.next_bank_id = next_bank_id;
        }
    }

    pub(crate) fn next_scene_bank_id(&self) -> SceneBankId {
        SceneBankId(self.next_bank_id)
    }

    pub fn scene_banks(&self) -> &[SceneBank] {
        &self.banks
    }

    /// Every bank with the scene indices it spans, in bank order.
    pub(crate) fn scene_bank_ranges(&self) -> impl Iterator<Item = (SceneBankId, std::ops::Range<usize>)> + '_ {
        self.banks.iter().scan(0, |offset, bank| {
            let range = *offset..*offset + bank.len;
            *offset += bank.len;
            Some((bank.id, range))
        })
    }

    /// The scene indices bank `bank` spans (empty for an empty bank).
    pub fn scene_bank_range(&self, bank: SceneBankId) -> Option<std::ops::Range<usize>> {
        self.scene_bank_ranges()
            .find(|(id, _)| *id == bank)
            .map(|(_, range)| range)
    }

    /// `bank`'s id and scene range, `None` meaning the bank holding the
    /// playing scene (the viewed bank before the UI publishes one): the one
    /// resolution every "in this bank" edit shares (rig spec §4, §6).
    pub fn resolve_bank_range(
        &self,
        bank: Option<SceneBankId>,
    ) -> Result<(SceneBankId, std::ops::Range<usize>), String> {
        let bank = match bank {
            Some(bank) => bank,
            None => self
                .scene_bank_containing(self.current_scene)
                .ok_or_else(|| "The playing scene belongs to no scene bank".to_string())?,
        };
        let range = self
            .scene_bank_range(bank)
            .ok_or_else(|| format!("Scene bank {} does not exist", bank.0))?;
        Ok((bank, range))
    }

    pub fn scene_bank_containing(&self, scene: usize) -> Option<SceneBankId> {
        self.scene_bank_ranges()
            .find(|(_, range)| range.contains(&scene))
            .map(|(id, _)| id)
    }

    pub fn scene_bank_insert_position(&self, id: SceneBankId) -> Option<usize> {
        self.scene_bank_range(id).map(|range| range.end)
    }

    pub fn scene_bank_for_insert_position(
        &self,
        insert_position: usize,
    ) -> Result<SceneBankId, String> {
        let mut offset = 0;
        let mut matched = None;
        for bank in &self.banks {
            offset += bank.len;
            if offset != insert_position {
                continue;
            }
            if matched.is_some() {
                return Err(
                    "Scene insert position is ambiguous; include the target scene bank id"
                        .to_string(),
                );
            }
            matched = Some(bank.id);
        }
        matched.ok_or_else(|| "Scene insert position is not the end of a bank".to_string())
    }

    pub fn create_scene_bank(&mut self) -> Result<SceneBankId, String> {
        let id = SceneBankId(self.next_bank_id);
        self.next_bank_id = self
            .next_bank_id
            .checked_add(1)
            .ok_or_else(|| "Scene bank identity space is exhausted".to_string())?;
        self.banks.push(SceneBank {
            id,
            name: None,
            len: 0,
        });
        Ok(id)
    }

    pub fn rename_scene_bank(
        &mut self,
        id: SceneBankId,
        name: Option<String>,
    ) -> Result<(), String> {
        let bank = self
            .banks
            .iter_mut()
            .find(|bank| bank.id == id)
            .ok_or_else(|| format!("Scene bank {} does not exist", id.0))?;
        let name = name.and_then(|name| {
            let trimmed = name.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        });
        if bank.name == name {
            return Err("Scene bank name is unchanged".to_string());
        }
        bank.name = name;
        Ok(())
    }

    pub fn delete_scene_bank(&mut self, id: SceneBankId) -> Result<(), String> {
        if self.banks.len() == 1 {
            return Err("The last scene bank cannot be deleted".to_string());
        }
        let index = self
            .banks
            .iter()
            .position(|bank| bank.id == id)
            .ok_or_else(|| format!("Scene bank {} does not exist", id.0))?;
        let target = if index == 0 { 1 } else { index - 1 };
        let merged_len = self.banks[target]
            .len
            .checked_add(self.banks[index].len)
            .ok_or_else(|| "Scene bank length overflow".to_string())?;
        if merged_len > MAX_SCENES_PER_BANK {
            return Err(format!(
                "Deleting scene bank {} would exceed the {MAX_SCENES_PER_BANK}-scene capacity",
                id.0
            ));
        }
        self.banks[target].len = merged_len;
        self.banks.remove(index);
        Ok(())
    }

    /// Reorder `scene` to the end of `target_bank`, returning its final index.
    pub fn move_scene_to_bank(
        &mut self,
        scene: usize,
        target_bank: SceneBankId,
    ) -> Result<usize, String> {
        if scene >= self.scenes.len() {
            return Err("Scene index is out of range".to_string());
        }
        let source_bank = self
            .scene_bank_containing(scene)
            .ok_or_else(|| "Scene bank model does not own the scene".to_string())?;
        let target_index = self
            .banks
            .iter()
            .position(|bank| bank.id == target_bank)
            .ok_or_else(|| format!("Scene bank {} does not exist", target_bank.0))?;
        let source_index = self
            .banks
            .iter()
            .position(|bank| bank.id == source_bank)
            .expect("the containing bank exists");
        if source_index != target_index && self.banks[target_index].len >= MAX_SCENES_PER_BANK {
            return Err(format!(
                "Scene bank {} already contains {MAX_SCENES_PER_BANK} scenes",
                target_bank.0
            ));
        }

        let target_end = self.banks[..=target_index]
            .iter()
            .map(|bank| bank.len)
            .sum::<usize>();
        let final_index = if scene < target_end {
            target_end.saturating_sub(1)
        } else {
            target_end
        };
        self.reorder_scene(scene, final_index)
            .ok_or_else(|| "Scene move produced an invalid index".to_string())?;
        if source_index != target_index {
            self.banks[source_index].len -= 1;
            self.banks[target_index].len += 1;
        }
        Ok(final_index)
    }

    /// Preserve bank identity and boundaries across legacy snapshot-based
    /// repository rebuilds that do not change scene topology.
    pub(crate) fn copy_scene_bank_model_from(&mut self, source: &ProjectScenes) {
        assert_eq!(
            self.scenes.len(),
            source.scenes.len(),
            "scene-bank metadata can only cross a topology-preserving rebuild"
        );
        source
            .validate_scene_bank_model()
            .expect("source scene-bank model must be valid");
        self.banks = source.banks.clone();
        self.next_bank_id = source.next_bank_id;
    }

    pub fn validate_scene_bank_model(&self) -> Result<(), String> {
        self.validate_scene_banks(&self.banks)?;
        if self.next_bank_id == 0
            || self.banks.iter().any(|bank| bank.id.0 >= self.next_bank_id)
        {
            return Err("scene bank identity cursor is invalid".to_string());
        }
        Ok(())
    }

    fn validate_scene_banks(&self, banks: &[SceneBank]) -> Result<(), String> {
        if banks.is_empty() {
            return Err("a project must contain at least one scene bank".to_string());
        }
        if banks.iter().any(|bank| bank.len > MAX_SCENES_PER_BANK) {
            return Err(format!(
                "a scene bank exceeds the {MAX_SCENES_PER_BANK}-scene capacity"
            ));
        }
        let ids: HashSet<_> = banks.iter().map(|bank| bank.id).collect();
        if ids.len() != banks.len() || ids.iter().any(|id| id.0 == 0) {
            return Err("scene bank identities must be nonzero and unique".to_string());
        }
        let covered = banks.iter().try_fold(0usize, |sum, bank| {
            sum.checked_add(bank.len)
                .ok_or_else(|| "scene bank lengths overflow".to_string())
        })?;
        if covered != self.scenes.len() {
            return Err("scene bank lengths do not cover the scene list".to_string());
        }
        Ok(())
    }

    /// The track's own sound carrier pattern (track-sound spec §2.1).
    pub fn track_sound_pattern(&self, track: usize) -> Option<PatternId> {
        self.track_sounds.get(track).copied().flatten()
    }

    /// The track sound carrier composed (the device half the mirror loads
    /// for a lane rules 1/2 do not claim, track-sound spec §2.10).
    pub fn track_sound_data(&self, track: usize) -> Option<TrackPatternData> {
        let id = self.track_sound_pattern(track)?;
        self.track_pools.get(track)?.get(id)
    }

    /// Whether the track sound carrier holds a different sound than the
    /// lane's effective pattern (or the lane has none): only then does a
    /// restore that already installed the effective pattern's device half
    /// need to install the carrier's on top.
    pub fn track_sound_diverges_from_effective(&self, track: usize) -> bool {
        let effective = self
            .effective_pattern_id(track)
            .and_then(|id| self.track_pools.get(track)?.refs(id));
        effective.is_none() || effective != self.track_sound_refs(track)
    }

    /// The pattern that names track's active sound (track-sound spec §2.10):
    /// the effective cell when the carrier shares its sound (the usual case),
    /// else the carrier, else the effective cell. Preferring the cell gives
    /// edits and history a pattern id that a later launch never repoints —
    /// the carrier is repointed to the launched scene's sound.
    pub fn active_sound_pattern(&self, track: usize) -> Option<PatternId> {
        let effective = self.effective_pattern_id(track);
        if effective.is_some() && !self.track_sound_diverges_from_effective(track) {
            return effective;
        }
        self.track_sound_pattern(track).or(effective)
    }

    /// The track sound's `(patch_ref, mix_ref)` pair.
    pub fn track_sound_refs(&self, track: usize) -> Option<SoundRefs> {
        let id = self.track_sound_pattern(track)?;
        self.track_pools.get(track)?.refs(id)
    }

    /// Point every pattern in `track`'s pool at the track sound's entities,
    /// so the track has ONE sound whatever cell, row or view installs it
    /// (audio tracks: docs/audio-tracks-spec.md — no scene ownership).
    /// Returns whether any pattern moved.
    pub fn link_track_pool_to_track_sound(&mut self, track: usize) -> bool {
        let Some(refs) = self.track_sound_refs(track) else {
            return false;
        };
        let Some(pool) = self.track_pools.get_mut(track) else {
            return false;
        };
        if !pool.sounds.resolves(refs) {
            return false;
        }
        let mut moved = false;
        for stored in pool.patterns.values_mut().filter(|stored| stored.sound != refs) {
            Arc::make_mut(stored).sound = refs;
            moved = true;
        }
        moved
    }

    /// Whether [`Self::link_track_pool_to_track_sound`] would move any cell:
    /// the read-only check that lets a per-frame caller skip the write (and
    /// the scenes revision bump it costs every revision-keyed cache).
    pub fn track_pool_drifted_from_track_sound(&self, track: usize) -> bool {
        let (Some(refs), Some(pool)) = (self.track_sound_refs(track), self.track_pools.get(track)) else {
            return false;
        };
        pool.sounds.resolves(refs) && pool.patterns.values().any(|stored| stored.sound != refs)
    }

    /// Seed one track's active sound (track-sound spec §2.10): SHARE the refs
    /// of the current scene's cell (or first resolving cell, scene-0-first
    /// scan), else the newest take's sound, else mint a fresh default
    /// Patch/Mix. Sharing by default means a brand-new track has ONE sound
    /// across Session and Arrangement — never a hidden second stock copy that
    /// surprises the user on view switch. Replaces any existing entry.
    pub fn seed_track_sound(&mut self, track: usize) -> Option<PatternId> {
        if track >= self.track_pools.len() {
            return None;
        }
        let current_cell_refs = self
            .scenes
            .get(self.current_scene)
            .and_then(|scene| scene.cells.get(track).copied().flatten())
            .and_then(|id| self.track_pools.get(track)?.refs(id));
        let source_refs = current_cell_refs
            .or_else(|| {
                self.scenes.iter().find_map(|scene| {
                    let id = scene.cells.get(track).copied().flatten()?;
                    self.track_pools.get(track)?.refs(id)
                })
            })
            .or_else(|| {
                self.take_pools
                    .get(track)?
                    .takes
                    .iter()
                    .max_by_key(|take| take.id.0)
                    .map(|take| take.sound)
            });
        let pool = &mut self.track_pools[track];
        let sound = match source_refs {
            Some(refs) => refs,
            None => pool.sounds.insert(Patch::new_default(), Mix::default()),
        };
        self.install_track_sound_carrier(track, sound)
    }

    /// Mint a bare carrier pattern holding `refs` and make it `track`'s
    /// track sound.
    fn install_track_sound_carrier(&mut self, track: usize, refs: SoundRefs) -> Option<PatternId> {
        let id = self.track_pools.get_mut(track)?.insert_bare_sound_pattern(refs)?;
        while self.track_sounds.len() <= track {
            self.track_sounds.push(None);
        }
        self.track_sounds[track] = Some(id);
        Some(id)
    }

    /// Point `track`'s active sound carrier at `refs` (track-sound spec §2.10).
    /// Creates the carrier if missing. Returns whether the refs moved.
    pub fn set_track_sound_refs(&mut self, track: usize, refs: SoundRefs) -> bool {
        let carrier = self.track_sound_pattern(track);
        let Some(pool) = self.track_pools.get_mut(track) else {
            return false;
        };
        if !pool.sounds.resolves(refs) {
            return false;
        }
        match carrier {
            Some(id) if pool.contains(id) => pool.relink_sound(id, refs),
            _ => self.install_track_sound_carrier(track, refs).is_some(),
        }
    }

    /// Sync `track`'s active sound to its current effective scene/override
    /// sound (called on explicit scene create and scene/pattern launches —
    /// never on transport stop resync or view switches, spec §2.10).
    pub fn sync_track_sound_to_effective(&mut self, track: usize) -> bool {
        let Some(refs) = self.effective_sound_refs(track) else {
            return false;
        };
        self.set_track_sound_refs(track, refs)
    }

    /// Legacy load (files below v22, track-sound spec §2.10): point each
    /// track's active sound at its current effective pattern's sound, so a
    /// project whose track sounds were dormant outside the arrangement view
    /// opens with the sound its Session cells hold. Lanes with no resolving
    /// pattern keep their saved track sound. The old carrier's entities stay
    /// in the pool. Returns how many tracks moved.
    pub fn adopt_effective_pattern_sounds(&mut self) -> usize {
        let mut moved = 0;
        for track in 0..self.track_pools.len() {
            let Some(refs) = self
                .effective_pattern_id(track)
                .and_then(|id| self.track_pools.get(track)?.refs(id))
            else {
                continue;
            };
            if self.set_track_sound_refs(track, refs) {
                moved += 1;
            }
        }
        moved
    }

    /// Sync every track's active sound to its effective scene/override sound.
    pub fn sync_all_track_sounds_to_effective(&mut self) {
        for track in 0..self.track_pools.len() {
            self.sync_track_sound_to_effective(track);
        }
    }

    /// Repair pass: every track holds a resolving track sound. Missing or
    /// dangling entries are re-seeded per §2.6; run at construction, when
    /// tracks grow, and after project-load reshaping.
    pub fn ensure_track_sounds(&mut self) {
        self.track_sounds.resize(self.track_pools.len(), None);
        self.track_sounds.truncate(self.track_pools.len());
        for track in 0..self.track_pools.len() {
            let resolves = self
                .track_sounds
                .get(track)
                .copied()
                .flatten()
                .is_some_and(|id| {
                    self.track_pools
                        .get(track)
                        .is_some_and(|pool| pool.contains(id))
                });
            if !resolves {
                self.seed_track_sound(track);
            }
        }
    }

    pub fn scene_count(&self) -> usize {
        self.scenes.len().max(1)
    }

    pub fn scene_id(&self, scene_idx: usize) -> Option<SceneId> {
        self.scenes.get(scene_idx).map(|scene| scene.id)
    }

    pub fn scene_index(&self, id: SceneId) -> Option<usize> {
        self.scenes.iter().position(|scene| scene.id == id)
    }

    /// Sample ids for a scene without cloning the full track pattern data.
    pub fn scene_sample_ids(&self, scene_idx: usize) -> Option<Vec<(i32, String, u32)>> {
        let scene = self.scenes.get(scene_idx)?;
        Some(
            (0..self.track_pools.len())
                .map(|track| {
                    scene
                        .cells
                        .get(track)
                        .copied()
                        .flatten()
                        .and_then(|id| self.track_pools[track].patch(id))
                        .map(|patch| patch.sample_id.clone())
                        .unwrap_or((-1, String::new(), 44_100))
                })
                .collect(),
        )
    }

    /// Metadata-only view of a scene (no track pattern data is cloned).
    pub fn scene_metadata(
        &self,
        scene_idx: usize,
    ) -> Option<(
        Vec<ModConnection>,
        Vec<ProjectNeuralNetwork>,
        Vec<ProjectGraphOverrides>,
    )> {
        let scene = self.scenes.get(scene_idx)?;
        Some((
            scene.mod_connections.clone(),
            scene.neural_networks.clone(),
            self.composed_graph_overrides(scene_idx),
        ))
    }

    /// A scene's mod connections alone ([`Self::scene_metadata`] without
    /// the neural networks and composed graph overrides).
    pub fn scene_mod_connections(&self, scene_idx: usize) -> Option<Vec<ModConnection>> {
        Some(self.scenes.get(scene_idx)?.mod_connections.clone())
    }

    pub fn scene_snapshot(&self, scene_idx: usize) -> Option<PatternSnapshot> {
        let scene = self.scenes.get(scene_idx)?;
        let mut snapshot = PatternSnapshot::new_default(self.track_pools.len(), &[]);
        snapshot.mod_connections = scene.mod_connections.clone();
        snapshot.neural_networks = scene.neural_networks.clone();
        // Rack composition (rack-clips spec §4.1): overrides owned by a
        // clip-bearing rack come from its pointed clip, UNRESOLVED (routes are
        // member indices) exactly as a scene's do — the scheduler resolves
        // member -> track through `rack_memberships`.
        snapshot.graph_overrides = self.composed_graph_overrides(scene_idx);
        snapshot.scene_slots = self.composed_scene_slots(scene_idx);
        snapshot.project_process_chain = scene.project_process_chain.clone();
        for track in 0..self.track_pools.len() {
            let Some(id) = self.composed_scene_cell(scene_idx, track) else {
                continue;
            };
            let Some(data) = self.track_pools[track].get(id) else {
                continue;
            };
            snapshot.set_track_pattern_data(track, data);
        }
        Some(snapshot)
    }

    pub fn snapshots(&self) -> Vec<PatternSnapshot> {
        (0..self.scenes.len())
            .filter_map(|scene_idx| self.scene_snapshot(scene_idx))
            .collect()
    }

    pub fn save_scene_snapshot(&mut self, scene_idx: usize, snapshot: PatternSnapshot) -> bool {
        self.save_scene_snapshot_masked(scene_idx, snapshot, 0, 0, 0)
    }

    /// Save a live-grid snapshot into a scene, skipping lanes whose live
    /// content does not belong to that scene. A set bit in `stale_mask`
    /// marks such a lane (song-latched or row-silenced): its live grid holds
    /// performer/leftover content, and writing it through the scene cell
    /// would overwrite an unrelated pool pattern with a clone of whatever
    /// happens to be live. A stale lane is still saved when a track override
    /// pins its own pattern id — that write is a self-write into the pattern
    /// the lane is actually playing.
    ///
    /// `latched_mask` (a subset of `stale_mask`) marks manually latched
    /// lanes: on a bare lane the mirror's device state normally belongs to
    /// the track sound and is persisted there (track-sound spec §2.3), but a
    /// latched lane's mirror is the performer's clip — its device deltas
    /// must not leak into the track sound.
    ///
    /// `track_owned_mask` marks lanes whose sound the track's active sound
    /// owns (track-sound spec §2.10, in either view): every lane rules 1/2
    /// do not claim. Their save splits: the sequence half lands on the
    /// resolved cell (when installed), the device half on the track sound —
    /// which shares the cell's entities unless the user forked it.
    pub fn save_scene_snapshot_masked(
        &mut self,
        scene_idx: usize,
        snapshot: PatternSnapshot,
        stale_mask: u64,
        latched_mask: u64,
        track_owned_mask: u64,
    ) -> bool {
        while self.track_pools.len() < snapshot.track_bits.len() {
            self.track_pools.push(TrackPatternPool::default());
            self.take_pools.push(TrackTakePool::default());
            self.track_overrides.push(None);
            let pool = self.track_pools.last_mut().expect("just pushed");
            for scene in &mut self.scenes {
                scene.cells.push(None);
                scene
                    .cell_sounds
                    .push(pool.sounds.insert(Patch::new_default(), Mix::default()));
            }
        }
        while self.take_pools.len() < self.track_pools.len() {
            self.take_pools.push(TrackTakePool::default());
        }
        // New tracks get a track sound with their pool (§2.1).
        self.ensure_track_sounds();
        // Rack-clip edit redirect (rack-clips spec §4.2). A member of a
        // clip-bearing rack saves into the rack's ACTIVE CLIP, not the scene
        // cell. Editing under a `None` pointer is never a dead end: content on
        // such a lane mints the clip (and the member's cell) first, so the
        // resolve below finds it. This pre-pass runs before the scene borrow
        // because both need `&mut self`.
        for track in 0..snapshot.track_bits.len() {
            let Some((group_id, _)) = self.rack_member_slot(track) else {
                continue;
            };
            if self.rack_member_lane_is_stale(scene_idx, track) {
                continue;
            }
            if matches!(self.rack_composed_cell(scene_idx, track), Some(Some(_))) {
                continue;
            }
            let Some(data) = snapshot.track_pattern_data(track) else {
                continue;
            };
            // Under a POINTED clip the member's lane is always kept: a cell
            // with no steps is still silent, but it holds the lane's devices,
            // params and sound, which is all a track driven by a graph
            // sequencer has. Under a SILENT scene (`None` pointer) nothing is
            // minted out of an untouched lane, but steps or a MIDI effect are
            // content that must not stay live-only.
            let pointed = self.scene_rack_clip(scene_idx, group_id).is_some();
            let has_steps = data.track_bits.iter().any(|word| *word != 0);
            let has_midi_fx = !data.track_params.midi_fx_chain.is_empty();
            if !pointed && !has_steps && !has_midi_fx {
                continue;
            }
            self.ensure_rack_clip_cell(scene_idx, track, data);
        }
        // A member lane whose rack was re-pointed since the grid was installed
        // holds foreign content; never clone it over the newly pointed clip.
        let rack_stale: Vec<bool> = (0..snapshot.track_bits.len())
            .map(|track| self.rack_member_lane_is_stale(scene_idx, track))
            .collect();
        let rack_cells: Vec<Option<Option<PatternId>>> = (0..snapshot.track_bits.len())
            .map(|track| self.rack_composed_cell(scene_idx, track))
            .collect();
        let composed_graph_overrides = snapshot.graph_overrides.clone();
        // A composed snapshot carries clip-held instance documents too; the
        // clip stays their home, so only the scene's own slots come back.
        let mut scene_slots = snapshot.scene_slots.clone();
        let clip_held: Vec<String> = scene_slots
            .values()
            .keys()
            .filter(|name| self.document_slot_rack(name).is_some())
            .cloned()
            .collect();
        scene_slots.retain_names(|name| !clip_held.iter().any(|held| held == name));
        let Some(scene) = self.scenes.get_mut(scene_idx) else {
            return false;
        };
        while scene.cells.len() < snapshot.track_bits.len() {
            let track = scene.cells.len();
            scene.cells.push(None);
            scene.cell_sounds.push(
                self.track_pools[track]
                    .sounds
                    .insert(Patch::new_default(), Mix::default()),
            );
        }
        scene.mod_connections = snapshot.mod_connections.clone();
        scene.neural_networks = snapshot.neural_networks.clone();
        scene.scene_slots = scene_slots;
        // Deliberately NOT copied from the snapshot: the scene itself is the
        // live authority for `project_process_chain` (edited in place via
        // edit_current_project_process_chain), and several callers save
        // snapshots that never carried it. Snapshot→scene transfer happens
        // only in from_pattern_snapshots (project load).

        for (track, data) in snapshot.into_track_pattern_data().enumerate() {
            if rack_stale.get(track).copied().unwrap_or(false) {
                continue;
            }
            let resolved = self
                .track_overrides
                .get(track)
                .copied()
                .flatten()
                .or_else(|| match rack_cells.get(track).copied() {
                    Some(Some(cell)) => cell,
                    _ => scene.cells.get(track).copied().flatten(),
                })
                .filter(|id| self.track_pools[track].contains(*id));
            let latched = track < 64 && latched_mask >> track & 1 == 1;
            let track_owned = track < 64 && track_owned_mask >> track & 1 == 1;
            let pinned = self.track_overrides.get(track).copied().flatten().is_some();
            // A track-owned lane saves split (below): only its sequence half
            // reaches the cell, its device half goes to the track sound.
            // Otherwise: a stale lane holds foreign content — its cell is not what the
            // live grid is showing, so the save-back must never clone the
            // mirror over the pattern the cell really points at. A track
            // override pins the lane's own pattern id, so that write is a
            // self-write and stays allowed. A lane that resolves to nothing
            // has no pattern to clobber.
            let installed =
                !(track < 64 && stale_mask >> track & 1 == 1 && !pinned && resolved.is_some());
            if !track_owned {
                if let Some(id) = resolved.filter(|_| installed) {
                    self.track_pools[track].store(id, data);
                    continue;
                }
            }
            // View-independent split save-back (track-sound spec §2.10):
            // - Sequence half (`seq`) persists into `resolved` whenever the
            //   live grid holds `resolved`'s steps (`installed`), never
            //   minting a ghost cell on a bare lane.
            // - Device/mix half (`patch`, `mix`) persists into `track_sounds`
            //   (the track's active sound), skipping borrowed/latched lanes
            //   and dangling cells. When `track_sounds` shares refs with
            //   `resolved` (the common case), both stay converged; when
            //   explicitly forked, `resolved`'s own sound stays untouched.
            let composed_cell = match rack_cells.get(track).copied() {
                Some(Some(cell)) => cell,
                _ => scene.cells.get(track).copied().flatten(),
            };
            let cell_dangling = resolved.is_none() && composed_cell.is_some();
            let (seq, patch, mix) = data.split();
            if track_owned {
                if let Some(id) = resolved.filter(|_| installed) {
                    self.track_pools[track].store_seq(id, seq);
                }
            }
            if latched || cell_dangling || (!track_owned && resolved.is_some()) {
                continue;
            }
            if let Some(refs) = self
                .track_sounds
                .get(track)
                .copied()
                .flatten()
                .and_then(|id| self.track_pools[track].refs(id))
            {
                let sounds = &mut self.track_pools[track].sounds;
                sounds.patches.insert(refs.patch, Arc::new(patch));
                sounds.mixes.insert(refs.mix, Arc::new(mix));
            }
        }
        // Rack-owned overrides of a clip-bearing rack belong to its active
        // clip; everything else to the scene (§4.2).
        self.store_composed_graph_overrides(scene_idx, composed_graph_overrides);
        true
    }

    pub fn delete_scene(&mut self, scene_idx: usize) -> Option<usize> {
        if self.scenes.len() <= 1 || scene_idx >= self.scenes.len() {
            return None;
        }
        self.scenes.remove(scene_idx);
        let mut offset = 0usize;
        let owning_bank = self
            .banks
            .iter()
            .position(|bank| {
                let owns = scene_idx >= offset && scene_idx < offset + bank.len;
                offset += bank.len;
                owns
            })
            .expect("valid scene-bank partition must own every scene");
        self.banks[owning_bank].len -= 1;
        let new_idx = scene_idx.min(self.scenes.len() - 1);
        self.current_scene = new_idx;
        self.track_overrides.fill(None);
        Some(new_idx)
    }

    /// Move one scene to another position without modifying any track pattern
    /// pool. Scene cells contain stable pattern ids, so moving the scene itself
    /// preserves every track's pattern identity and data.
    pub fn reorder_scene(&mut self, source: usize, target: usize) -> Option<usize> {
        if source >= self.scenes.len() || target >= self.scenes.len() {
            return None;
        }
        if source == target {
            return Some(self.current_scene);
        }

        let scene = self.scenes.remove(source);
        self.scenes.insert(target, scene);
        self.current_scene = if self.current_scene == source {
            target
        } else if source < self.current_scene && self.current_scene <= target {
            self.current_scene - 1
        } else if target <= self.current_scene && self.current_scene < source {
            self.current_scene + 1
        } else {
            self.current_scene
        };
        Some(self.current_scene)
    }

    pub fn current_scene_metadata(
        &self,
    ) -> (
        Vec<ModConnection>,
        Vec<ProjectNeuralNetwork>,
        Vec<ProjectGraphOverrides>,
    ) {
        self.scenes
            .get(self.current_scene)
            .map(|scene| {
                (
                    scene.mod_connections.clone(),
                    scene.neural_networks.clone(),
                    self.composed_graph_overrides(self.current_scene),
                )
            })
            .unwrap_or_default()
    }

    pub fn edit_current_mod_connections<F, R>(&mut self, edit: F) -> Result<R, String>
    where
        F: FnOnce(&mut Vec<ModConnection>) -> Result<R, String>,
    {
        let scene = self
            .scenes
            .get_mut(self.current_scene)
            .ok_or_else(|| "current scene out of range".to_string())?;
        edit(&mut scene.mod_connections)
    }

    pub fn current_scene_slots(&self) -> SceneSlotStore {
        self.composed_scene_slots(self.current_scene)
    }

    pub fn current_neural_networks(&self) -> Vec<ProjectNeuralNetwork> {
        self.scenes
            .get(self.current_scene)
            .map(|scene| scene.neural_networks.clone())
            .unwrap_or_default()
    }

    pub fn edit_current_neural_networks<F, R>(&mut self, edit: F) -> Result<R, String>
    where
        F: FnOnce(&mut Vec<ProjectNeuralNetwork>) -> Result<R, String>,
    {
        self.edit_scene_neural_networks(self.current_scene, edit)
    }

    /// Edit the neural networks of scene `scene_idx` (an error when there is
    /// no such scene).
    pub fn edit_scene_neural_networks<F, R>(
        &mut self,
        scene_idx: usize,
        edit: F,
    ) -> Result<R, String>
    where
        F: FnOnce(&mut Vec<ProjectNeuralNetwork>) -> Result<R, String>,
    {
        let scene = self
            .scenes
            .get_mut(scene_idx)
            .ok_or_else(|| "scene out of range".to_string())?;
        edit(&mut scene.neural_networks)
    }

    pub fn current_graph_overrides(&self) -> Vec<ProjectGraphOverrides> {
        self.composed_graph_overrides(self.current_scene)
    }

    pub fn current_project_process_chain(&self) -> crate::process::TrackProcessChain {
        self.scenes
            .get(self.current_scene)
            .map(|scene| scene.project_process_chain.clone())
            .unwrap_or_default()
    }

    pub fn edit_current_project_process_chain<F, R>(&mut self, edit: F) -> Result<R, String>
    where
        F: FnOnce(&mut crate::process::TrackProcessChain) -> Result<R, String>,
    {
        let scene = self
            .scenes
            .get_mut(self.current_scene)
            .ok_or_else(|| "current scene out of range".to_string())?;
        edit(&mut scene.project_process_chain)
    }

    /// Graph-override edits from the script UI. The list handed to `edit` is
    /// COMPOSED (scene + every clip-bearing rack's active clip) and split back
    /// by `owner_rack` afterwards, so a rack-owned edit lands in that rack's
    /// clip — creating one under a `None` pointer (rack-clips spec §4.2).
    pub fn edit_current_graph_overrides<F, R>(&mut self, edit: F) -> Result<R, String>
    where
        F: FnOnce(&mut Vec<ProjectGraphOverrides>) -> Result<R, String>,
    {
        if self.scenes.get(self.current_scene).is_none() {
            return Err("current scene out of range".to_string());
        }
        let scene_idx = self.current_scene;
        let mut composed = self.composed_graph_overrides(scene_idx);
        let result = edit(&mut composed);
        if result.is_ok() {
            self.store_composed_graph_overrides(scene_idx, composed);
        }
        result
    }

    /// The pattern the track's live lane mirrors. This is the read half of the
    /// rack-clip edit redirect (rack-clips spec §4.2): for a member of a
    /// clip-bearing rack the cell comes from the rack's active clip, so every
    /// funnel built on this — step edits, p-locks, lane roster, pad edits —
    /// redirects without knowing racks exist.
    pub fn effective_pattern_id(&self, track: usize) -> Option<PatternId> {
        self.track_overrides
            .get(track)
            .copied()
            .flatten()
            .or_else(|| self.composed_scene_cell(self.current_scene, track))
    }

    /// The pool pattern the live mirror's device half belongs to: the
    /// effective pattern, else (no clip plays on the lane: none in the
    /// current scene, or every clip deleted) the track-sound carrier, which
    /// then owns the live devices (track-sound spec §2.3, §2.10).
    pub fn live_device_pattern_id(&self, track: usize) -> Option<PatternId> {
        self.effective_pattern_id(track)
            .or_else(|| self.track_sound_pattern(track))
    }

    /// Composed working form of the track's effective pattern. Owned: the
    /// split storage (§17.2) has no contiguous `TrackPatternData` to lend.
    pub fn effective_track_pattern(&self, track: usize) -> Option<TrackPatternData> {
        let id = self.effective_pattern_id(track)?;
        self.track_pools.get(track)?.get(id)
    }

    /// The effective cell's sound (override pattern's refs first, else the
    /// current scene cell's refs) — always resolves for a valid track.
    pub fn effective_sound_refs(&self, track: usize) -> Option<SoundRefs> {
        if let Some(id) = self.track_overrides.get(track).copied().flatten() {
            if let Some(refs) = self.track_pools.get(track)?.refs(id) {
                return Some(refs);
            }
        }
        if let Some(id) = self.composed_scene_cell(self.current_scene, track) {
            if let Some(refs) = self.track_pools.get(track)?.refs(id) {
                return Some(refs);
            }
        }
        self.scenes
            .get(self.current_scene)?
            .cell_sounds
            .get(track)
            .copied()
    }

    pub fn save_effective_track_pattern(&mut self, track: usize, data: TrackPatternData) -> bool {
        let Some(id) = self.effective_pattern_id(track) else {
            // Rack member under a `None` pointer, or with no cell in the active
            // clip: the edit creates them (rack-clips spec §4.2).
            let scene = self.current_scene;
            return self.ensure_rack_clip_cell(scene, track, data).is_some();
        };
        self.track_pools
            .get_mut(track)
            .is_some_and(|pool| pool.store(id, data))
    }

    pub fn launch_scene(&mut self, scene: usize) -> Option<Vec<Option<TrackPatternData>>> {
        let track_count = self.scenes.get(scene)?.cells.len();
        let mut track_patterns = Vec::with_capacity(track_count);
        for track in 0..track_count {
            // Rack composition (§4.1): a member of a clip-bearing rack plays
            // its clip's cell, and `None` (no pointer, or a silent member)
            // installs an empty pattern rather than keeping the last one.
            let data = match self.composed_scene_cell(scene, track) {
                Some(id) => Some(self.track_pools.get(track)?.get(id)?),
                None => None,
            };
            track_patterns.push(data);
        }

        self.current_scene = scene;
        self.track_overrides.fill(None);
        // The live lanes now hold this scene's rack clips (rack-clips §4.4).
        self.adopt_live_rack_clips();
        Some(track_patterns)
    }

    pub fn launch_track_pattern(
        &mut self,
        track: usize,
        id: PatternId,
    ) -> Option<TrackPatternData> {
        let data = self.track_pools.get(track)?.get(id)?;
        *self.track_overrides.get_mut(track)? = Some(id);
        Some(data)
    }

    /// Pin the already-playing pattern without composing/copying its devices.
    pub fn pin_track_override_to_effective(&mut self, track: usize) -> bool {
        let Some(id) = self.effective_pattern_id(track) else { return false };
        let Some(pool) = self.track_pools.get(track) else { return false };
        let Some(sound) = pool.refs(id) else { return false };
        if !pool.sounds.patches.contains_key(&sound.patch) || !pool.sounds.mixes.contains_key(&sound.mix) {
            return false;
        }
        let Some(target) = self.track_overrides.get_mut(track) else { return false };
        *target = Some(id);
        true
    }

    /// Pin `track`'s session override to `playing` (the pattern the lane
    /// sounds before a cell edit) unless an override is already set. A
    /// quantized clip launch or stop edits the current scene's cell now but
    /// changes what sounds only at the boundary; until then an unpinned
    /// lane would let any masked save-back file the outgoing pattern's live
    /// content under the edited cell.
    pub fn pin_override_if_unset(&mut self, track: usize, playing: Option<PatternId>) {
        if let Some(slot @ None) = self.track_overrides.get_mut(track) {
            *slot = playing;
        }
    }

    /// Resolve every selected cell before changing any override. This keeps a
    /// masked scene launch atomic when a scene contains a stale or empty cell.
    pub fn launch_scene_tracks(
        &mut self,
        scene: usize,
        tracks: &[usize],
    ) -> Option<Vec<(usize, TrackPatternData)>> {
        self.scenes.get(scene)?;
        let resolved = tracks
            .iter()
            .copied()
            .map(|track| {
                let id = self.composed_scene_cell(scene, track)?;
                let data = self.track_pools.get(track)?.get(id)?;
                Some((track, id, data))
            })
            .collect::<Option<Vec<_>>>()?;

        for (track, id, _) in &resolved {
            *self.track_overrides.get_mut(*track)? = Some(*id);
        }
        Some(
            resolved
                .into_iter()
                .map(|(track, _, data)| (track, data))
                .collect(),
        )
    }

    fn visible_pattern_ids(&self, track: usize) -> Vec<PatternId> {
        let Some(pool) = self.track_pools.get(track) else {
            return Vec::new();
        };
        // Take chunks are hidden from the clip grid (takes spec 11.2):
        // ownership by a take is the single source of truth for "hidden".
        // The track-sound carrier (track-sound spec §2.1) is not a clip
        // either.
        let takes = self.take_pools.get(track);
        let track_sound = self.track_sound_pattern(track);
        let mut ids = pool
            .patterns
            .keys()
            .copied()
            .filter(|id| !takes.is_some_and(|takes| takes.is_claimed(*id)))
            .filter(|id| Some(*id) != track_sound)
            .collect::<Vec<_>>();
        ids.sort_by_key(|id| id.0);
        ids
    }

    /// Per track, the patterns only their own entry saves: every one the
    /// mixer shows that neither a scene cell nor a rack clip holds. One a
    /// rack clip holds is still listed where `arrangement` plays it: an
    /// arrangement clip can name a scene cell's pattern or a loose one, not
    /// a rack clip's.
    pub(crate) fn loose_patterns(
        &self,
        arrangement: &super::ProjectArrangement,
        num_tracks: usize,
    ) -> Vec<Vec<PatternId>> {
        (0..num_tracks)
            .map(|track| {
                let in_rack_clip = |id: PatternId| {
                    self.rack_banks.iter().any(|bank| {
                        bank.members.iter().position(|member| *member == track).is_some_and(|at| {
                            bank.clips.iter().any(|clip| clip.cells.get(at) == Some(&Some(id)))
                        })
                    })
                };
                let arranged = |id: PatternId| {
                    arrangement
                        .track_lanes
                        .get(track)
                        .is_some_and(|lane| lane.iter().any(|clip| clip.pattern_id == Some(id.0)))
                };
                self.visible_pattern_ids(track)
                    .into_iter()
                    .filter(|id| {
                        !self
                            .scenes
                            .iter()
                            .any(|scene| scene.cells.get(track).copied().flatten() == Some(*id))
                    })
                    .filter(|id| !in_rack_clip(*id) || arranged(*id))
                    .collect()
            })
            .collect()
    }

    fn is_visible_pattern(&self, track: usize, id: PatternId) -> bool {
        let Some(pool) = self.track_pools.get(track) else {
            return false;
        };
        if !pool.contains(id) {
            return false;
        }
        if self.take_pools.get(track).is_some_and(|takes| takes.is_claimed(id)) {
            return false;
        }
        self.track_sound_pattern(track) != Some(id)
    }

    /// Resolve every visible pattern's visual clip-slot row on `track`.
    /// Explicit `pool.slots` entries win (including `Some(None)` for unplaced
    /// clips). Any visible pattern without an explicit slot gets its first
    /// referencing scene index if unoccupied, else the first free row from 0.
    pub fn resolved_pattern_slots(&self, track: usize) -> HashMap<PatternId, Option<usize>> {
        let Some(pool) = self.track_pools.get(track) else {
            return HashMap::new();
        };
        let ids = self.visible_pattern_ids(track);
        let mut resolved = HashMap::with_capacity(ids.len());
        let mut occupied = HashSet::new();
        for &id in &ids {
            if let Some(&explicit) = pool.slots.get(&id) {
                resolved.insert(id, explicit);
                if let Some(row) = explicit {
                    occupied.insert(row);
                }
            }
        }
        for &id in &ids {
            if resolved.contains_key(&id) {
                continue;
            }
            let preferred = (0..self.scenes.len())
                .position(|scene_idx| self.composed_scene_cell(scene_idx, track) == Some(id));
            let row = match preferred {
                Some(row) if !occupied.contains(&row) => row,
                _ => (0usize..).find(|row| !occupied.contains(row)).unwrap_or(0),
            };
            occupied.insert(row);
            resolved.insert(id, Some(row));
        }
        resolved
    }

    /// Pin every visible pattern's resolved slot into `pool.slots` so
    /// subsequent moves, swaps, or insertions never shift existing clips.
    pub fn ensure_pattern_slots(&mut self, track: usize) {
        let resolved = self.resolved_pattern_slots(track);
        if let Some(pool) = self.track_pools.get_mut(track) {
            for (id, slot) in resolved {
                pool.slots.entry(id).or_insert(slot);
            }
        }
    }

    fn first_free_pattern_slot_from(&self, track: usize, start: usize) -> usize {
        let resolved = self.resolved_pattern_slots(track);
        let occupied: HashSet<usize> = resolved.values().copied().flatten().collect();
        (start..).find(|row| !occupied.contains(row)).unwrap_or(start)
    }

    /// Move pattern `id` of `track` to visual clip slot `target_slot` (`None`:
    /// unplaced), swapping with any pattern currently occupying `target_slot`.
    /// Never modifies scene cell assignments (`Scene::cells`).
    pub fn move_track_pattern_slot(
        &mut self,
        track: usize,
        id: PatternId,
        target_slot: Option<usize>,
    ) -> bool {
        if !self.is_visible_pattern(track, id) {
            return false;
        }
        self.ensure_pattern_slots(track);
        let visible = self.visible_pattern_ids(track);
        let Some(pool) = self.track_pools.get_mut(track) else {
            return false;
        };
        let old_slot = pool.slots.get(&id).copied().flatten();
        if old_slot == target_slot {
            return true;
        }
        if let Some(dest) = target_slot {
            let occupants: Vec<PatternId> = visible
                .into_iter()
                .filter(|other| *other != id && pool.slots.get(other).copied().flatten() == Some(dest))
                .collect();
            for other in occupants {
                pool.slots.insert(other, old_slot);
            }
        }
        pool.slots.insert(id, target_slot);
        true
    }

    /// Rename pattern `id` of `track` (empty/whitespace clears the custom name).
    pub fn rename_track_pattern(&mut self, track: usize, id: PatternId, name: String) -> bool {
        if !self.is_visible_pattern(track, id) {
            return false;
        }
        self.track_pools
            .get_mut(track)
            .is_some_and(|pool| pool.set_name(id, name))
    }

    /// Duplicate pattern `source_id` of `track` into the slot directly below
    /// it, shifting clips at `>= source_slot + 1` down by one (mirroring
    /// `audio_clip_duplicate`). Never modifies scene cell assignments or the
    /// live playing override.
    pub fn duplicate_track_pattern_to_next_slot(
        &mut self,
        track: usize,
        source_id: PatternId,
    ) -> Option<PatternId> {
        if !self.is_visible_pattern(track, source_id) {
            return None;
        }
        self.ensure_pattern_slots(track);
        let visible = self.visible_pattern_ids(track);
        let pool = self.track_pools.get_mut(track)?;
        let source = pool.get(source_id)?;
        let source_slot = pool.slots.get(&source_id).copied().flatten();
        let source_name = pool.name(source_id).to_string();
        let id = pool.insert(source);
        if !source_name.is_empty() {
            pool.names.insert(id, source_name);
        }
        if let Some(row) = source_slot {
            let next = row + 1;
            for other in visible {
                if let Some(Some(slot)) = pool.slots.get_mut(&other) {
                    if *slot >= next {
                        *slot += 1;
                    }
                }
            }
            pool.slots.insert(id, Some(next));
        } else {
            pool.slots.insert(id, None);
        }
        Some(id)
    }

    /// Insert a brand-new empty pattern clip on `track` at visual clip slot
    /// `slot` (`None`: first free slot from row 0), inheriting the track's
    /// current sound (`Patch` and `Mix`) with all per-step p-locks cleared and
    /// an empty default sequence. Fails if `slot` is already occupied by a
    /// visible pattern. Never modifies scene cell assignments or the live
    /// playing override.
    pub fn insert_empty_track_pattern(
        &mut self,
        track: usize,
        slot: Option<usize>,
        fallback_instrument_type: InstrumentType,
    ) -> Result<PatternId, String> {
        if track >= self.track_pools.len() {
            return Err(format!("Track {} has no pattern pool", track + 1));
        }
        self.ensure_pattern_slots(track);
        let target_slot = match slot {
            Some(dest) => {
                let occupied = self
                    .resolved_pattern_slots(track)
                    .into_values()
                    .any(|row| row == Some(dest));
                if occupied {
                    return Err(format!(
                        "Clip slot {} on track {} is already occupied",
                        dest + 1,
                        track + 1
                    ));
                }
                dest
            }
            None => self.first_free_pattern_slot_from(track, 0),
        };
        let sound_refs = self
            .track_sound_refs(track)
            .or_else(|| self.effective_sound_refs(track));
        let pool = self
            .track_pools
            .get_mut(track)
            .ok_or_else(|| format!("Track {} has no pattern pool", track + 1))?;
        let mut patch = sound_refs
            .and_then(|refs| pool.sounds.patches.get(&refs.patch))
            .map(|arc| (**arc).clone())
            .unwrap_or_else(|| {
                let mut default_patch = Patch::new_default();
                default_patch.instrument_type = fallback_instrument_type;
                default_patch
            });
        patch.clear_step_plocks();
        let mix = sound_refs
            .and_then(|refs| pool.sounds.mixes.get(&refs.mix))
            .map(|arc| (**arc).clone())
            .unwrap_or_default();
        let data = TrackPatternData::compose(&TrackPatternSeq::new_default(), &patch, &mix);
        let id = pool.insert(data);
        pool.slots.insert(id, Some(target_slot));
        Ok(id)
    }

    pub fn track_pattern_cells(&self, track: usize) -> Vec<TrackPatternCellView> {
        let Some(pool) = self.track_pools.get(track) else {
            return Vec::new();
        };
        // Respect clip-bearing rack composition (`composed_scene_cell`) so
        // drum rack member tracks report the rack clip's assigned/active
        // pattern rather than stale or empty raw `scene.cells` entries.
        let assigned = self.composed_scene_cell(self.current_scene, track);
        let override_id = self.track_overrides.get(track).copied().flatten();
        let active = override_id.or(assigned);
        let overridden = override_id.is_some();
        let ids = self.visible_pattern_ids(track);
        let slots = self.resolved_pattern_slots(track);
        ids.into_iter()
            .map(|pattern_id| TrackPatternCellView {
                pattern_id,
                assigned_to_current_scene: Some(pattern_id) == assigned,
                active_effective: Some(pattern_id) == active,
                overridden,
                slot: slots.get(&pattern_id).copied().flatten(),
                name: pool.name(pattern_id).to_string(),
            })
            .collect()
    }

    /// Scene-bank membership of this track's clips: for every pool pattern a
    /// scene cell on `track` references, the indices of the banks holding
    /// those scenes (a pattern reachable from two banks lists both). Patterns
    /// no scene references are absent — the mixer clip grid treats those
    /// orphans as belonging to whichever bank is being viewed, so a freshly
    /// created clip is never unreachable.
    pub fn track_pattern_bank_indices(
        &self,
        track: usize,
    ) -> std::collections::HashMap<PatternId, Vec<usize>> {
        let mut memberships: std::collections::HashMap<PatternId, Vec<usize>> =
            std::collections::HashMap::new();
        let mut offset = 0usize;
        for (bank_index, bank) in self.banks.iter().enumerate() {
            let end = (offset + bank.len).min(self.scenes.len());
            for scene_idx in offset..end {
                let Some(id) = self.composed_scene_cell(scene_idx, track) else {
                    continue;
                };
                let banks = memberships.entry(id).or_default();
                if !banks.contains(&bank_index) {
                    banks.push(bank_index);
                }
            }
            offset += bank.len;
        }
        memberships
    }

    pub fn set_cell(&mut self, scene: usize, track: usize, id: PatternId) -> bool {
        let Some(pool) = self.track_pools.get(track) else {
            return false;
        };
        // Assigning a pattern to a cell repoints the cell's sound at the
        // pattern's (§17.3: after any launch/assignment, cell and pattern
        // name the same entities).
        let Some(refs) = pool.refs(id) else {
            return false;
        };
        let Some(scene) = self.scenes.get_mut(scene) else {
            return false;
        };
        if track >= scene.cells.len() {
            return false;
        }

        scene.cells[track] = Some(id);
        if let Some(cell_sound) = scene.cell_sounds.get_mut(track) {
            *cell_sound = refs;
        }
        true
    }

    pub fn clear_cell(&mut self, scene: usize, track: usize) -> Option<PatternId> {
        let scene = self.scenes.get_mut(scene)?;
        let cell = scene.cells.get_mut(track)?;
        let cleared = cell.take();
        if let Some(id) = cleared {
            if self.track_overrides.get(track).copied().flatten() == Some(id) {
                self.track_overrides[track] = None;
            }
        }
        cleared
    }

    pub fn fork_track_pattern(&mut self, track: usize) -> Option<PatternId> {
        self.ensure_pattern_slots(track);
        let slot = self.first_free_pattern_slot_from(track, 0);
        let source = self.effective_track_pattern(track)?;
        let pool = self.track_pools.get_mut(track)?;
        let id = pool.insert(source);
        pool.slots.insert(id, Some(slot));
        *self.track_overrides.get_mut(track)? = Some(id);
        Some(id)
    }

    pub fn clone_track_pattern_into_current_scene(&mut self, track: usize) -> Option<PatternId> {
        let source_id = self
            .track_overrides
            .get(track)
            .copied()
            .flatten()
            .or_else(|| {
                self.scenes
                    .get(self.current_scene)
                    .and_then(|scene| scene.cells.get(track))
                    .copied()
                    .flatten()
            })?;
        self.clone_track_pattern_id_into_current_scene(track, source_id)
    }

    pub fn clone_track_pattern_id_into_current_scene(
        &mut self,
        track: usize,
        source_id: PatternId,
    ) -> Option<PatternId> {
        if track >= self.scenes.get(self.current_scene)?.cells.len() {
            return None;
        }
        self.ensure_pattern_slots(track);
        let source_slot = self
            .track_pools
            .get(track)?
            .slots
            .get(&source_id)
            .copied()
            .flatten();
        let next_slot = self.first_free_pattern_slot_from(track, source_slot.map_or(0, |s| s + 1));
        let source = self.track_pools.get(track)?.get(source_id)?;
        let source_name = self.track_pools.get(track)?.name(source_id).to_string();
        let pool = self.track_pools.get_mut(track)?;
        let id = pool.insert(source);
        pool.slots.insert(id, Some(next_slot));
        if !source_name.is_empty() {
            pool.names.insert(id, source_name);
        }
        let refs = pool.refs(id)?;
        let scene = self.scenes.get_mut(self.current_scene)?;
        scene.cells[track] = Some(id);
        if let Some(cell_sound) = scene.cell_sounds.get_mut(track) {
            *cell_sound = refs;
        }
        *self.track_overrides.get_mut(track)? = None;
        Some(id)
    }

    pub fn delete_track_pattern(&mut self, track: usize, id: PatternId) -> bool {
        // Chunk patterns are deleted only through their owning take
        // (takes spec 6.4); direct deletion would corrupt the take.
        if self
            .take_pools
            .get(track)
            .is_some_and(|takes| takes.is_claimed(id))
        {
            return false;
        }
        // The track-sound carrier is not user-deletable content (§2.1): it
        // is the persistent sound of the track itself.
        if self.track_sound_pattern(track) == Some(id) {
            return false;
        }
        let Some(pool) = self.track_pools.get_mut(track) else {
            return false;
        };
        if pool.remove(id).is_none() {
            return false;
        }
        for scene in &mut self.scenes {
            if scene.cells.get(track).copied().flatten() == Some(id) {
                scene.cells[track] = None;
            }
        }
        if self.track_overrides.get(track).copied().flatten() == Some(id) {
            self.track_overrides[track] = None;
        }
        true
    }

    pub fn new_scene(&mut self) -> usize {
        let mut bank = self
            .banks
            .last()
            .expect("a project always has at least one scene bank")
            .id;
        if self.banks.last().is_some_and(|bank| bank.len >= MAX_SCENES_PER_BANK) {
            bank = self
                .create_scene_bank()
                .expect("scene bank identity space exhausted");
        }
        self.new_scene_in_bank(bank, SceneSwapInheritance::Source(self.current_scene))
            .expect("the legacy append path always targets a valid non-full bank")
    }

    /// A new scene at the end of `bank_id`, cloned from the current scene;
    /// its swap state (slot enables, rig spec §3.3) is taken as
    /// `inheritance` says.
    pub fn new_scene_in_bank(
        &mut self,
        bank_id: SceneBankId,
        inheritance: SceneSwapInheritance,
    ) -> Result<usize, String> {
        let bank_index = self
            .banks
            .iter()
            .position(|bank| bank.id == bank_id)
            .ok_or_else(|| format!("Scene bank {} does not exist", bank_id.0))?;
        if self.banks[bank_index].len >= MAX_SCENES_PER_BANK {
            return Err(format!(
                "Scene bank {} already contains {MAX_SCENES_PER_BANK} scenes",
                bank_id.0
            ));
        }
        let scene_idx = self.banks[..=bank_index]
            .iter()
            .map(|bank| bank.len)
            .sum::<usize>();
        let source_scene = self.scenes.get(self.current_scene).cloned();
        let swap_state = self.inherited_scene_swap_state(inheritance, scene_idx);
        let mut cells = vec![None; self.track_pools.len()];
        let mut cell_sounds = Vec::with_capacity(self.track_pools.len());
        for track in 0..self.track_pools.len() {
            // Scene create forks eagerly per track (§17.3): a cloned pattern
            // inserted into the pool mints a fresh Patch + Mix, and the new
            // cell adopts them. A track with no effective pattern still
            // forks its current cell's sound so the new cell resolves.
            // A clip-bearing rack's member resolves through the rack clip, not
            // this cell (rack-clips spec §4.1): forking it would mint a pool
            // pattern nothing can ever play.
            let source_pattern = if self.rack_member_slot(track).is_some() {
                None
            } else {
                self.effective_track_pattern(track)
            };
            match source_pattern {
                Some(source) => {
                    self.ensure_pattern_slots(track);
                    let slot = self.first_free_pattern_slot_from(track, scene_idx);
                    let id = self.track_pools[track].insert(source);
                    self.track_pools[track].slots.insert(id, Some(slot));
                    cells[track] = Some(id);
                    cell_sounds.push(
                        self.track_pools[track]
                            .refs(id)
                            .expect("pattern just inserted"),
                    );
                }
                None => {
                    let source_refs = self.effective_sound_refs(track);
                    let sounds = &mut self.track_pools[track].sounds;
                    cell_sounds.push(match source_refs {
                        Some(refs) => sounds.fork(refs),
                        None => sounds.insert(Patch::new_default(), Mix::default()),
                    });
                }
            }
        }

        let (
            bus_patterns,
            mod_connections,
            neural_networks,
            graph_overrides,
            rack_clips,
            scene_slots,
            mut project_process_chain,
        ) = source_scene
            .map(|scene| {
                (
                    scene.bus_patterns,
                    scene.mod_connections,
                    scene.neural_networks,
                    scene.graph_overrides,
                    scene.rack_clips,
                    scene.scene_slots,
                    scene.project_process_chain,
                )
            })
            .unwrap_or_default();
        // Every scene carries the default lanes (docs/default-process-lanes-spec.md).
        crate::process::ensure_default_project_layer(&mut project_process_chain);
        let next_id = self.next_scene_id;
        self.next_scene_id = self
            .next_scene_id
            .checked_add(1)
            .expect("scene identity space exhausted");
        let default_name = format!("Scene {}", self.scenes.len() + 1);
        let mut scene = Scene {
            id: SceneId(next_id),
            name: default_name,
            cells,
            cell_sounds,
            bus_patterns,
            mod_connections,
            neural_networks,
            graph_overrides,
            rack_clips,
            slot_enable: Default::default(),
            parked_kits: Default::default(),
            parked_instances: Default::default(),
            scene_slots,
            project_process_chain,
        };
        swap_state.apply_to(&mut scene);
        self.scenes.insert(scene_idx, scene);
        // A clip-bearing rack gets its own new clip the way each plain track
        // got a forked pattern above: the current scene's clip is forked (one
        // fresh pattern, Patch and Mix per member) and the new scene points at
        // it, so the rack has somewhere new to put sounds and steps instead of
        // sharing the clip it was already playing. A rack the current scene
        // left silent stays silent here.
        self.fork_rack_clips_for_new_scene(scene_idx);
        self.banks[bank_index].len += 1;
        self.current_scene = scene_idx;
        self.track_overrides.fill(None);
        // Creating and entering a new scene updates every track's active sound
        // to the new scene's freshly forked variation (§2.10).
        self.sync_all_track_sounds_to_effective();
        Ok(scene_idx)
    }

    /// Reorders the per-track take pool so it stays parallel with
    /// `track_pools` when a track lane moves (undo of a track delete).
    pub fn move_track_take_pool(&mut self, from: usize, to: usize) {
        while self.take_pools.len() < self.track_pools.len() {
            self.take_pools.push(TrackTakePool::default());
        }
        if from >= self.take_pools.len() || to >= self.take_pools.len() || from == to {
            return;
        }
        let pool = self.take_pools.remove(from);
        self.take_pools.insert(to, pool);
    }

    pub fn remove_track(&mut self, track: usize) -> bool {
        if track >= self.track_pools.len() {
            return false;
        }

        self.track_pools.remove(track);
        if track < self.take_pools.len() {
            self.take_pools.remove(track);
        }
        for scene in &mut self.scenes {
            if track < scene.cells.len() {
                scene.cells.remove(track);
            }
            if track < scene.cell_sounds.len() {
                scene.cell_sounds.remove(track);
            }
            // The scene's own routes address tracks by index too: drop the
            // deleted track's and shift the rest down with their tracks, in
            // every scene, not only the live snapshot (PatternSnapshot::
            // remove_track) — or each later cable lands one track off, and
            // one past the end is dropped.
            super::track_delete_remap::remap_scene_routes_after_track_delete(
                &mut scene.mod_connections,
                &mut scene.neural_networks,
                &mut scene.graph_overrides,
                track,
            );
        }
        if track < self.track_overrides.len() {
            self.track_overrides.remove(track);
        }
        if track < self.track_sounds.len() {
            self.track_sounds.remove(track);
        }
        self.remove_track_slot_enable(track);
        true
    }

    pub fn purge_unused_track_patterns(&mut self) -> usize {
        let mut removed = 0;
        for track in 0..self.track_pools.len() {
            let mut referenced = HashSet::new();
            for scene in &self.scenes {
                if let Some(id) = scene.cells.get(track).copied().flatten() {
                    referenced.insert(id);
                }
            }
            if let Some(id) = self.track_overrides.get(track).copied().flatten() {
                referenced.insert(id);
            }
            // Take chunks are referenced through take ownership, never scene
            // cells (takes spec 6.1); purging must not drop them. The
            // track-sound carrier is likewise a permanent referent (§2.1).
            if let Some(takes) = self.take_pools.get(track) {
                referenced.extend(takes.claimed());
            }
            if let Some(id) = self.track_sound_pattern(track) {
                referenced.insert(id);
            }

            let before = self.track_pools[track].patterns.len();
            self.track_pools[track]
                .patterns
                .retain(|id, _| referenced.contains(id));
            self.track_pools[track]
                .slots
                .retain(|id, _| referenced.contains(id));
            self.track_pools[track]
                .names
                .retain(|id, _| referenced.contains(id));
            removed += before - self.track_pools[track].patterns.len();
        }
        removed
    }

    /// Every sound entity pair still reachable on `track` — pattern refs
    /// (take chunks are pool patterns, so they're included), scene cell
    /// refs, and take sounds. Anything outside this set is an orphan:
    /// invisible to the model, awaiting pruning (§17.4).
    pub fn referenced_track_sounds(&self, track: usize) -> HashSet<SoundRefs> {
        let mut keep = self
            .track_pools
            .get(track)
            .map(|pool| pool.referenced_sounds())
            .unwrap_or_default();
        for scene in &self.scenes {
            if let Some(refs) = scene.cell_sounds.get(track) {
                keep.insert(*refs);
            }
        }
        if let Some(takes) = self.take_pools.get(track) {
            for take in &takes.takes {
                keep.insert(take.sound);
            }
        }
        keep
    }

    /// Drop every orphaned entity from every track's pool (§17.4 pruning).
    /// Safe wherever no one holds `PatchId`/`MixId` into the pools from
    /// outside `ProjectScenes` — undo lane snapshots clone pools wholesale,
    /// so they stay self-consistent regardless.
    pub fn prune_unreferenced_sounds(&mut self) -> usize {
        let mut removed = 0;
        for track in 0..self.track_pools.len() {
            let keep = self.referenced_track_sounds(track);
            let pool = &mut self.track_pools[track].sounds;
            let before = pool.patches.len() + pool.mixes.len();
            pool.retain_refs(&keep);
            removed += before - (pool.patches.len() + pool.mixes.len());
        }
        removed
    }

    /// The §17.2 always-resolves invariant: every scene cell, pool pattern,
    /// and take holds `(patch_ref, mix_ref)` that resolve in its track's
    /// entity pool — unconditionally. (§18.1 exit criterion.)
    pub fn validate_sound_refs(&self) -> Result<(), String> {
        for (track, pool) in self.track_pools.iter().enumerate() {
            for (id, stored) in &pool.patterns {
                if !pool.sounds.resolves(stored.sound) {
                    return Err(format!(
                        "Track {} pattern {} holds a sound ref that does not resolve",
                        track + 1,
                        id.0
                    ));
                }
            }
        }
        for (scene_idx, scene) in self.scenes.iter().enumerate() {
            if scene.cell_sounds.len() != scene.cells.len() {
                return Err(format!(
                    "Scene {} cell sounds ({}) are not parallel to cells ({})",
                    scene_idx + 1,
                    scene.cell_sounds.len(),
                    scene.cells.len()
                ));
            }
            for (track, refs) in scene.cell_sounds.iter().enumerate() {
                let resolves = self
                    .track_pools
                    .get(track)
                    .is_some_and(|pool| pool.sounds.resolves(*refs));
                if !resolves {
                    return Err(format!(
                        "Scene {} track {} cell sound does not resolve",
                        scene_idx + 1,
                        track + 1
                    ));
                }
            }
        }
        for (track, takes) in self.take_pools.iter().enumerate() {
            for take in &takes.takes {
                let resolves = self
                    .track_pools
                    .get(track)
                    .is_some_and(|pool| pool.sounds.resolves(take.sound));
                if !resolves {
                    return Err(format!(
                        "Track {} take {} sound does not resolve",
                        track + 1,
                        take.id.0
                    ));
                }
            }
        }
        // The track sound (track-sound spec §2.1) always resolves: its
        // carrier pattern exists in the pool (the pattern loop above then
        // validates its refs).
        for track in 0..self.track_pools.len() {
            let resolves = self
                .track_sounds
                .get(track)
                .copied()
                .flatten()
                .is_some_and(|id| self.track_pools[track].contains(id));
            if !resolves {
                return Err(format!(
                    "Track {} has no resolving track sound",
                    track + 1
                ));
            }
        }
        Ok(())
    }

    pub(super) fn edit_other_track_patterns<F>(&mut self, track: usize, mut edit: F) -> bool
    where
        F: FnMut(&mut TrackPatternData),
    {
        let current_effective = self.effective_pattern_id(track);
        let Some(pool) = self.track_pools.get_mut(track) else {
            return false;
        };
        // Callers apply structural (non-idempotent) device edits — slot
        // inserts/removes/moves — so each distinct sound entity must be
        // visited exactly once: patterns sharing a Patch (a take's chunks)
        // are edited through one representative.
        let effective_sound = current_effective.and_then(|id| pool.refs(id));
        let mut representatives: Vec<PatternId> = Vec::new();
        let mut seen: HashSet<PatchId> = HashSet::new();
        let mut ids: Vec<PatternId> = pool.patterns.keys().copied().collect();
        ids.sort_by_key(|id| id.0);
        for id in ids {
            if Some(id) == current_effective {
                continue;
            }
            let Some(sound) = pool.refs(id) else {
                continue;
            };
            if Some(sound.patch) == effective_sound.map(|refs| refs.patch) {
                continue;
            }
            if seen.insert(sound.patch) {
                representatives.push(id);
            }
        }
        for id in representatives {
            pool.edit(id, |data| edit(data));
        }
        // Bare-cell sounds (§17.2 "no steps ≠ no sound"): an entity
        // referenced only by a scene cell has no pattern representative,
        // but it is still a live sound — the same structural edit must
        // reach it, or its device chain drifts from the track's and later
        // slot edits fail validation against it.
        let mut cell_only: Vec<SoundRefs> = Vec::new();
        for scene in &self.scenes {
            if let Some(refs) = scene.cell_sounds.get(track) {
                if !seen.contains(&refs.patch)
                    && Some(refs.patch) != effective_sound.map(|refs| refs.patch)
                    && seen.insert(refs.patch)
                {
                    cell_only.push(*refs);
                }
            }
        }
        for refs in cell_only {
            let Some(mut data) = pool.compose_bare_sound(refs) else {
                continue;
            };
            edit(&mut data);
            let (_seq, patch, mix) = data.split();
            pool.sounds.patches.insert(refs.patch, Arc::new(patch));
            pool.sounds.mixes.insert(refs.mix, Arc::new(mix));
        }
        true
    }
}
