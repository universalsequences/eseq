use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::plock_variants::PlockVariantRegistry;
use crate::sequencer::{
    BusId, EffectInstanceId, InstrumentDeviceValuesSnapshot, MidiFxInstanceId, PatternId,
    RackSlotId, RackSlotValuesSnapshot, SceneId, StepCellSnapshot, StepSlotPlocks, TrackId,
    TrackParamsSnapshot, TrackPatternId,
};
use crate::effects::EffectSlotValuesSnapshot;
use crate::macro_engine::TrackInstrumentMacroMappings;
use crate::macro_engine::TrackEffectMacroMappings;
use crate::macro_engine::TrackMidiFxMacroMappings;
use crate::sequencer::TrackInstrumentPatternStateSnapshot;
use crate::sequencer::RackSlotPatternStateSnapshot;

pub const DEFAULT_HISTORY_ENTRY_LIMIT: usize = 256;
pub const DEFAULT_HISTORY_BYTE_LIMIT: usize = 64 * 1024 * 1024;
pub const FALLBACK_GESTURE_IDLE_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyMode {
    UserEdit,
    Undo,
    Redo,
    ProjectLoad,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryPolicy {
    Record,
    Coalesce(MergeKey),
    Ignore,
    Barrier,
}

#[derive(Clone, Debug)]
pub enum EditPatch {
    Composite(Vec<EditPatch>),
    StepCells(StepCellsPatch),
    PatternGeometry(PatternGeometryPatch),
    TrackParams(TrackParamsPatch),
    TrackParamsBatch(TrackParamsBatchPatch),
    BusMixer(BusMixerPatch),
    DeviceValues(DeviceValuesPatch),
    InstrumentBinding(InstrumentBindingPatch),
    EffectChain(EffectChainPatch),
    BusEffectChain(BusEffectChainPatch),
    BusEffectValues(BusEffectValuesPatch),
    RackEffectChain(RackEffectChainPatch),
    MidiFxChain(MidiFxChainPatch),
    RackSlotStructure(RackSlotStructurePatch),
    TrackCreation(TrackCreationPatch),
    TrackDeletion(TrackDeletionPatch),
    TrackPresentation(TrackPresentationPatch),
    SceneSlot(SceneSlotPatch),
    /// Replay under one repository lock and publish once; a Composite would
    /// publish intermediate per-scene states while applying its children.
    SceneSlots(Vec<SceneSlotPatch>),
    RackClipAssignment(RackClipAssignmentPatch),
    SceneStructure(SceneStructurePatch),
    Arrangement(ArrangementStructurePatch),
    BusGroupStructure(BusGroupStructurePatch),
    InstanceStructure(InstanceStructurePatch),
    MacroConfiguration(MacroConfigurationPatch),
    TransportParams(TransportParamsPatch),
    BarTranspose(BarTransposePatch),
    GraphNodeProcessChain(GraphNodeProcessChainPatch),
    GraphOverride(GraphOverridePatch),
    NeuralNetwork(NeuralNetworkPatch),
    RackMacro(RackMacroPatch),
    RackPads(RackPadsPatch),
    AudioClipEdit(AudioClipEditPatch),
}

/// Before/after snapshot of one session [`crate::sequencer::AudioClip`] for
/// non-destructive waveform sculpting ops (Reverse, Silence, Gain, Fade,
/// Duplicate, PasteMix / Lift, PasteOverwrite, Edit bypass/delete/warp tweak).
#[derive(Clone, Debug)]
pub struct AudioClipEditPatch {
    pub track_id: TrackId,
    pub clip_id: crate::sequencer::AudioClipId,
    pub before: crate::sequencer::AudioClip,
    pub after: crate::sequencer::AudioClip,
}

impl AudioClipEditPatch {
    pub fn retained_bytes(&self) -> usize {
        fn clip_bytes(clip: &crate::sequencer::AudioClip) -> usize {
            clip.name.capacity()
                + clip.source.capacity()
                + clip.edits.capacity() * 160
                + clip.warp.markers.capacity() * 24
                + clip.scenes.capacity() * std::mem::size_of::<SceneId>()
        }
        std::mem::size_of::<Self>() + clip_bytes(&self.before) + clip_bytes(&self.after)
    }
}

/// A scene's clip pointer is an edit, not a snapshot of the rack's topology
/// or its entire pattern bank. Stable IDs keep replay independent of ordering.
#[derive(Clone, Debug)]
pub struct RackClipAssignmentPatch {
    pub scene: SceneId,
    pub group_id: u64,
    pub before: Option<crate::sequencer::RackClipId>,
    pub after: Option<crate::sequencer::RackClipId>,
}

#[derive(Clone, Debug)]
pub struct MacroConfigurationPatch {
    pub before: crate::macro_engine::MacroConfigurationState,
    pub after: crate::macro_engine::MacroConfigurationState,
}

impl MacroConfigurationPatch {
    pub fn retained_bytes(&self) -> usize {
        fn state_bytes(state: &crate::macro_engine::MacroConfigurationState) -> usize {
            state.macros.iter().map(|definition| {
                definition.name.capacity()
                    + definition.key.as_ref().map(String::capacity).unwrap_or(0)
                    + definition.mappings.capacity()
                        * std::mem::size_of::<crate::macro_engine::MacroMapping>()
            }).sum()
        }
        std::mem::size_of::<Self>() + state_bytes(&self.before) + state_bytes(&self.after)
    }
}

#[derive(Clone, Debug)]
pub struct BusStructureState {
    pub id: BusId,
    pub name: String,
    pub volume: f32,
    pub mute: bool,
    pub solo: bool,
    pub effects: BusEffectChainState,
    pub output: crate::project::BusOutput,
}

#[derive(Clone, Debug)]
pub struct BusGroupStructureState {
    pub buses: Vec<BusStructureState>,
    pub groups: Vec<GroupStructureState>,
    /// `App::track_order` (eseq-ssd6): a reorder is a structure edit, and
    /// moving a track between groups changes both in one step.
    pub track_order: Vec<TrackId>,
    pub scenes: crate::sequencer::ProjectScenes,
    /// The project groove pool: racks reference it, so a groove edit (pick,
    /// extract, delete-in-use) is one step over both.
    pub grooves: Vec<crate::project::ProjectGroove>,
}

/// The project's kind instances (docs/instance-kinds-spec.md §5) plus, for
/// edits that touch graph overrides (delete/duplicate/move/kit load), the
/// overrides keyed by the instances the edit touched. Create and rename
/// leave `overrides` empty.
#[derive(Clone, Debug)]
pub struct InstanceStructureState {
    pub instances: crate::project::ProjectInstances,
    pub overrides: Option<InstanceOverridesState>,
    /// Whether the evaluated project scratch imports a module, for an edit
    /// that also changes that import record (detaching a package together
    /// with its instances, spec §8.3). Replay adds or removes just that one
    /// import in the CURRENT evaluated scratch, so scratch edits made since
    /// (other attaches, evaluated code) survive undo/redo. `None` leaves the
    /// scratch alone.
    pub scratch_import: Option<ScratchImportState>,
    /// Every scene's parked project-owned instances (docs/rig-spec.md §10),
    /// by scene id, scenes parking none left out: a create parks its new
    /// instance outside the bank it was made in, a delete forgets it, a
    /// duplicate copies its source's, and one undo restores exactly that.
    pub parked_instances: Vec<(SceneId, Vec<u64>)>,
}

/// Where one list of graph overrides lives in the scene bank: a scene's own
/// list, or one clip of a rack's bank.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphOverrideSite {
    Scene(SceneId),
    Clip { group_id: u64, clip_id: crate::sequencer::RackClipId },
}

/// The graph overrides keyed by `ids`, wherever they live (every scene's own
/// list and every clip of every rack bank, pointed at or not). Replay splices
/// exactly these back: every entry keyed by one of `ids` is dropped and the
/// recorded ones re-inserted at their site, so overrides of every OTHER
/// sequencer, which graph edits change outside history, are left alone.
#[derive(Clone, Debug, Default)]
pub struct InstanceOverridesState {
    pub ids: Vec<u64>,
    pub sites: Vec<(GraphOverrideSite, Vec<crate::graph::ProjectGraphOverrides>)>,
    /// The `:document` scene slots of `ids` (docs/jaki-kind-spec.md §3.1),
    /// per scene: slot name -> stored value. Replay drops every document
    /// slot of `ids` and writes these back.
    pub documents: Vec<(GraphOverrideSite, Vec<(String, crate::process::ProcessLiteral)>)>,
    /// The process slots `ids` own (`TrackProcessSlot::owner_instance`,
    /// docs/rig-spec.md §10), as (slot id, owner): a delete clears them and
    /// replay makes the ownership by `ids` exactly this again.
    pub owned_processes: Vec<(crate::process::ProcessInstanceId, u64)>,
    /// The project macros `ids` own (`Macro::owner_instance_id`): deleting an
    /// instance removes them and unlocks mapped params; replay restores them.
    pub owned_macros: Vec<crate::macro_engine::Macro>,
}

impl InstanceOverridesState {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.ids.capacity() * std::mem::size_of::<u64>()
            + self
                .documents
                .iter()
                .flat_map(|(_, slots)| slots.iter())
                .map(|(name, _)| name.capacity() + 256)
                .sum::<usize>()
            + self
                .sites
                .iter()
                .map(|(_, graphs)| {
                    std::mem::size_of::<GraphOverrideSite>()
                        + graphs
                            .iter()
                            .map(|graph| {
                                std::mem::size_of::<crate::graph::ProjectGraphOverrides>()
                                    + graph.sequencer_name.capacity()
                                    + graph.node_intrinsics.len() * 256
                                    + graph.node_params.len() * 64
                                    + graph.edge_params.len() * 64
                            })
                            .sum::<usize>()
                })
                .sum::<usize>()
    }
}

/// One graph node's process chain (docs/graph-node-processes-spec.md) before
/// and after an edit made through a `graph-node-process-*` native
/// (eseq-waa9.23) or the host kinds' `edit-process`. The native or the
/// setter applies the edit; the host records this patch.
/// Replay writes the recorded chain back into the scene the edit was made in
/// and leaves every other override of the graph alone.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphNodeProcessChainPatch {
    pub scene: SceneId,
    pub sequencer_id: u64,
    pub node: usize,
    pub before: Option<crate::process::TrackProcessChain>,
    pub after: Option<crate::process::TrackProcessChain>,
}

impl GraphNodeProcessChainPatch {
    pub fn retained_bytes(&self) -> usize {
        fn chain_bytes(chain: &Option<crate::process::TrackProcessChain>) -> usize {
            chain.as_ref().map_or(0, |chain| {
                chain
                    .slots
                    .iter()
                    .map(|slot| {
                        std::mem::size_of::<crate::process::TrackProcessSlot>()
                            + slot.class_name.capacity()
                            + slot.expr_source.as_ref().map_or(0, String::capacity)
                            + (slot.inlets.len() + slot.bindings.len() + slot.fanout.len()) * 64
                            + slot.lanes.len() * 512
                    })
                    .sum()
            })
        }
        std::mem::size_of::<Self>() + chain_bytes(&self.before) + chain_bytes(&self.after)
    }
}

/// One graph override field (a node intrinsic, a node or edge param, a
/// sequencer-level config field or a group matrix cell) before and after a
/// host kind setter's edit (kind-bindings spec §14.2k). Replay writes the
/// recorded value back into the scene the edit was made in and leaves every
/// other field of the graph alone (a node's process chain included).
#[derive(Clone, Debug, PartialEq)]
pub struct GraphOverridePatch {
    pub scene: SceneId,
    pub sequencer_id: u64,
    pub before: crate::graph::GraphOverrideSlot,
    pub after: crate::graph::GraphOverrideSlot,
}

impl GraphOverridePatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.before.retained_bytes() + self.after.retained_bytes()
    }
}

/// One field of a native neural network (a network setting, a weight cell
/// or the matrix, a neuron's field) before and after a host kind setter's
/// edit (kind-bindings spec §14.2q). Replay writes the recorded value back
/// into the network in the scene the edit was made in and leaves every other
/// field alone.
#[derive(Clone, Debug, PartialEq)]
pub struct NeuralNetworkPatch {
    pub scene: SceneId,
    pub network_id: u64,
    pub before: crate::neural::NeuralSlot,
    pub after: crate::neural::NeuralSlot,
}

impl NeuralNetworkPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.before.retained_bytes() + self.after.retained_bytes()
    }
}

/// One drum rack's pad map before and after a pad variant edit
/// (docs/rack-pad-variants-spec.md): small enough to snapshot whole, so a
/// variant knob drag coalesces into one entry without touching the rest of
/// the bus/group structure.
#[derive(Clone, Debug, PartialEq)]
pub struct RackPadsPatch {
    pub group_id: u64,
    pub before: RackPadsState,
    pub after: RackPadsState,
}

/// A rack's pads and their parallel choke groups.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RackPadsState {
    pub pads: Vec<crate::project::ProjectRackPad>,
    pub choke_groups: Vec<Option<u8>>,
}

impl RackPadsState {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self
                .pads
                .iter()
                .map(|pad| {
                    std::mem::size_of_val(pad)
                        + pad.name.as_ref().map_or(0, String::len)
                        + pad
                            .values
                            .keys()
                            .map(|name| name.len() + std::mem::size_of::<f32>() + 32)
                            .sum::<usize>()
                })
                .sum::<usize>()
            + self.choke_groups.len()
    }
}

impl RackPadsPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.before.retained_bytes() + self.after.retained_bytes()
    }
}

/// One field of a drum rack macro (its name, value, or a mapping's range or
/// curve) before and after a rack panel or host kind edit (eseq-0l17.44).
/// Replay writes the recorded field back into the rack macros of the
/// pattern the edit was made in (and the live rack while that pattern
/// plays) and leaves the rest of the macro alone.
#[derive(Clone, Debug, PartialEq)]
pub struct RackMacroPatch {
    pub track: TrackId,
    pub pattern: PatternId,
    pub macro_id: crate::sequencer::RackMacroId,
    pub before: crate::sequencer::RackMacroField,
    pub after: crate::sequencer::RackMacroField,
}

impl RackMacroPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.before.retained_bytes() + self.after.retained_bytes()
    }
}

/// One module's import presence in the evaluated project scratch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScratchImportState {
    pub module: String,
    pub present: bool,
}

#[derive(Clone, Debug)]
pub struct InstanceStructurePatch {
    pub before: InstanceStructureState,
    pub after: InstanceStructureState,
}

impl EditPatch {
    /// The scratch import records replaying this entry (undo: the
    /// before-states, redo: the after-states) restores, so the host can
    /// mirror them into the draft scratch buffer and the module's
    /// `override` toggle, which live outside history.
    pub fn replayed_scratch_imports(&self, undo: bool) -> Vec<ScratchImportState> {
        match self {
            EditPatch::InstanceStructure(patch) => {
                let target = if undo { &patch.before } else { &patch.after };
                target.scratch_import.iter().cloned().collect()
            }
            EditPatch::Composite(patches) => {
                let mut imports: Vec<_> =
                    patches.iter().flat_map(|patch| patch.replayed_scratch_imports(undo)).collect();
                // Composite children replay in reverse on undo.
                if undo {
                    imports.reverse();
                }
                imports
            }
            _ => Vec::new(),
        }
    }
}

impl InstanceStructurePatch {
    pub fn retained_bytes(&self) -> usize {
        fn state_bytes(state: &InstanceStructureState) -> usize {
            state.instances.list.iter().map(|instance| {
                std::mem::size_of::<crate::project::ProjectInstance>()
                    + instance.kind.capacity()
                    + instance.label.capacity()
            }).sum::<usize>()
                + state.overrides.as_ref().map(InstanceOverridesState::retained_bytes).unwrap_or(0)
                + state.scratch_import.as_ref().map(|import| import.module.capacity()).unwrap_or(0)
                + state
                    .parked_instances
                    .iter()
                    .map(|(_, ids)| std::mem::size_of::<SceneId>() + ids.capacity() * 8)
                    .sum::<usize>()
        }
        std::mem::size_of::<Self>() + state_bytes(&self.before) + state_bytes(&self.after)
    }
}

#[derive(Clone, Debug)]
pub struct GroupStructureState {
    pub id: u64,
    pub name: String,
    pub color: [f32; 3],
    pub collapsed: bool,
    pub members: Vec<TrackId>,
    pub bus_id: BusId,
    pub rack: Option<crate::project::ProjectRackConfig>,
    /// Child racks, by stable `GroupId` — nesting survives undo unchanged
    /// because group ids, unlike track indices, never shift.
    pub rack_members: Vec<u64>,
}

#[derive(Clone, Debug)]
pub struct BusGroupStructurePatch {
    pub before: BusGroupStructureState,
    pub after: BusGroupStructureState,
}

impl BusGroupStructurePatch {
    pub fn retained_bytes(&self) -> usize {
        fn state_bytes(state: &BusGroupStructureState) -> usize {
            state.buses.iter().map(|bus| {
                bus.name.capacity() + BusEffectChainPatch::state_bytes(&bus.effects)
            }).sum::<usize>()
                + state.groups.capacity()
                    * std::mem::size_of::<GroupStructureState>()
                + SceneStructurePatch::state_bytes(&state.scenes)
                + state.grooves.iter().map(|groove| {
                    std::mem::size_of::<crate::project::ProjectGroove>()
                        + (groove.pad_rows.len() + 1)
                            * groove.shared_row.slots.len()
                            * std::mem::size_of::<crate::project::GrooveSlot>()
                }).sum::<usize>()
        }
        std::mem::size_of::<Self>() + state_bytes(&self.before) + state_bytes(&self.after)
    }
}

#[derive(Clone, Debug)]
pub struct TrackPresentationState {
    pub name: String,
    pub name_user_authored: bool,
    pub color: crate::track_color::TrackColor,
    pub collapsed: bool,
}

#[derive(Clone, Debug)]
pub struct TrackPresentationChange {
    pub track: TrackId,
    pub before: TrackPresentationState,
    pub after: TrackPresentationState,
}

#[derive(Clone, Debug)]
pub struct TrackPresentationPatch {
    pub changes: Vec<TrackPresentationChange>,
}

impl TrackPresentationPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.changes.capacity() * std::mem::size_of::<TrackPresentationChange>()
            + self.changes.iter()
                .map(|change| change.before.name.capacity() + change.after.name.capacity())
                .sum::<usize>()
    }
}

#[derive(Clone, Debug)]
pub struct SceneSlotPatch {
    pub scene: SceneId,
    pub name: String,
    pub before: Option<crate::process::ProcessLiteral>,
    pub after: Option<crate::process::ProcessLiteral>,
}

impl SceneSlotPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.name.capacity()
            + self.before.as_ref().map_or(0, crate::process::ProcessLiteral::retained_bytes)
            + self.after.as_ref().map_or(0, crate::process::ProcessLiteral::retained_bytes)
    }
}

/// The scene-independent half of a scene-structure edit: every track's lane
/// roster (eseq-53y7.6). Pattern chains restore out of `ProjectScenes`, but
/// the roster lives beside them in `PatternState::track_lane_rosters` and is
/// reconciled into every chain at each pattern activation — so an undo that
/// restored only the chains would be silently re-applied by the next
/// reconcile. Roster-aware edits (`apply_recorded_scene_structure_mutation`)
/// carry this; edits that cannot touch a roster leave it `None`.
#[derive(Clone, Debug)]
pub struct TrackLaneRosterPatch {
    pub before: Vec<crate::process::TrackLaneRoster>,
    pub after: Vec<crate::process::TrackLaneRoster>,
}

impl TrackLaneRosterPatch {
    fn state_bytes(state: &[crate::process::TrackLaneRoster]) -> usize {
        state
            .iter()
            .map(|roster| {
                roster.capacity() * std::mem::size_of::<crate::process::TrackLaneRosterSlot>()
                    + roster
                        .iter()
                        .map(|slot| slot.instance_name.capacity() + slot.class_name.capacity())
                        .sum::<usize>()
            })
            .sum()
    }

    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + Self::state_bytes(&self.before)
            + Self::state_bytes(&self.after)
    }
}

#[derive(Clone, Debug)]
pub struct SceneStructurePatch {
    pub before: crate::sequencer::ProjectScenes,
    pub after: crate::sequencer::ProjectScenes,
    /// Per-track lane rosters captured around the same edit, when the edit
    /// could have changed them. `None` means "this edit cannot move a
    /// roster", and replay leaves the rosters alone.
    pub rosters: Option<TrackLaneRosterPatch>,
}

impl SceneStructurePatch {
    /// A scene-structure patch that carries no roster change.
    pub fn new(
        before: crate::sequencer::ProjectScenes,
        after: crate::sequencer::ProjectScenes,
    ) -> Self {
        Self { before, after, rosters: None }
    }

    /// The same patch with the per-track lane rosters captured around the
    /// edit. Restoring the roster is a no-op when the two halves match, so
    /// callers may pass them unconditionally.
    pub fn with_rosters(
        mut self,
        before: Vec<crate::process::TrackLaneRoster>,
        after: Vec<crate::process::TrackLaneRoster>,
    ) -> Self {
        self.rosters = (before != after).then_some(TrackLaneRosterPatch { before, after });
        self
    }

    fn state_bytes(state: &crate::sequencer::ProjectScenes) -> usize {
            state.track_pools.iter().map(|pool| {
                pool.patterns.capacity()
                    * std::mem::size_of::<(
                        crate::sequencer::PatternId,
                        crate::sequencer::TrackPatternData,
                    )>()
            }).sum::<usize>()
                + state.scenes.capacity() * std::mem::size_of::<crate::sequencer::Scene>()
                + state.track_overrides.capacity()
                    * std::mem::size_of::<Option<crate::sequencer::PatternId>>()
    }

    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + Self::state_bytes(&self.before)
            + Self::state_bytes(&self.after)
            + self.rosters.as_ref().map_or(0, TrackLaneRosterPatch::retained_bytes)
    }
}

/// Whole-object memento of the committed arrangement
/// (docs/arrangement-lane-model-spec.md 8), modeled on `SceneStructurePatch`.
/// `None` means "no arrangement committed". The patch restores the exact
/// prior arrangement, including `next_clip_id`, so clip identity survives
/// undo (invariant H5) and each arrangement primitive commits exactly one
/// entry (H10). The compiled song is *not* stored: restoring the arrangement
/// recompiles it (spec 7), so the two can never be restored out of step.
#[derive(Clone, Debug)]
pub struct ArrangementStructurePatch {
    pub before: Option<crate::sequencer::ProjectArrangement>,
    pub after: Option<crate::sequencer::ProjectArrangement>,
}

impl ArrangementStructurePatch {
    fn state_bytes(state: &Option<crate::sequencer::ProjectArrangement>) -> usize {
        state
            .as_ref()
            .map(|arrangement| {
                arrangement.scene_lane.capacity()
                    * std::mem::size_of::<crate::sequencer::SceneEvent>()
                    + arrangement.track_lanes.capacity()
                        * std::mem::size_of::<Vec<crate::sequencer::ArrClip>>()
                    + arrangement
                        .track_lanes
                        .iter()
                        .map(|lane| {
                            lane.capacity() * std::mem::size_of::<crate::sequencer::ArrClip>()
                        })
                        .sum::<usize>()
                    + (arrangement.automation.iter())
                        .flat_map(|lane| &lane.spans)
                        .map(|span| {
                            std::mem::size_of::<crate::sequencer::AutomationSpan>()
                                + span.points.capacity()
                                    * std::mem::size_of::<crate::sequencer::ScenePushPoint>()
                        })
                        .sum::<usize>()
            })
            .unwrap_or(0)
    }

    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + Self::state_bytes(&self.before)
            + Self::state_bytes(&self.after)
    }
}

#[derive(Clone, Debug)]
pub struct MidiFxInstanceState {
    pub id: MidiFxInstanceId,
    pub name: String,
    pub descriptor: crate::effects::EffectDescriptor,
}

#[derive(Clone, Debug)]
pub struct MidiFxChainState {
    pub instances: Vec<MidiFxInstanceState>,
    pub pattern_slots: Vec<EffectPatternSlots>,
    pub macro_mappings: TrackMidiFxMacroMappings,
    pub process_chains: Vec<(PatternId, crate::process::TrackProcessChain)>,
}

#[derive(Clone, Debug)]
pub struct MidiFxChainPatch {
    pub track: TrackId,
    pub before: MidiFxChainState,
    pub after: MidiFxChainState,
}

impl MidiFxChainPatch {
    pub fn retained_bytes(&self) -> usize {
        fn state_bytes(state: &MidiFxChainState) -> usize {
            state.instances.capacity() * std::mem::size_of::<MidiFxInstanceState>()
                + state.instances.iter().map(|instance| instance.name.capacity()).sum::<usize>()
                + state.pattern_slots.iter().map(|pattern| {
                    pattern.values.capacity() * std::mem::size_of::<EffectSlotValuesSnapshot>()
                        + pattern.values.iter().map(EffectSlotValuesSnapshot::retained_bytes).sum::<usize>()
                }).sum::<usize>()
                + state.process_chains.capacity()
                    * std::mem::size_of::<(PatternId, crate::process::TrackProcessChain)>()
        }
        std::mem::size_of::<Self>() + state_bytes(&self.before) + state_bytes(&self.after)
    }
}

#[derive(Clone, Debug)]
pub struct EffectInstanceState {
    pub id: EffectInstanceId,
    pub source: super::fx_chain::RetainedEffectSource,
    pub descriptor: crate::effects::EffectDescriptor,
}

#[derive(Clone, Debug)]
pub struct EffectPatternSlots {
    pub pattern: PatternId,
    pub values: Vec<EffectSlotValuesSnapshot>,
}

#[derive(Clone, Debug)]
pub struct EffectChainState {
    pub instances: Vec<EffectInstanceState>,
    pub pattern_slots: Vec<EffectPatternSlots>,
    pub macro_mappings: TrackEffectMacroMappings,
    pub bindings: crate::sequencer::TrackEffectBindingStateSnapshot,
}

#[derive(Clone, Debug)]
pub struct EffectChainPatch {
    pub track: TrackId,
    pub before: EffectChainState,
    pub after: EffectChainState,
}

#[derive(Clone, Debug)]
pub struct BusEffectChainState {
    pub instances: Vec<EffectInstanceState>,
    pub live: crate::sequencer::BusPatternSnapshot,
    pub live_values: Vec<EffectSlotValuesSnapshot>,
    pub scenes: Vec<crate::sequencer::BusPatternSnapshot>,
    pub macro_mappings: crate::macro_engine::TrackEffectMacroMappings,
}

#[derive(Clone, Debug)]
pub struct BusEffectChainPatch {
    pub bus: BusId,
    pub before: BusEffectChainState,
    pub after: BusEffectChainState,
}

impl BusEffectChainPatch {
    fn state_bytes(state: &BusEffectChainState) -> usize {
            let source_bytes = state.instances.iter().map(|instance| match &instance.source {
                super::fx_chain::RetainedEffectSource::NativeBuiltin { name } => name.capacity(),
                super::fx_chain::RetainedEffectSource::Compiled { name, source, asset_base, .. } => {
                    name.capacity()
                        + source.capacity()
                        + asset_base.as_ref().map(|path| path.as_os_str().len()).unwrap_or(0)
                }
            }).sum::<usize>();
            source_bytes
                + state.instances.capacity() * std::mem::size_of::<EffectInstanceState>()
                + state.live_values.iter().map(EffectSlotValuesSnapshot::retained_bytes).sum::<usize>()
                + state.scenes.capacity()
                    * std::mem::size_of::<crate::sequencer::BusPatternSnapshot>()
    }

    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + Self::state_bytes(&self.before)
            + Self::state_bytes(&self.after)
    }
}

#[derive(Clone, Debug)]
pub struct BusEffectValuesPatch {
    pub bus: BusId,
    pub instance: EffectInstanceId,
    pub scene: SceneId,
    pub before: EffectSlotValuesSnapshot,
    pub after: EffectSlotValuesSnapshot,
}

impl BusEffectValuesPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.before.retained_bytes()
            + self.after.retained_bytes()
    }
}

#[derive(Clone, Debug)]
pub struct RackEffectChainState {
    pub instances: Vec<EffectInstanceState>,
    pub patterns: crate::sequencer::RackSlotPatternStateSnapshot,
    pub macros: crate::sequencer::RackMacroPatternStateSnapshot,
}

#[derive(Clone, Debug)]
pub struct RackEffectChainPatch {
    pub track: TrackId,
    pub rack_slot: RackSlotId,
    pub before: RackEffectChainState,
    pub after: RackEffectChainState,
}

impl RackEffectChainPatch {
    fn state_bytes(state: &RackEffectChainState) -> usize {
        let source_bytes = state.instances.iter().map(|instance| match &instance.source {
            super::fx_chain::RetainedEffectSource::NativeBuiltin { name } => name.capacity(),
            super::fx_chain::RetainedEffectSource::Compiled { name, source, asset_base, .. } => {
                name.capacity()
                    + source.capacity()
                    + asset_base.as_ref().map(|path| path.as_os_str().len()).unwrap_or(0)
            }
        }).sum::<usize>();
        source_bytes
            + state.instances.capacity() * std::mem::size_of::<EffectInstanceState>()
            + state.patterns.patterns.capacity()
                * std::mem::size_of::<(PatternId, crate::sequencer::RackSlotSnapshot)>()
            + state.macros.patterns.capacity()
                * std::mem::size_of::<(PatternId, Vec<crate::sequencer::RackMacro>)>()
    }

    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + Self::state_bytes(&self.before)
            + Self::state_bytes(&self.after)
    }
}

impl EffectChainPatch {
    pub fn retained_bytes(&self) -> usize {
        fn state_bytes(state: &EffectChainState) -> usize {
            let source_bytes = state.instances.iter().map(|instance| match &instance.source {
                super::fx_chain::RetainedEffectSource::NativeBuiltin { name } => name.capacity(),
                super::fx_chain::RetainedEffectSource::Compiled { name, source, asset_base, .. } => {
                    name.capacity()
                        + source.capacity()
                        + asset_base.as_ref().map(|path| path.as_os_str().len()).unwrap_or(0)
                }
            }).sum::<usize>();
            source_bytes
                + state.instances.capacity() * std::mem::size_of::<EffectInstanceState>()
                + state.pattern_slots.iter().map(|pattern| {
                    pattern.values.capacity() * std::mem::size_of::<EffectSlotValuesSnapshot>()
                        + pattern.values.iter().map(EffectSlotValuesSnapshot::retained_bytes).sum::<usize>()
                }).sum::<usize>()
                + state.bindings.process_chains.capacity()
                    * std::mem::size_of::<(PatternId, crate::process::TrackProcessChain)>()
                + state.bindings.project_process_lane_overrides.capacity()
                    * std::mem::size_of::<(PatternId, crate::process::ProjectLaneOverrides)>()
        }
        std::mem::size_of::<Self>() + state_bytes(&self.before) + state_bytes(&self.after)
    }
}

#[derive(Clone, Debug)]
pub enum RackSlotStructureEdit {
    Add {
        after: RackSlotPatternStateSnapshot,
    },
    ReplaceSource {
        before: RackSlotPatternStateSnapshot,
        after: RackSlotPatternStateSnapshot,
    },
}

#[derive(Clone, Debug)]
pub struct RackSlotStructurePatch {
    pub track: TrackId,
    pub slot: RackSlotId,
    pub slot_index: usize,
    pub edit: RackSlotStructureEdit,
}

impl RackSlotStructurePatch {
    pub fn retained_bytes(&self) -> usize {
        let snapshots = match &self.edit {
            RackSlotStructureEdit::Add { after } => after.patterns.len() + 1,
            RackSlotStructureEdit::ReplaceSource { before, after } => {
                before.patterns.len() + after.patterns.len() + 2
            }
        };
        std::mem::size_of::<Self>()
            + snapshots * std::mem::size_of::<crate::sequencer::RackSlotSnapshot>()
    }
}

#[derive(Clone, Debug)]
pub enum TrackInstrumentSource {
    Empty,
    Custom { engine_id: usize },
    Sampler {
        buffer_id: i32,
        sample_rate: u32,
        path: Option<PathBuf>,
    },
    Rack {
        slots: Vec<RackContainerSlotState>,
    },
    Modulator,
    /// An audio track: no device; its regions are arrangement content.
    Audio,
}

#[derive(Clone, Debug)]
pub struct RackContainerSlotState {
    pub id: RackSlotId,
    pub effects: RackEffectChainState,
}

#[derive(Clone, Debug)]
pub struct TrackInstrumentState {
    pub source: TrackInstrumentSource,
    pub display_name: String,
    pub display_name_user_authored: bool,
    pub patterns: TrackInstrumentPatternStateSnapshot,
    pub macro_mappings: TrackInstrumentMacroMappings,
    /// Every scene's `slot_enable` entry for the track (docs/rig-spec.md
    /// §3.2): which rack slots each scene plays is part of the container, so
    /// one undo of a bank-scoped swap restores the devices and who plays
    /// them together (eseq-ka5t.9).
    pub scene_slot_enable: Vec<(crate::sequencer::SceneId, crate::sequencer::SlotEnable)>,
}

#[derive(Clone, Debug)]
pub struct InstrumentBindingPatch {
    pub track: TrackId,
    pub before: TrackInstrumentState,
    pub after: TrackInstrumentState,
}

#[derive(Clone, Debug)]
pub struct TrackCreationPatch {
    pub track: TrackId,
    pub state: TrackInstrumentState,
    pub color: Option<crate::track_color::TrackColor>,
    pub collapsed: bool,
    pub group: Option<(u64, u64)>,
    /// Rack pad this track was created to back, when the group is a drum rack.
    pub rack_pad: Option<i32>,
}

impl TrackCreationPatch {
    pub fn retained_bytes(&self) -> usize {
        let source_bytes = match &self.state.source {
            TrackInstrumentSource::Empty | TrackInstrumentSource::Custom { .. } | TrackInstrumentSource::Modulator | TrackInstrumentSource::Audio => 0,
            TrackInstrumentSource::Sampler { path, .. } => path
                .as_ref()
                .map(|path| path.as_os_str().len())
                .unwrap_or(0),
            TrackInstrumentSource::Rack { slots } => slots.iter()
                .map(|slot| RackEffectChainPatch::state_bytes(&slot.effects))
                .sum(),
        };
        std::mem::size_of::<Self>()
            + source_bytes
            + self.state.display_name.capacity()
            + self.state.patterns.patterns.capacity()
                * std::mem::size_of::<(
                    PatternId,
                    crate::sequencer::TrackInstrumentPatternState,
                )>()
    }
}

#[derive(Clone, Debug)]
pub struct TrackDeletionPatch {
    pub track: TrackId,
    pub index: usize,
    pub instrument: TrackInstrumentState,
    pub effects: EffectChainState,
    pub midi_fx: MidiFxChainState,
    pub patterns: crate::sequencer::TrackPatternLaneState,
    pub color: Option<crate::track_color::TrackColor>,
    pub collapsed: bool,
    pub rack_selected_slot: usize,
    pub record_armed: bool,
    pub groups: Vec<crate::project::ProjectTrackGroup>,
    pub macro_mappings: crate::macro_engine::TrackTopologyMacroMappings,
    /// The track's audio regions (docs/audio-tracks-spec.md): arrangement
    /// content that the topology remap drops with the lane.
    pub audio_lane: Vec<crate::sequencer::AudioRegion>,
    /// Instance-document slots whose track routes the delete shifted, with
    /// their old values (a jaki's rows; kind `:routes`).
    pub instance_slots: Vec<crate::sequencer::InstanceSlotChange>,
}

impl TrackDeletionPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.instance_slots.iter().map(|change| change.retained_bytes()).sum::<usize>()
            + self.instrument.display_name.capacity()
            + self.patterns.pool.patterns.capacity()
                * std::mem::size_of::<(PatternId, crate::sequencer::TrackPatternData)>()
            + self.effects.instances.capacity() * std::mem::size_of::<EffectInstanceState>()
            + self.midi_fx.instances.capacity() * std::mem::size_of::<MidiFxInstanceState>()
    }
}

impl InstrumentBindingPatch {
    pub fn retained_bytes(&self) -> usize {
        fn state_bytes(state: &TrackInstrumentState) -> usize {
            let source_bytes = match &state.source {
                TrackInstrumentSource::Empty | TrackInstrumentSource::Custom { .. } | TrackInstrumentSource::Modulator | TrackInstrumentSource::Audio => 0,
                TrackInstrumentSource::Sampler { path, .. } => path
                    .as_ref()
                    .map(|path| path.as_os_str().len())
                    .unwrap_or(0),
                TrackInstrumentSource::Rack { slots } => slots.iter()
                    .map(|slot| RackEffectChainPatch::state_bytes(&slot.effects))
                    .sum(),
            };
            source_bytes
                + state.display_name.capacity()
                + state.patterns.patterns.capacity()
                    * std::mem::size_of::<(
                        PatternId,
                        crate::sequencer::TrackInstrumentPatternState,
                    )>()
                + state.patterns.neural_overrides.capacity()
                    * std::mem::size_of::<crate::sequencer::NeuralInstrumentOverrideState>()
                + state.macro_mappings.mappings.capacity()
                    * std::mem::size_of::<(
                        crate::macro_engine::MacroId,
                        Vec<(usize, crate::macro_engine::MacroMapping)>,
                    )>()
        }
        std::mem::size_of::<Self>() + state_bytes(&self.before) + state_bytes(&self.after)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeviceId {
    TrackInstrument(TrackId),
    AudioEffect(EffectInstanceId),
    MidiEffect(MidiFxInstanceId),
    RackSlot(RackSlotId),
    RackInstrument(RackSlotId),
}

#[derive(Clone, Debug)]
pub enum DeviceValueSnapshot {
    Instrument(InstrumentDeviceValuesSnapshot),
    Slot(EffectSlotValuesSnapshot),
    RackSlot(RackSlotValuesSnapshot),
}

impl DeviceValueSnapshot {
    pub fn bit_exact_eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Instrument(left), Self::Instrument(right)) => left.bit_exact_eq(right),
            (Self::Slot(left), Self::Slot(right)) => left.bit_exact_eq(right),
            (Self::RackSlot(left), Self::RackSlot(right)) => left.bit_exact_eq(right),
            _ => false,
        }
    }

    /// `base` with the components an edit of the same device moved from
    /// `from` to `to` (eseq-0l17.72): how an open drag's entry absorbs an
    /// edit landing beside it. `None` when the snapshots are of different
    /// kinds or the edit moved a component the drag moved too.
    pub fn rebase_edit(base: &Self, from: &Self, to: &Self) -> Option<Self> {
        Some(match (base, from, to) {
            (Self::Instrument(base), Self::Instrument(from), Self::Instrument(to)) => {
                Self::Instrument(InstrumentDeviceValuesSnapshot::rebase_edit(base, from, to)?)
            }
            (Self::Slot(base), Self::Slot(from), Self::Slot(to)) => {
                Self::Slot(EffectSlotValuesSnapshot::rebase_edit(base, from, to)?)
            }
            (Self::RackSlot(base), Self::RackSlot(from), Self::RackSlot(to)) => {
                Self::RackSlot(RackSlotValuesSnapshot::rebase_edit(base, from, to)?)
            }
            _ => return None,
        })
    }

    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + match self {
                Self::Instrument(snapshot) => snapshot.retained_bytes(),
                Self::Slot(snapshot) => snapshot.retained_bytes(),
                Self::RackSlot(snapshot) => snapshot.retained_bytes(),
            }
    }
}

#[derive(Clone, Debug)]
pub struct DeviceValuesPatch {
    pub target: DeviceId,
    pub pattern: PatternId,
    pub before: DeviceValueSnapshot,
    pub after: DeviceValueSnapshot,
}

impl DeviceValuesPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.before.retained_bytes()
            + self.after.retained_bytes()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BusMixerSnapshot {
    pub volume_bits: u32,
    pub mute: bool,
    pub solo: bool,
}

#[derive(Clone, Debug)]
pub struct BusMixerPatch {
    pub target: BusId,
    pub before: BusMixerSnapshot,
    pub after: BusMixerSnapshot,
}

impl BusMixerPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

#[derive(Clone, Debug)]
pub struct TrackParamsBatchPatch {
    pub tracks: Vec<TrackParamsPatch>,
}

impl TrackParamsBatchPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.tracks.capacity() * std::mem::size_of::<TrackParamsPatch>()
            + self
                .tracks
                .iter()
                .map(|patch| {
                    patch
                        .retained_bytes()
                        .saturating_sub(std::mem::size_of::<TrackParamsPatch>())
                })
                .sum::<usize>()
    }
}

#[derive(Clone, Debug)]
pub struct TrackParamsPatch {
    pub target: TrackPatternId,
    pub before: TrackParamsSnapshot,
    pub after: TrackParamsSnapshot,
    pub instrument_base_note_offset_before: u32,
    pub instrument_base_note_offset_after: u32,
}

impl TrackParamsPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + track_params_heap_bytes(&self.before)
            + track_params_heap_bytes(&self.after)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransportAuthoringSnapshot {
    pub bpm: u32,
    pub master_volume_bits: u32,
    pub reverb_size_bits: u32,
    pub reverb_brightness_bits: u32,
    pub reverb_replace_bits: u32,
}

/// One pattern's per-bar transpose (Cirklon P3 bar XPOSE). Pattern-targeted
/// like a step-cell patch, so a scene switch between the edit and the undo
/// cannot redirect replay into whatever pattern is loaded now.
#[derive(Clone, Debug)]
pub struct BarTransposePatch {
    pub target: TrackPatternId,
    pub bar: usize,
    pub before: f32,
    pub after: f32,
}

impl BarTransposePatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

#[derive(Clone, Debug)]
pub struct TransportParamsPatch {
    pub before: TransportAuthoringSnapshot,
    pub after: TransportAuthoringSnapshot,
}

impl TransportParamsPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
    }
}

#[derive(Clone, Debug)]
pub struct PatternGeometryPatch {
    pub target: TrackPatternId,
    pub num_steps_before: usize,
    pub num_steps_after: usize,
    /// The loop start around the edit (clip-edit-target spec §5.2): the
    /// loop window is `[loop_start, num_steps)`.
    pub loop_before: (usize, usize),
    pub loop_after: (usize, usize),
    pub cells: StepCellsPatch,
}

impl PatternGeometryPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.cells.retained_bytes()
    }
}

#[derive(Clone, Debug)]
pub struct StepCellsPatch {
    pub target: TrackPatternId,
    pub cells: Vec<StepCellDelta>,
    pub variant_registry_before: PlockVariantRegistry,
    pub variant_registry_after: PlockVariantRegistry,
}

#[derive(Clone, Debug)]
pub struct StepCellDelta {
    pub step: usize,
    pub before: StepCellSnapshot,
    pub after: StepCellSnapshot,
}

impl StepCellsPatch {
    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + self
                .cells
                .iter()
                .map(|cell| {
                    std::mem::size_of::<StepCellDelta>()
                        + step_snapshot_heap_bytes(&cell.before)
                        + step_snapshot_heap_bytes(&cell.after)
                })
                .sum::<usize>()
            + registry_heap_bytes(&self.variant_registry_before)
            + registry_heap_bytes(&self.variant_registry_after)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MergeKey(String);

impl MergeKey {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GestureId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveGesture {
    pub id: GestureId,
    pub merge_key: MergeKey,
}

#[derive(Clone)]
struct PendingGesture<P> {
    label: String,
    merge_key: MergeKey,
    patch: P,
    retained_bytes: usize,
}

/// An active gesture set aside by [`UndoManager::suspend_gesture`], with its
/// staged entry, until [`UndoManager::resume_gesture`] puts it back.
pub struct SuspendedGesture<P> {
    gesture: ActiveGesture,
    updated_at: Option<Instant>,
    pending: Option<PendingGesture<P>>,
}

impl<P> SuspendedGesture<P> {
    /// The suspended gesture's merge key.
    pub fn merge_key(&self) -> &MergeKey {
        &self.gesture.merge_key
    }

    /// The suspended gesture's staged entry, if it staged one.
    pub fn pending_patch(&self) -> Option<&P> {
        self.pending.as_ref().map(|pending| &pending.patch)
    }

    /// Replace the staged entry's patch (and its retained bytes).
    pub fn replace_pending_patch(&mut self, patch: P, retained_bytes: usize) {
        if let Some(pending) = self.pending.as_mut() {
            pending.patch = patch;
            pending.retained_bytes = retained_bytes;
        }
    }

    /// Take the staged entry (label, merge key, patch, retained bytes): the
    /// gesture resumes with nothing staged, so its next edit stages afresh.
    pub fn take_pending(&mut self) -> Option<(String, MergeKey, P, usize)> {
        self.pending.take().map(|pending| {
            (
                pending.label,
                pending.merge_key,
                pending.patch,
                pending.retained_bytes,
            )
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryBudget {
    pub max_entries: usize,
    pub max_bytes: usize,
}

impl Default for HistoryBudget {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_HISTORY_ENTRY_LIMIT,
            max_bytes: DEFAULT_HISTORY_BYTE_LIMIT,
        }
    }
}

#[derive(Clone, Debug)]
pub struct HistoryEntry<P> {
    pub revision_before: u64,
    pub revision_after: u64,
    pub label: String,
    pub merge_key: Option<MergeKey>,
    pub patch: P,
    pub retained_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryMove {
    pub label: String,
    pub revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryReplay<E> {
    Unavailable,
    Applied(HistoryMove),
    Failed(E),
}

/// A history position a save captured; see [`UndoManager::save_mark`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SaveMark {
    generation: u64,
    revision: u64,
}

/// Session-local linear undo history.
///
/// Patch replay is supplied by the edit executor. An entry changes stacks only
/// after that replay succeeds, which makes a failed undo or redo non-destructive.
#[derive(Clone)]
pub struct UndoManager<P> {
    undo: VecDeque<HistoryEntry<P>>,
    redo: Vec<HistoryEntry<P>>,
    current_revision: u64,
    next_revision: u64,
    saved_revision: Option<u64>,
    /// Bumped by [`Self::reset`]: revisions restart at zero there, so a
    /// [`SaveMark`] taken before it must not mark the new history saved.
    generation: u64,
    retained_bytes: usize,
    budget: HistoryBudget,
    active_gesture: Option<ActiveGesture>,
    active_gesture_updated_at: Option<Instant>,
    pending_gesture: Option<PendingGesture<P>>,
    newest_entry_exceeds_byte_budget: bool,
    /// Open [`Self::hold_budget`] calls. While any is open nothing is
    /// evicted, so a transaction's `undo_len` checkpoint stays a valid index.
    budget_holds: u32,
}

impl<P> Default for UndoManager<P> {
    fn default() -> Self {
        Self::new(HistoryBudget::default())
    }
}

impl<P> UndoManager<P> {
    pub fn new(budget: HistoryBudget) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            current_revision: 0,
            next_revision: 1,
            saved_revision: None,
            generation: 0,
            retained_bytes: 0,
            budget,
            active_gesture: None,
            active_gesture_updated_at: None,
            pending_gesture: None,
            newest_entry_exceeds_byte_budget: false,
            budget_holds: 0,
        }
    }

    /// Suspends budget eviction until the matching [`Self::release_budget`].
    /// A transaction that commits several entries and squashes them into one
    /// measures itself by `undo_len`; evicting the oldest entries under it
    /// (its own patches can exceed the byte budget) would make that count
    /// lie and drop part of the transaction's undo.
    pub fn hold_budget(&mut self) {
        self.budget_holds += 1;
    }

    /// Closes a [`Self::hold_budget`]; the last one enforces the budget,
    /// keeping the newest entry (the squashed transaction) even if oversized.
    pub fn release_budget(&mut self) {
        debug_assert!(self.budget_holds > 0, "release_budget without hold_budget");
        self.budget_holds = self.budget_holds.saturating_sub(1);
        if self.budget_holds == 0 {
            let newest = self.undo.back().map(|entry| entry.revision_after);
            self.enforce_budget(newest);
        }
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    /// Rename the newest undo entry (a one-entry composite edit keeps the
    /// label its caller names, e.g. controlled import's "Import from X").
    pub fn relabel_last(&mut self, label: impl Into<String>) {
        if let Some(entry) = self.undo.back_mut() {
            entry.label = label.into();
        }
    }

    pub fn next_undo_patch(&self) -> Option<&P> {
        self.undo.back().map(|entry| &entry.patch)
    }

    pub fn next_redo_patch(&self) -> Option<&P> {
        self.redo.last().map(|entry| &entry.patch)
    }

    pub fn recent_undo_patches(&self, count: usize) -> Option<Vec<&P>> {
        if count == 0 || count > self.undo.len() {
            return None;
        }
        Some(self.undo.iter().skip(self.undo.len() - count).map(|entry| &entry.patch).collect())
    }

    pub fn squash_recent(
        &mut self,
        count: usize,
        label: impl Into<String>,
        patch: P,
        retained_bytes: usize,
    ) -> Option<HistoryMove> {
        if count < 2 || count > self.undo.len() {
            return None;
        }
        let first = self.undo.len() - count;
        let revision_before = self.undo.get(first)?.revision_before;
        let revision_after = self.undo.back()?.revision_after;
        let removed_bytes = self.undo.iter().skip(first)
            .map(|entry| entry.retained_bytes).sum::<usize>();
        if self.saved_revision.is_some_and(|revision| {
            revision != revision_before
                && revision != revision_after
                && self.undo.iter().skip(first).any(|entry| entry.revision_after == revision)
        }) {
            self.saved_revision = None;
        }
        self.undo.truncate(first);
        self.retained_bytes = self.retained_bytes.saturating_sub(removed_bytes);
        let label = label.into();
        self.undo.push_back(HistoryEntry {
            revision_before,
            revision_after,
            label: label.clone(),
            merge_key: None,
            patch,
            retained_bytes,
        });
        self.retained_bytes = self.retained_bytes.saturating_add(retained_bytes);
        self.enforce_budget(Some(revision_after));
        Some(HistoryMove { label, revision: revision_after })
    }

    pub fn current_revision(&self) -> u64 {
        self.current_revision
    }

    pub fn saved_revision(&self) -> Option<u64> {
        self.saved_revision
    }

    pub fn retained_bytes(&self) -> usize {
        self.retained_bytes
    }

    pub fn active_gesture(&self) -> Option<&ActiveGesture> {
        self.active_gesture.as_ref()
    }

    pub fn newest_entry_exceeds_byte_budget(&self) -> bool {
        self.newest_entry_exceeds_byte_budget
    }

    pub fn mark_saved(&mut self) {
        self.saved_revision = Some(self.current_revision);
    }

    /// The revision a save captured, for [`Self::mark_saved_at`] once that
    /// save lands on disk (a background save finishes after later edits).
    pub fn save_mark(&self) -> SaveMark {
        SaveMark {
            generation: self.generation,
            revision: self.current_revision,
        }
    }

    /// Mark the revision `mark` captured as the saved one. Returns false, and
    /// marks nothing, when the history was reset (a project load or new
    /// project) since: the mark belongs to a project no longer open.
    pub fn mark_saved_at(&mut self, mark: SaveMark) -> bool {
        let current = self.is_same_project(mark);
        if current {
            self.saved_revision = Some(mark.revision);
        }
        current
    }

    /// Whether `mark` was taken in this project (no reset since).
    pub fn is_same_project(&self, mark: SaveMark) -> bool {
        mark.generation == self.generation
    }

    /// Whether the history sits exactly where `mark` was taken, with no
    /// gesture still settling.
    pub fn is_at(&self, mark: SaveMark) -> bool {
        self.pending_gesture.is_none() && mark == self.save_mark()
    }

    pub fn is_at_saved_revision(&self) -> bool {
        self.pending_gesture.is_none() && self.saved_revision == Some(self.current_revision)
    }

    pub fn begin_gesture(&mut self, gesture: ActiveGesture) -> Result<(), ActiveGesture> {
        if self.active_gesture.is_some() {
            return Err(gesture);
        }
        self.active_gesture = Some(gesture);
        self.active_gesture_updated_at = Some(Instant::now());
        Ok(())
    }

    /// Keep an active gesture alive without staging a patch: sources that
    /// apply their edits directly (process lane drags) call this per event so
    /// the idle fallback does not close the gesture mid-drag.
    pub fn touch_active_gesture(&mut self) {
        if self.active_gesture.is_some() {
            self.active_gesture_updated_at = Some(Instant::now());
        }
    }

    /// Set the active gesture (and its staged entry) aside, so another edit
    /// can commit an entry of its own without finishing or joining it.
    pub fn suspend_gesture(&mut self) -> Option<SuspendedGesture<P>> {
        let gesture = self.active_gesture.take()?;
        Some(SuspendedGesture {
            gesture,
            updated_at: self.active_gesture_updated_at.take(),
            pending: self.pending_gesture.take(),
        })
    }

    /// Make a suspended gesture active again. Any gesture begun meanwhile
    /// is finished first.
    pub fn resume_gesture(&mut self, suspended: SuspendedGesture<P>) {
        self.finish_active_gesture();
        self.active_gesture = Some(suspended.gesture);
        self.active_gesture_updated_at = suspended.updated_at;
        self.pending_gesture = suspended.pending;
    }

    /// The index of the oldest undo entry committed since `revision` was
    /// current (its `revision_before`), if one is still held.
    pub fn undo_index_since(&self, revision: u64) -> Option<usize> {
        self.undo
            .iter()
            .position(|entry| entry.revision_before == revision)
    }

    pub fn undo_patch_at(&self, index: usize) -> Option<&P> {
        self.undo.get(index).map(|entry| &entry.patch)
    }

    /// Replace the patch of undo entry `index` (and its retained bytes).
    pub fn replace_undo_patch(&mut self, index: usize, patch: P, retained_bytes: usize) {
        let Some(entry) = self.undo.get_mut(index) else {
            return;
        };
        self.retained_bytes = self
            .retained_bytes
            .saturating_sub(entry.retained_bytes)
            .saturating_add(retained_bytes);
        entry.patch = patch;
        entry.retained_bytes = retained_bytes;
        self.enforce_budget(Some(self.current_revision));
    }

    /// Insert an entry just below undo entry `index`: it takes that entry's
    /// `revision_before` and a fresh revision becomes the boundary between
    /// them, so undoing walks back through the inserted entry after it.
    pub fn insert_undo_entry_before(
        &mut self,
        index: usize,
        label: impl Into<String>,
        merge_key: Option<MergeKey>,
        patch: P,
        retained_bytes: usize,
    ) -> bool {
        if index >= self.undo.len() {
            return false;
        }
        let between = self.take_revision();
        let entry = &mut self.undo[index];
        let revision_before = std::mem::replace(&mut entry.revision_before, between);
        self.undo.insert(
            index,
            HistoryEntry {
                revision_before,
                revision_after: between,
                label: label.into(),
                merge_key,
                patch,
                retained_bytes,
            },
        );
        self.retained_bytes = self.retained_bytes.saturating_add(retained_bytes);
        self.enforce_budget(Some(self.current_revision));
        true
    }

    pub fn finish_gesture(&mut self, id: GestureId) -> Option<ActiveGesture> {
        if self.active_gesture.as_ref().map(|gesture| gesture.id) != Some(id) {
            return None;
        }
        self.finish_active_gesture()
    }

    pub fn finish_active_gesture(&mut self) -> Option<ActiveGesture> {
        self.active_gesture_updated_at = None;
        let gesture = self.active_gesture.take();
        if let Some(pending) = self.pending_gesture.take() {
            self.commit(
                pending.label,
                Some(pending.merge_key),
                pending.patch,
                pending.retained_bytes,
            );
        }
        gesture
    }

    pub fn finish_active_gesture_if_idle(&mut self, idle_for: Duration) -> Option<ActiveGesture> {
        if !self.active_gesture_is_idle(idle_for) {
            return None;
        }
        self.finish_active_gesture()
    }

    pub fn active_gesture_is_idle(&self, idle_for: Duration) -> bool {
        self.active_gesture_updated_at
            .is_some_and(|updated| updated.elapsed() >= idle_for)
    }

    pub fn active_gesture_patch(&self, merge_key: &MergeKey) -> Option<&P> {
        if self.active_gesture.as_ref().map(|gesture| &gesture.merge_key) != Some(merge_key) {
            return None;
        }
        self.pending_gesture
            .as_ref()
            .filter(|pending| &pending.merge_key == merge_key)
            .map(|pending| &pending.patch)
    }

    pub fn stage_active_gesture(
        &mut self,
        label: impl Into<String>,
        merge_key: &MergeKey,
        patch: P,
        retained_bytes: usize,
    ) -> Option<HistoryMove> {
        if self.active_gesture.as_ref().map(|gesture| &gesture.merge_key) != Some(merge_key) {
            return None;
        }
        let label = label.into();
        self.pending_gesture = Some(PendingGesture {
            label: label.clone(),
            merge_key: merge_key.clone(),
            patch,
            retained_bytes,
        });
        self.active_gesture_updated_at = Some(Instant::now());
        Some(HistoryMove {
            label,
            revision: self.current_revision,
        })
    }

    pub fn discard_active_gesture_entry(&mut self, merge_key: &MergeKey) -> bool {
        if self.active_gesture.as_ref().map(|gesture| &gesture.merge_key) != Some(merge_key)
            || self
                .pending_gesture
                .as_ref()
                .map(|pending| &pending.merge_key)
                != Some(merge_key)
        {
            return false;
        }
        self.pending_gesture = None;
        self.active_gesture = None;
        self.active_gesture_updated_at = None;
        true
    }

    pub fn commit(
        &mut self,
        label: impl Into<String>,
        merge_key: Option<MergeKey>,
        patch: P,
        retained_bytes: usize,
    ) -> HistoryMove {
        self.clear_redo();
        let revision_before = self.current_revision;
        let revision_after = self.take_revision();
        let label = label.into();
        self.undo.push_back(HistoryEntry {
            revision_before,
            revision_after,
            label: label.clone(),
            merge_key,
            patch,
            retained_bytes,
        });
        self.retained_bytes = self.retained_bytes.saturating_add(retained_bytes);
        self.current_revision = revision_after;
        self.enforce_budget(Some(revision_after));
        HistoryMove {
            label,
            revision: revision_after,
        }
    }

    pub fn undo<E>(
        &mut self,
        apply: impl FnOnce(&P) -> Result<(), E>,
    ) -> HistoryReplay<E> {
        let Some(entry) = self.undo.back() else {
            return HistoryReplay::Unavailable;
        };
        if let Err(error) = apply(&entry.patch) {
            return HistoryReplay::Failed(error);
        }
        let entry = self.undo.pop_back().expect("undo entry disappeared");
        self.current_revision = entry.revision_before;
        let result = HistoryMove {
            label: entry.label.clone(),
            revision: self.current_revision,
        };
        self.redo.push(entry);
        HistoryReplay::Applied(result)
    }

    pub fn redo<E>(
        &mut self,
        apply: impl FnOnce(&P) -> Result<(), E>,
    ) -> HistoryReplay<E> {
        let Some(entry) = self.redo.last() else {
            return HistoryReplay::Unavailable;
        };
        if let Err(error) = apply(&entry.patch) {
            return HistoryReplay::Failed(error);
        }
        let entry = self.redo.pop().expect("redo entry disappeared");
        self.current_revision = entry.revision_after;
        let result = HistoryMove {
            label: entry.label.clone(),
            revision: self.current_revision,
        };
        self.undo.push_back(entry);
        HistoryReplay::Applied(result)
    }

    /// Record a successful unsupported authoring mutation.
    pub fn barrier(&mut self) {
        self.clear_entries();
        self.active_gesture = None;
        self.active_gesture_updated_at = None;
        self.pending_gesture = None;
        self.current_revision = self.take_revision();
    }

    /// Reset history after a successful project replacement.
    pub fn reset(&mut self) {
        self.clear_entries();
        self.generation += 1;
        self.current_revision = 0;
        self.next_revision = 1;
        self.saved_revision = None;
        self.active_gesture = None;
        self.active_gesture_updated_at = None;
        self.pending_gesture = None;
    }

    fn take_revision(&mut self) -> u64 {
        let revision = self.next_revision;
        self.next_revision = self.next_revision.saturating_add(1);
        revision
    }

    fn clear_redo(&mut self) {
        for entry in self.redo.drain(..) {
            self.retained_bytes = self.retained_bytes.saturating_sub(entry.retained_bytes);
        }
    }

    fn clear_entries(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.retained_bytes = 0;
        self.newest_entry_exceeds_byte_budget = false;
    }

    fn enforce_budget(&mut self, protected_revision: Option<u64>) {
        if self.budget_holds > 0 {
            return;
        }
        self.newest_entry_exceeds_byte_budget = protected_revision
            .and_then(|revision| {
                self.undo
                    .back()
                    .filter(|entry| entry.revision_after == revision)
            })
            .is_some_and(|entry| entry.retained_bytes > self.budget.max_bytes);

        while self.undo.len() + self.redo.len() > self.budget.max_entries
            || self.retained_bytes > self.budget.max_bytes
        {
            // The oldest entry goes first: the undo stack's front while it
            // holds any (every redo entry was committed after it), by
            // position rather than revision number, since revisions need not
            // increase along the stack (`insert_undo_entry_before` gives the
            // inserted entry a fresh one).
            let remove_undo = match (self.undo.front(), self.redo.last()) {
                (Some(_), _) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            let candidate_revision = if remove_undo {
                self.undo.front().map(|entry| entry.revision_after)
            } else {
                self.redo.last().map(|entry| entry.revision_after)
            };
            if candidate_revision == protected_revision {
                break;
            }
            let entry = if remove_undo {
                self.undo.pop_front().expect("oldest undo entry disappeared")
            } else {
                self.redo.pop().expect("oldest redo entry disappeared")
            };
            self.retained_bytes = self.retained_bytes.saturating_sub(entry.retained_bytes);
        }
    }
}

pub fn bit_exact_f32_eq(left: f32, right: f32) -> bool {
    left.to_bits() == right.to_bits()
}

fn bit_exact_f32_slice_eq(left: &[f32], right: &[f32]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| bit_exact_f32_eq(*left, *right))
}

fn optional_f32_eq(left: Option<f32>, right: Option<f32>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => bit_exact_f32_eq(left, right),
        (None, None) => true,
        _ => false,
    }
}

fn slot_plocks_eq(left: &StepSlotPlocks, right: &StepSlotPlocks) -> bool {
    left.params.len() == right.params.len()
        && left
            .params
            .iter()
            .zip(&right.params)
            .all(|(left, right)| optional_f32_eq(*left, *right))
        && left.tensor_params.len() == right.tensor_params.len()
        && left
            .tensor_params
            .iter()
            .zip(&right.tensor_params)
            .all(|(left, right)| match (left, right) {
                (Some(left), Some(right)) => bit_exact_f32_slice_eq(left, right),
                (None, None) => true,
                _ => false,
            })
}

fn slot_plock_slice_eq(left: &[StepSlotPlocks], right: &[StepSlotPlocks]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| slot_plocks_eq(left, right))
}

pub fn step_snapshot_bit_exact_eq(
    left: &StepCellSnapshot,
    right: &StepCellSnapshot,
) -> bool {
    let crate::sequencer::StepSnapshot {
        active: left_active,
        neural_reset: left_neural_reset,
        params: left_params,
        chord: left_chord,
        chord_durations: left_chord_durations,
        chord_delays: left_chord_delays,
        // Identity, not content: a step whose notes only got other ids is
        // unchanged.
        chord_ids: _,
        timebase: left_timebase,
        swing: left_swing,
        swing_resolution: left_swing_resolution,
        track_send_plocks: left_track_send_plocks,
        sequencer_plocks: left_sequencer_plocks,
        midi_fx_plocks: left_midi_fx_plocks,
        effect_plocks: left_effect_plocks,
        instrument_plocks: left_instrument_plocks,
        rack_macro_plocks: left_rack_macro_plocks,
        rack_slot_param_plocks: left_rack_slot_param_plocks,
        rack_slot_instrument_plocks: left_rack_slot_instrument_plocks,
        rack_slot_effect_plocks: left_rack_slot_effect_plocks,
    } = left;
    let crate::sequencer::StepSnapshot {
        active: right_active,
        neural_reset: right_neural_reset,
        params: right_params,
        chord: right_chord,
        chord_durations: right_chord_durations,
        chord_delays: right_chord_delays,
        // Identity, not content: a step whose notes only got other ids is
        // unchanged.
        chord_ids: _,
        timebase: right_timebase,
        swing: right_swing,
        swing_resolution: right_swing_resolution,
        track_send_plocks: right_track_send_plocks,
        sequencer_plocks: right_sequencer_plocks,
        midi_fx_plocks: right_midi_fx_plocks,
        effect_plocks: right_effect_plocks,
        instrument_plocks: right_instrument_plocks,
        rack_macro_plocks: right_rack_macro_plocks,
        rack_slot_param_plocks: right_rack_slot_param_plocks,
        rack_slot_instrument_plocks: right_rack_slot_instrument_plocks,
        rack_slot_effect_plocks: right_rack_slot_effect_plocks,
    } = right;
    left_active == right_active
        && left_neural_reset == right_neural_reset
        && bit_exact_f32_slice_eq(left_params, right_params)
        && bit_exact_f32_slice_eq(left_chord, right_chord)
        && bit_exact_f32_slice_eq(left_chord_durations, right_chord_durations)
        && bit_exact_f32_slice_eq(left_chord_delays, right_chord_delays)
        && left_timebase == right_timebase
        && optional_f32_eq(*left_swing, *right_swing)
        && left_swing_resolution == right_swing_resolution
        && left_track_send_plocks.len() == right_track_send_plocks.len()
        && left_track_send_plocks.iter().zip(right_track_send_plocks).all(|(left, right)| {
            left.destination == right.destination && left.amount.to_bits() == right.amount.to_bits()
        })
        && slot_plock_slice_eq(left_sequencer_plocks, right_sequencer_plocks)
        && slot_plock_slice_eq(left_midi_fx_plocks, right_midi_fx_plocks)
        && slot_plock_slice_eq(left_effect_plocks, right_effect_plocks)
        && slot_plocks_eq(left_instrument_plocks, right_instrument_plocks)
        && left_rack_macro_plocks.len() == right_rack_macro_plocks.len()
        && left_rack_macro_plocks
            .iter()
            .zip(right_rack_macro_plocks)
            .all(|(left, right)| optional_f32_eq(*left, *right))
        && slot_plock_slice_eq(
            left_rack_slot_param_plocks,
            right_rack_slot_param_plocks,
        )
        && slot_plock_slice_eq(
            left_rack_slot_instrument_plocks,
            right_rack_slot_instrument_plocks,
        )
        && left_rack_slot_effect_plocks.len() == right_rack_slot_effect_plocks.len()
        && left_rack_slot_effect_plocks
            .iter()
            .zip(right_rack_slot_effect_plocks)
            .all(|(left, right)| slot_plock_slice_eq(left, right))
}

pub fn registry_bit_exact_eq(
    left: &PlockVariantRegistry,
    right: &PlockVariantRegistry,
) -> bool {
    left.previous_step_keys == right.previous_step_keys
        && left.entries.len() == right.entries.len()
        && left.entries.iter().zip(&right.entries).all(|(left, right)| {
            left.key == right.key
                && left.label == right.label
                && left.name == right.name
                && left.color_index == right.color_index
                && bit_exact_f32_slice_eq(&left.color, &right.color)
        })
}

fn slot_plocks_heap_bytes(plocks: &StepSlotPlocks) -> usize {
    plocks.params.capacity() * std::mem::size_of::<Option<f32>>()
        + plocks.tensor_params.capacity() * std::mem::size_of::<Option<Vec<f32>>>()
        + plocks
            .tensor_params
            .iter()
            .flatten()
            .map(|values| values.capacity() * std::mem::size_of::<f32>())
            .sum::<usize>()
}

fn track_params_heap_bytes(snapshot: &TrackParamsSnapshot) -> usize {
    let TrackParamsSnapshot {
        gate: _, attack_ms: _, release_ms: _, swing: _, swing_resolution: _, num_steps: _,
        loop_start: _, loop_end: _, volume: _, pan: _, mute: _, send: _, output: _, sends, polyphonic: _,
        max_polyphony: _, mono_trigger: _, voice_priority: _, timebase: _, accumulator_idx: _, script_accumulator_name,
        midi_fx_chain, midi_fx_position: _, accum_limit: _, accum_mode: _, fts_scale: _, tuning,
        mute_group: _, global_transpose: _, mod_roles: _,
    } = snapshot;
    sends.capacity() * std::mem::size_of::<crate::sequencer::TrackSendSnapshot>()
        + script_accumulator_name
            .as_ref()
            .map(String::capacity)
            .unwrap_or(0)
        + midi_fx_chain.capacity() * std::mem::size_of::<String>()
        + midi_fx_chain
            .iter()
            .map(String::capacity)
            .sum::<usize>()
        + tuning
            .custom
            .as_ref()
            .map(|custom| {
                custom.name.capacity() + custom.cents.capacity() * std::mem::size_of::<f32>()
            })
            .unwrap_or(0)
}

fn step_snapshot_heap_bytes(snapshot: &StepCellSnapshot) -> usize {
    let crate::sequencer::StepSnapshot {
        active: _, neural_reset: _, params: _, chord, chord_durations, chord_delays, chord_ids,
        timebase: _, swing: _, swing_resolution: _, track_send_plocks, sequencer_plocks, midi_fx_plocks,
        effect_plocks, instrument_plocks, rack_macro_plocks, rack_slot_param_plocks,
        rack_slot_instrument_plocks, rack_slot_effect_plocks,
    } = snapshot;
    let slot_slice_bytes = |slots: &Vec<StepSlotPlocks>| {
        slots.capacity() * std::mem::size_of::<StepSlotPlocks>()
            + slots.iter().map(slot_plocks_heap_bytes).sum::<usize>()
    };
    chord.capacity() * std::mem::size_of::<f32>()
        + chord_durations.capacity() * std::mem::size_of::<f32>()
        + chord_delays.capacity() * std::mem::size_of::<f32>()
        + chord_ids.capacity() * std::mem::size_of::<crate::sequencer::NoteId>()
        + track_send_plocks.capacity()
            * std::mem::size_of::<crate::sequencer::TrackSendSnapshot>()
        + slot_slice_bytes(sequencer_plocks)
        + slot_slice_bytes(midi_fx_plocks)
        + slot_slice_bytes(effect_plocks)
        + slot_plocks_heap_bytes(instrument_plocks)
        + rack_macro_plocks.capacity() * std::mem::size_of::<Option<f32>>()
        + slot_slice_bytes(rack_slot_param_plocks)
        + slot_slice_bytes(rack_slot_instrument_plocks)
        + rack_slot_effect_plocks.capacity()
            * std::mem::size_of::<Vec<StepSlotPlocks>>()
        + rack_slot_effect_plocks
            .iter()
            .map(|slots| slot_slice_bytes(slots))
            .sum::<usize>()
}

fn registry_heap_bytes(registry: &PlockVariantRegistry) -> usize {
    registry.entries.capacity()
        * std::mem::size_of::<crate::plock_variants::PlockVariantRegistryEntry>()
        + registry
            .entries
            .iter()
            .map(|entry| {
                entry.key.entries.capacity()
                    * std::mem::size_of::<crate::plock_variants::PlockVariantEntry>()
                    + entry.label.capacity()
                    + entry.name.as_ref().map(String::capacity).unwrap_or(0)
            })
            .sum::<usize>()
        + registry.previous_step_keys.capacity()
            * std::mem::size_of::<Option<crate::plock_variants::PlockVariantKey>>()
        + registry
            .previous_step_keys
            .iter()
            .flatten()
            .map(|key| {
                key.entries.capacity()
                    * std::mem::size_of::<crate::plock_variants::PlockVariantEntry>()
            })
            .sum::<usize>()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn manager(max_entries: usize, max_bytes: usize) -> UndoManager<i32> {
        UndoManager::new(HistoryBudget {
            max_entries,
            max_bytes,
        })
    }

    #[test]
    fn stack_transitions_preserve_failed_replay_and_clear_redo_on_new_edit() {
        let mut history = manager(8, 1024);
        history.commit("one", None, 1, 10);
        history.commit("two", None, 2, 20);

        assert_eq!(history.undo(|_| Err("rejected")), HistoryReplay::Failed("rejected"));
        assert_eq!((history.undo_len(), history.redo_len()), (2, 0));
        assert_eq!(history.current_revision(), 2);

        assert!(matches!(history.undo(|_| Ok::<_, ()>(())), HistoryReplay::Applied(_)));
        assert_eq!((history.undo_len(), history.redo_len()), (1, 1));
        assert_eq!(history.current_revision(), 1);

        history.commit("three", None, 3, 30);
        assert_eq!((history.undo_len(), history.redo_len()), (2, 0));
        assert_eq!(history.retained_bytes(), 40);
        assert_eq!(history.redo(|_| Ok::<_, ()>(())), HistoryReplay::Unavailable);
    }

    /// A background save marks the revision it captured once it lands: an
    /// edit made meanwhile stays unsaved, and a mark from before a project
    /// replacement (revisions restart at zero) is ignored.
    #[test]
    fn save_mark_lands_on_its_own_revision_and_generation() {
        let mut history = manager(8, 1024);
        history.commit("one", None, 1, 10);
        let mark = history.save_mark();
        history.commit("two", None, 2, 20);
        history.mark_saved_at(mark);
        assert!(!history.is_at_saved_revision());
        assert!(matches!(history.undo(|_| Ok::<_, ()>(())), HistoryReplay::Applied(_)));
        assert!(history.is_at_saved_revision());

        let stale = history.save_mark();
        history.reset();
        history.mark_saved_at(stale);
        assert_eq!(history.saved_revision(), None);
        history.mark_saved_at(history.save_mark());
        assert!(history.is_at_saved_revision());
    }

    /// eseq-0l17.72: an entry inserted below a newer one undoes after it
    /// and keeps the revision chain (the saved revision included) intact;
    /// replacing a patch moves the retained bytes.
    #[test]
    fn inserted_and_replaced_entries_keep_the_revision_chain() {
        let mut history = manager(8, 1024);
        history.commit("one", None, 1, 10);
        history.mark_saved();
        let since = history.current_revision();
        history.commit("beside", None, 3, 30);
        let index = history.undo_index_since(since).expect("the beside entry");
        assert_eq!(history.undo_patch_at(index), Some(&3));
        assert!(history.insert_undo_entry_before(index, "drag", None, 2, 20));
        history.replace_undo_patch(index + 1, 4, 40);
        assert_eq!(history.retained_bytes(), 70);
        let mut undone = Vec::new();
        while let HistoryReplay::Applied(_) = history.undo(|patch| {
            undone.push(*patch);
            Ok::<_, ()>(())
        }) {}
        assert_eq!(undone, vec![4, 2, 1]);
        assert_eq!(history.current_revision(), 0);
        history.redo(|_| Ok::<_, ()>(()));
        assert!(history.is_at_saved_revision());
        history.redo(|_| Ok::<_, ()>(()));
        history.redo(|_| Ok::<_, ()>(()));
        assert_eq!(history.undo_len(), 3);
        assert!(!history.is_at_saved_revision());
    }

    /// The budget evicts the undo stack's oldest entry by position, even
    /// when an inserted entry there has a newer revision number than the
    /// redo stack's next entry.
    #[test]
    fn budget_eviction_takes_the_undo_front_whatever_its_revision() {
        let mut history = manager(8, 100);
        history.commit("a", None, 1, 10);
        history.commit("b", None, 2, 10);
        assert!(history.insert_undo_entry_before(0, "inserted", None, 3, 10));
        assert!(matches!(
            history.undo(|_| Ok::<_, ()>(())),
            HistoryReplay::Applied(_)
        ));
        assert_eq!((history.undo_len(), history.redo_len()), (2, 1));
        // Grow `a` past the byte budget: the inserted front entry goes, the
        // redo entry stays.
        history.replace_undo_patch(1, 4, 85);
        assert_eq!((history.undo_len(), history.redo_len()), (1, 1));
        assert_eq!(history.next_undo_patch(), Some(&4));
        assert_eq!(history.next_redo_patch(), Some(&2));
    }

    #[test]
    fn entry_and_byte_budgets_evict_oldest_but_keep_oversized_newest_entry() {
        let mut history = manager(2, 50);
        history.commit("one", None, 1, 20);
        history.commit("two", None, 2, 20);
        history.commit("three", None, 3, 20);
        assert_eq!(history.undo_len(), 2);
        assert_eq!(history.retained_bytes(), 40);

        history.commit("oversized", None, 4, 80);
        assert_eq!(history.undo_len(), 1);
        assert_eq!(history.retained_bytes(), 80);
        assert!(history.newest_entry_exceeds_byte_budget());
    }

    #[test]
    fn budget_eviction_releases_only_evicted_structural_resources() {
        let first = Arc::new("compiled-first");
        let second = Arc::new("compiled-second");
        let third = Arc::new("compiled-third");
        let mut history = UndoManager::new(HistoryBudget {
            max_entries: 2,
            max_bytes: 1024,
        });
        history.commit("first", None, Arc::clone(&first), 16);
        history.commit("second", None, Arc::clone(&second), 16);
        history.commit("third", None, Arc::clone(&third), 16);

        assert_eq!(Arc::strong_count(&first), 1, "the evicted resource must be released");
        assert_eq!(Arc::strong_count(&second), 2);
        assert_eq!(Arc::strong_count(&third), 2);
        assert!(matches!(history.undo(|_| Ok::<_, ()>(())), HistoryReplay::Applied(_)));
        assert_eq!(Arc::strong_count(&third), 2, "redo must retain the structural resource");
        history.reset();
        assert_eq!(Arc::strong_count(&second), 1);
        assert_eq!(Arc::strong_count(&third), 1);
    }

    #[test]
    fn barrier_and_project_reset_advance_or_restart_revision_lifetime() {
        let mut history = manager(8, 1024);
        history.commit("edit", None, 1, 10);
        history.mark_saved();
        history
            .begin_gesture(ActiveGesture {
                id: GestureId(7),
                merge_key: MergeKey::new("step-drag"),
            })
            .expect("start gesture");
        assert!(history.is_at_saved_revision());

        history.barrier();
        assert_eq!((history.undo_len(), history.redo_len()), (0, 0));
        assert_eq!(history.current_revision(), 2);
        assert!(!history.is_at_saved_revision());
        assert_eq!(history.active_gesture(), None);

        history.reset();
        assert_eq!(history.current_revision(), 0);
        assert_eq!(history.saved_revision(), None);
    }

    #[test]
    fn fallback_idle_boundary_finishes_sources_without_end_events() {
        let mut history = manager(8, 1024);
        history
            .begin_gesture(ActiveGesture {
                id: GestureId(9),
                merge_key: MergeKey::new("wheel-volume"),
            })
            .expect("begin wheel gesture");
        assert!(history
            .finish_active_gesture_if_idle(Duration::ZERO)
            .is_some());
        assert_eq!(history.active_gesture(), None);
    }

    #[test]
    fn staged_gesture_commits_once_at_end_and_marks_pending_state_dirty() {
        let mut history = manager(8, 1024);
        let key = MergeKey::new("volume-drag");
        history
            .begin_gesture(ActiveGesture {
                id: GestureId(10),
                merge_key: key.clone(),
            })
            .expect("begin volume gesture");
        assert!(history
            .stage_active_gesture("Volume", &key, 1, 8)
            .is_some());
        assert!(history
            .stage_active_gesture("Volume", &key, 2, 8)
            .is_some());
        assert_eq!(history.undo_len(), 0);
        history.finish_active_gesture();
        assert_eq!(history.undo_len(), 1);
        history.mark_saved();
        assert!(history.is_at_saved_revision());

        history
            .begin_gesture(ActiveGesture {
                id: GestureId(11),
                merge_key: key.clone(),
            })
            .expect("begin second volume gesture");
        history.stage_active_gesture("Volume", &key, 3, 8);
        assert!(!history.is_at_saved_revision());
        history.finish_active_gesture();
        assert_eq!(history.undo_len(), 2);
    }

    #[test]
    fn float_equality_is_bit_exact_for_signed_zero_and_nan_payloads() {
        assert!(!bit_exact_f32_eq(0.0, -0.0));
        let first_nan = f32::from_bits(0x7fc0_0001);
        let same_nan = f32::from_bits(0x7fc0_0001);
        let other_nan = f32::from_bits(0x7fc0_0002);
        assert!(bit_exact_f32_eq(first_nan, same_nan));
        assert!(!bit_exact_f32_eq(first_nan, other_nan));
    }
}
