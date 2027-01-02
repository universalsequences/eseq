use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::agent::actions::{
    AgentAppAction, AgentInstrumentParamSchema, AgentInstrumentPresetDraft,
    AgentInstrumentPresetSchema, AgentSessionContext,
};
use crate::agent::network::{AgentTurnError, AgentTurnResult};
use crate::agent::protocol::{AgentToolRuntime, ToolCallOutcome};
use crate::agent::providers::{AgentMessage, AgentMessageRole, AgentProviderState};
use crate::agent::store::{AgentKind, ConversationStore, EffectDraft};
use crate::analysis::{AnalysisJob, AnalysisService};
use crate::audiograph::LiveGraphPtr;
use crate::effects::{EffectDescriptor, EffectSlotSnapshot, ParamKind, ParamScaling};
use crate::lisp_host::{
    dylib_cache::DylibCacheManager, DGenManifest, DylibLease, LoadedDGenLib, ScratchControlRuntime,
};
use crate::quantized_launch::{DuePatternLaunch, PatternLaunchTarget};
use crate::recorder::{MasterRecorder, RecordingTake};
use crate::sequencer::{
    BusId, BusPatternSnapshot, CustomInstrumentRunMode, InstrumentType,
    RackTrackSnapshot, SequencerState, StepParam, StepSnapshot, MAX_STEPS,
    STEPS_PER_PAGE,
};
use crate::track_color::TrackColor;

pub mod arr_edit;
pub mod audio_clips;
pub mod audio_tracks;
mod browser;
pub mod command;
pub mod edit;
pub mod focus;
pub mod history;
mod effect_params;
mod effects;
mod factory_promote;
pub use factory_promote::{PromotePreview, PromoteTarget};
mod fx_chain;
mod graph;
pub(crate) use graph::latency::LatencyPlan;
mod hooks;
mod instances;
pub use instances::{
    import_forms, import_modules, legacy_import_module, migrate_legacy_kind_sources,
    rekey_reserved_instance_ids,
    source_forms, source_with_import, source_with_leading_import, source_without_import,
    INSTANCE_KINDS_PROJECT_VERSION,
};
pub mod mixer_controls;
pub mod voice_pool;
pub mod combo_values;
pub mod combo_lane;
mod params;
pub mod project_precompile;
mod projects;
mod project_save;
pub use project_save::ProjectSaveOutcome;
mod break_kits;
mod rack_clips;
mod kit_parking;
mod instance_parking;
mod instance_resources;
pub use instance_resources::OwnedTrackKind;
pub use instance_resources::OwnedResource;
pub mod project_import;
#[cfg(test)]
mod launch_benchmark;
pub mod rack_grooves;
pub mod rack_chop;
pub mod rack_pad_variants;
mod rack_sequencers;
pub mod sequencer_devices;
mod rack_swap;
#[cfg(test)]
pub(crate) mod test_rig;
pub use rack_swap::{SwapKind, SwapOutcome, SwapScope};
mod bus_outputs;
pub mod pending_capture;
pub mod retrospective;
pub mod song_capture;
mod automation;
pub mod automation_lane;
pub mod automation_record;
pub mod scene_push_lane;
pub mod song_edit;
pub mod song_region;
pub mod sound_binding;
pub mod sound_palette;
pub mod take_edit;
mod take_overdub;
pub mod take_recording;
pub mod song_transport;
mod synth;
pub mod track_order;

pub use effect_params::{bus_effect_param_macro_key, effect_param_macro_key};
pub use params::SoloAudibility;
pub use synth::{instrument_param_macro_key, rack_macro_shown_value};
#[allow(unused_imports)]
pub use command::{apply_command, AppCommand, ModRolesEdit, TuningEdit};
pub use edit::try_apply_command;

const BAR_HEIGHT: usize = 8;
const COL_WIDTH: u16 = 3;

/// `base` when `taken` refuses it, else `base 2`, `base 3`, ...: the first
/// free name (copies, imports).
pub(crate) fn first_free_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|candidate| !taken(candidate))
        .expect("an unbounded range always finds a free name")
}

fn param_unit(param: &crate::effects::ParamDescriptor) -> Option<String> {
    match &param.kind {
        ParamKind::Continuous { unit } => unit.clone(),
        _ => None,
    }
}

fn param_enum_labels(param: &crate::effects::ParamDescriptor) -> Vec<String> {
    match &param.kind {
        ParamKind::Enum { labels } => labels.clone(),
        _ => Vec::new(),
    }
}

fn param_scaling(param: &crate::effects::ParamDescriptor) -> String {
    match param.scaling {
        ParamScaling::Linear => "linear".to_string(),
        ParamScaling::Exponential => "exponential".to_string(),
    }
}

fn validate_runtime_preset_value(
    preset_name: &str,
    param_name: &str,
    value: f32,
    param_desc: &crate::effects::ParamDescriptor,
) -> Result<(), String> {
    if value < param_desc.min || value > param_desc.max {
        return Err(format!(
            "Preset '{}' param '{}'={} is outside the allowed range [{}, {}].",
            preset_name, param_name, value, param_desc.min, param_desc.max
        ));
    }
    if let ParamKind::Enum { labels } = &param_desc.kind {
        let rounded = value.round();
        if (value - rounded).abs() > 0.0001 {
            return Err(format!(
                "Preset '{}' param '{}' must be an integer enum index between 0 and {}.",
                preset_name,
                param_name,
                labels.len().saturating_sub(1)
            ));
        }
    }
    Ok(())
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum EffectTab {
    Slot(usize),
    Synth,
    Mod,
    Sources,
    Reverb,
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub enum SidebarTab {
    Tools,
    Agent,
    Sounds,
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
pub(super) enum EffectPaneEntry {
    Tab(EffectTab),
    PlusButton,
}

#[derive(Clone, Debug)]
pub enum PatternBtn {
    PrevPage,
    Pattern(usize),
    NextPage,
    Clone,
    Delete,
}

#[derive(Clone, Debug)]
pub struct HeldKeyboardNote {
    pub key: char,
    pub transpose: f32,
    pub step_at_press: usize,
    pub press_time: Instant,
    pub tracks: Vec<usize>,
}

// Track param cursor indices
const TP_GATE: usize = 0;
const TP_ATTACK: usize = 1;
const TP_RELEASE: usize = 2;
const TP_SWING: usize = 3;
const TP_SWING_RESOLUTION: usize = 4;
const TP_STEPS: usize = 5;
const TP_VOLUME: usize = 6;
const TP_PAN: usize = 7;
const TP_TIMEBASE: usize = 8;
const TP_SEND: usize = 9;
const TP_MASTER: usize = 10;
const TP_POLY: usize = 11;
const TP_MAX_POLY: usize = 12;
const TP_FTS: usize = 13;
const TP_LAST: usize = TP_FTS;

// Accumulator tab cursor indices
const AC_FN: usize = 0;
const AC_LIMIT: usize = 1;
const AC_MODE: usize = 2;
const AC_LAST: usize = AC_MODE;

enum PendingEditor {
    Effect {
        slot_idx: usize,
        name: Option<String>,
    },
    Instrument {
        name: Option<String>,
    },
    Scratch,
}

enum CompileTarget {
    Effect {
        name: String,
        slot_idx: usize,
        track: crate::sequencer::TrackId,
        expected_node_id: u32,
    },
    Instrument {
        name: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HookUnit {
    Step,
    Beat,
    Bar,
}

#[derive(Clone, Debug)]
pub(super) enum HookCallback {
    Source(String),
    Global(String),
}

#[derive(Clone, Debug)]
struct SequencerHook {
    id: u64,
    unit: HookUnit,
    interval: u64,
    track: usize,
    callback: HookCallback,
}

#[derive(Clone, Debug)]
struct PendingHookInvocation {
    hook_id: u64,
    track: usize,
    step_16th: u64,
    code: String,
}

struct PendingCompile {
    receiver: std::sync::mpsc::Receiver<Result<crate::lisp_host::CompileResult, String>>,
    target: CompileTarget,
    tick: usize,
}

struct PendingAgentRequest {
    receiver: Receiver<Result<AgentTurnResult, AgentTurnError>>,
    started_at: Instant,
}

enum PendingProjectLoadPhase {
    Precompile(project_precompile::ProjectPrecompileJob),
    ClearExisting,
    AddTrack(usize),
    AddEffect { track_idx: usize, offset: usize },
    BuildPattern(usize),
    Finalize,
}

struct PendingProjectLoad {
    name: String,
    tick: usize,
    project: crate::project::ProjectFile,
    sample_assets: HashMap<PathBuf, ProjectSampleAsset>,
    built_patterns: Vec<crate::sequencer::PatternSnapshot>,
    built_bus_patterns: Vec<Vec<BusPatternSnapshot>>,
    fallback_samples: usize,
    strict_samples: bool,
    precompile_total: usize,
    phase: PendingProjectLoadPhase,
    /// Load-time migration notes (instance-kinds spec §10), appended to the
    /// open status.
    migration_notes: Vec<String>,
}

// Relative cost of each load step, for the progress bar. Precompile runs
// DGenLisp off-thread; tracks and effects wire nodes; patterns rebuild
// snapshots.
const LOAD_WEIGHT_PRECOMPILE: usize = 4;
const LOAD_WEIGHT_CLEAR: usize = 1;
const LOAD_WEIGHT_TRACK: usize = 4;
const LOAD_WEIGHT_EFFECT: usize = 2;
const LOAD_WEIGHT_PATTERN: usize = 1;
const LOAD_WEIGHT_FINALIZE: usize = 2;

impl PendingProjectLoad {
    /// Message and completed fraction for the loading toast. The message
    /// names the step about to run, which is what the user waits on next.
    fn progress(&self) -> (String, f32) {
        let project = &self.project;
        let tracks = project.tracks.len();
        let effects_before = |track: usize| -> usize {
            project.custom_effects.iter().take(track).map(Vec::len).sum()
        };
        let effects = effects_before(project.custom_effects.len());
        let patterns = project.patterns.len();
        let precompile_weight = self.precompile_total * LOAD_WEIGHT_PRECOMPILE;
        let total = precompile_weight
            + LOAD_WEIGHT_CLEAR
            + tracks * LOAD_WEIGHT_TRACK
            + effects * LOAD_WEIGHT_EFFECT
            + patterns * LOAD_WEIGHT_PATTERN
            + LOAD_WEIGHT_FINALIZE;
        let after_clear = precompile_weight + LOAD_WEIGHT_CLEAR;
        let after_tracks = after_clear + tracks * LOAD_WEIGHT_TRACK;
        let after_effects = after_tracks + effects * LOAD_WEIGHT_EFFECT;
        let name = &self.name;
        let (done, step) = match &self.phase {
            PendingProjectLoadPhase::Precompile(job) => {
                let completed = job.completed().min(self.precompile_total);
                let total_jobs = job.total().max(1);
                let step = match job.active_label() {
                    Some(label) => format!(
                        " · compiling {}/{total_jobs} · {label}",
                        (completed + 1).min(total_jobs)
                    ),
                    None => format!(" · compiling {completed}/{total_jobs}"),
                };
                (completed * LOAD_WEIGHT_PRECOMPILE, step)
            }
            PendingProjectLoadPhase::ClearExisting => (precompile_weight, String::new()),
            PendingProjectLoadPhase::AddTrack(index) if *index < tracks => {
                let index = *index;
                let track = &project.tracks[index];
                let label = match &track.kind {
                    crate::project::ProjectTrackKind::Custom { instrument_name } => Some(
                        instrument_name.rsplit(['/', ':']).next().unwrap_or(instrument_name).to_string(),
                    ),
                    _ => track.name.clone().filter(|name| !name.trim().is_empty()),
                };
                let step = match label {
                    Some(label) => format!(" · track {}/{tracks} · {label}", index + 1),
                    None => format!(" · track {}/{tracks}", index + 1),
                };
                (after_clear + index * LOAD_WEIGHT_TRACK, step)
            }
            PendingProjectLoadPhase::AddTrack(_) => (after_tracks, " · effects".to_string()),
            PendingProjectLoadPhase::AddEffect { track_idx, offset } => (
                after_tracks + (effects_before(*track_idx) + *offset).min(effects) * LOAD_WEIGHT_EFFECT,
                " · effects".to_string(),
            ),
            PendingProjectLoadPhase::BuildPattern(index) => {
                let index = *index;
                (
                    after_effects + index.min(patterns) * LOAD_WEIGHT_PATTERN,
                    format!(" · pattern {}/{patterns}", (index + 1).min(patterns.max(1))),
                )
            }
            PendingProjectLoadPhase::Finalize => (total - LOAD_WEIGHT_FINALIZE, " · finishing".to_string()),
        };
        (format!("Loading {name}{step}"), done as f32 / total as f32)
    }
}

/// Immutable audio asset interned for the lifetime of one pending project load.
///
/// Scene patterns and take chunks store buffer references; they must never
/// decode or allocate another graph buffer for the same canonical WAV path.
#[derive(Clone, Debug)]
struct ProjectSampleAsset {
    buffer_id: i32,
    sample_rate: u32,
    decoded_name: String,
}

#[derive(Clone)]
pub struct EngineDescriptor {
    pub name: String,
    pub source: String,
    pub manifest: DGenManifest,
    pub lib_index: usize,
    pub shared_runtime: bool,
}

#[derive(Default)]
pub struct EngineRegistry {
    pub engines: Vec<EngineDescriptor>,
    instrument_descriptors: Vec<EffectDescriptor>,
    /// Bumped on every registration/replacement. Every instrument compile or
    /// reload funnels through `replace_at`/`upsert`, so per-frame consumers
    /// (the glyph feeds' identity + descriptor-hash caches) can key on this
    /// epoch instead of re-hashing engine sources or descriptor params each
    /// tick.
    epoch: u64,
}

impl EngineRegistry {
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn find_by_name_and_source(&self, name: &str, source: &str) -> Option<usize> {
        self.engines
            .iter()
            .position(|entry| entry.shared_runtime && entry.name == name && entry.source == source)
    }

    pub fn get(&self, engine_id: usize) -> Option<&EngineDescriptor> {
        self.engines.get(engine_id)
    }

    pub fn get_instrument_descriptor(&self, engine_id: usize) -> Option<&EffectDescriptor> {
        self.instrument_descriptors.get(engine_id)
    }

    /// Every engine's instrument descriptor, indexed by engine id.
    pub fn instrument_descriptors(&self) -> &[EffectDescriptor] {
        &self.instrument_descriptors
    }

    pub fn replace_at(&mut self, engine_id: usize, entry: EngineDescriptor) {
        if engine_id < self.engines.len() {
            let descriptor =
                crate::lisp_host::instrument_descriptor_from_manifest(&entry.name, &entry.manifest);
            publish_ext_claims(engine_id, &entry.manifest);
            self.engines[engine_id] = entry;
            self.instrument_descriptors[engine_id] = descriptor;
            self.epoch += 1;
        }
    }

    /// Rename engine `engine_id` (an instrument whose Save cut a release
    /// now answers to the pinned id), keeping its compiled state.
    pub fn rename(&mut self, engine_id: usize, name: &str) {
        if let Some(mut entry) = self.engines.get(engine_id).cloned() {
            name.clone_into(&mut entry.name);
            self.replace_at(engine_id, entry);
        }
    }

    pub fn upsert(&mut self, entry: EngineDescriptor) -> usize {
        let descriptor =
            crate::lisp_host::instrument_descriptor_from_manifest(&entry.name, &entry.manifest);
        self.epoch += 1;
        let existing = entry
            .shared_runtime
            .then(|| self.find_by_name_and_source(&entry.name, &entry.source))
            .flatten();
        let engine_id = existing.unwrap_or(self.engines.len());
        publish_ext_claims(engine_id, &entry.manifest);
        if existing.is_some() {
            self.engines[engine_id] = entry;
            self.instrument_descriptors[engine_id] = descriptor;
        } else {
            self.engines.push(entry);
            self.instrument_descriptors.push(descriptor);
        }
        engine_id
    }
}

/// Tell the voice modulators which of the engine's slots its patch claimed
/// with `(ext N)`.
fn publish_ext_claims(engine_id: usize, manifest: &DGenManifest) {
    crate::instruments::voice_modulator::set_custom_engine_ext_claims(
        engine_id,
        manifest.modulators.iter().filter_map(|m| Some((m.slot, m.ext?))),
    );
}

#[cfg(test)]
mod engine_registry_tests {
    use super::{EngineDescriptor, EngineRegistry};
    use crate::lisp_host::DGenManifest;

    fn manifest() -> DGenManifest {
        DGenManifest {
            effect_latency_samples: None, tail_sleep: None,
            dylib_path: std::path::PathBuf::new(),
            asset_base: None,
            version: 2,
            process_abi: "dgen-host-abi-v1".to_string(),
            total_memory_slots: 0,
            params: Vec::new(),
            groups: Vec::new(),
            envelopes: Vec::new(),
            inputs: Vec::new(),
            modulators: Vec::new(),
            mod_outputs: Vec::new(),
            amp_output_channel: None,
            probes: Vec::new(),
            mod_destinations: Vec::new(),
            n_inputs: 0,
            n_outputs: 1,
            tensors: Vec::new(),
            tensor_init_data: Vec::new(),
            voice_cell_id: None,
            binding_shapes: Default::default(),
        }
    }

    #[test]
    fn duplicate_instrument_sources_reuse_runtime_engine_id() {
        let mut registry = EngineRegistry::default();
        let first = registry.upsert(EngineDescriptor {
            name: "bass/".to_string(),
            source: "(out 0 1 @name audio)".to_string(),
            manifest: manifest(),
            lib_index: 0,
            shared_runtime: true,
        });
        let second = registry.upsert(EngineDescriptor {
            name: "bass/".to_string(),
            source: "(out 0 1 @name audio)".to_string(),
            manifest: manifest(),
            lib_index: 1,
            shared_runtime: true,
        });

        assert_eq!(first, second);
        assert_eq!(registry.engines.len(), 1);
        assert_eq!(registry.engines[first].lib_index, 1);
    }

    #[test]
    fn replacing_an_engine_refreshes_its_cached_instrument_descriptor() {
        let mut registry = EngineRegistry::default();
        let engine_id = registry.upsert(EngineDescriptor {
            name: "old/".to_string(),
            source: "old source".to_string(),
            manifest: manifest(),
            lib_index: 0,
            shared_runtime: false,
        });
        assert_eq!(
            registry
                .get_instrument_descriptor(engine_id)
                .map(|descriptor| descriptor.name.as_str()),
            Some("old/")
        );

        registry.replace_at(
            engine_id,
            EngineDescriptor {
                name: "new/".to_string(),
                source: "new source".to_string(),
                manifest: manifest(),
                lib_index: 1,
                shared_runtime: false,
            },
        );

        assert_eq!(
            registry
                .get_instrument_descriptor(engine_id)
                .map(|descriptor| descriptor.name.as_str()),
            Some("new/")
        );
    }

    #[test]
    fn dedicated_instrument_runtime_does_not_shadow_shared_cache() {
        let mut registry = EngineRegistry::default();
        let shared = registry.upsert(EngineDescriptor {
            name: "free/".to_string(),
            source: "(out 0 1 @name audio)".to_string(),
            manifest: manifest(),
            lib_index: 0,
            shared_runtime: true,
        });
        let dedicated = registry.upsert(EngineDescriptor {
            name: "free/".to_string(),
            source: "(out 0 1 @name audio)".to_string(),
            manifest: manifest(),
            lib_index: 0,
            shared_runtime: false,
        });

        assert_ne!(shared, dedicated);
        assert_eq!(
            registry.find_by_name_and_source("free/", "(out 0 1 @name audio)"),
            Some(shared)
        );
        assert!(!registry.engines[dedicated].shared_runtime);
    }
}

pub struct EngineNodeIds {
    pub synth_ids: Vec<i32>,
    pub synth_inputs: usize,
    pub synth_outputs: usize,
    pub audio_output_channels: Vec<usize>,
    pub mod_output_channels: Vec<usize>,
    /// Declared names of `mod_output_channels`, in the same order.
    pub mod_output_names: Vec<String>,
    /// Labels of ext inputs 1-4 (empty when the patch names none).
    pub ext_input_names: [String; crate::sequencer::EXT_MOD_INPUT_COUNT],
    pub gatepitch_ids: Vec<i32>,
    pub modulator_ids: Vec<i32>,
    pub route_gain_ids: Vec<Vec<[i32; 2]>>,
    pub ext_route_gain_ids: Vec<Vec<[i32; crate::sequencer::EXT_MOD_INPUT_COUNT]>>,
}

#[derive(Clone, Copy)]
pub enum ParamMouseDragTarget {
    CirklonStepParam { step: usize },
    TrackParam { row_idx: usize },
    TrackListVolume,
    AccumParam { row_idx: usize },
    SynthParam { row_idx: usize },
    ModParam { row_idx: usize },
    SourceParam { row_idx: usize },
    EffectParam { slot_idx: usize, param_idx: usize },
    ReverbParam { param_idx: usize },
}

#[derive(Clone, Copy)]
pub struct ParamMouseDrag {
    pub track: usize,
    pub target: ParamMouseDragTarget,
    pub start_col: u16,
    pub start_display_value: f32,
}

pub struct EditorState {
    pending_editor: Option<PendingEditor>,
    pending_compile: Option<PendingCompile>,
    pending_project_load: Option<PendingProjectLoad>,
    pub dylib_cache: DylibCacheManager,
    lisp_libs: Vec<LoadedDGenLib>,
    effect_chain_leases: fx_chain::FxChainLeaseStore,
    pub instrument_libs: Vec<LoadedDGenLib>,
    instrument_lib_leases: Vec<Option<DylibLease>>,
    /// Live patch-editor preview overrides for sequencer slots: `slot_id -> (manifest, lib_index)`.
    pub compiled_sequencer_overrides: HashMap<u64, (crate::lisp_host::DGenManifest, usize)>,
    pub picker_cursor: usize,
    pub picker_filter: String,
    pub picker_items: Vec<String>,
    pub status_message: Option<(String, Instant)>,
    pub engine_registry: EngineRegistry,
    pub scratch_buffer: String,
    /// The views rail's state as the project carries it (`ProjectFile::views`):
    /// pulled from the UI before a save, pushed to it after a load.
    pub views_state: String,
    pub scratch_cursor: (usize, usize),
    pub scratch_runtime: Option<ScratchControlRuntime>,
    /// Handle onto the UI VM's process/jaki authoring registry, installed by
    /// the front end once its runtime exists. A project switch resets it so
    /// the outgoing project's processes stop republishing (bead eseq-jo7.21).
    /// `None` in headless/test hosts that never build a UI runtime.
    pub ui_process_authoring: Option<crate::lisp_host::PublishedProcessAuthoringNatives>,
    hooks: Vec<SequencerHook>,
    pending_hook_invocations: VecDeque<PendingHookInvocation>,
    next_hook_id: u64,
    next_hook_callback_id: u64,
    last_hook_step_16th: Option<u64>,
}

pub struct PresetBrowserState {
    pub cursor: usize,
    pub filter: String,
    pub scroll_offset: usize,
}

pub struct AgentTranscriptEntry {
    pub role: String,
    pub text: String,
}

pub struct AgentPanelState {
    pub kind: AgentKind,
    pub provider_state: AgentProviderState,
    pub transcript: Vec<AgentTranscriptEntry>,
    pub conversation: Vec<AgentMessage>,
    pub input_buffer: String,
    pub input_cursor: usize,
    pub scroll_offset: usize,
    pub auto_retry_budget: usize,
    pub model_dropdown_open: bool,
    pub model_dropdown_cursor: usize,
    pub current_effect_artifact: Option<EffectDraft>,
    pending_request: Option<PendingAgentRequest>,
    pub load_error: Option<String>,
}

pub struct GraphState {
    pub lg: LiveGraphPtr,
    pub track_node_ids: Vec<TrackNodeIds>,
    pub sample_rate: u32,
    pub bus_l_id: i32,
    pub bus_r_id: i32,
    pub bus_node_ids: Vec<BusNodeIds>,
    pub bus_effect_runtime: Arc<Mutex<Arc<Vec<BusEffectRuntimeState>>>>,
    pub reverb_bus_id: i32,
    pub reverb_node_id: i32,
    pub track_buffer_ids: Vec<i32>,
    pub track_sample_rates: Vec<u32>,
    pub track_voice_lids: Vec<Vec<u64>>,
    pub track_instrument_types: Vec<InstrumentType>,
    pub track_instrument_run_modes: Vec<CustomInstrumentRunMode>,
    pub track_engine_ids: Vec<Option<usize>>,
    pub track_synth_node_ids: Vec<Vec<i32>>,
    pub track_gatepitch_node_ids: Vec<Vec<i32>>,
    pub engine_node_ids: Vec<Option<EngineNodeIds>>,
    pub effect_descriptors: Vec<Vec<EffectDescriptor>>,
    pub instrument_descriptors: Vec<EffectDescriptor>,
    pub record_armed: Vec<bool>,
    pub keyboard_tx: std::sync::mpsc::Sender<crate::sequencer::LiveInputEvent>,
    /// Cross-track mod routes currently connected in the audiograph, stored as
    /// (source mod_out node id, dest mod_in_clip node id). Owned exclusively by
    /// GraphController::sync_current_pattern_mod_routes so scene switches can
    /// diff instead of disconnecting every possible track pair.
    pub applied_mod_routes: Vec<(i32, i32)>,
    pub deferred_rack_teardowns: Vec<graph::DeferredRackTeardown>,
    /// Last (pdc node id, pad samples) set pushed by latency compensation.
    /// Lets the per-frame tick skip graph writes when nothing changed, and
    /// re-push when a node is rebuilt under an unchanged plan.
    pub applied_latency_pads: Vec<(i32, u32)>,
    /// Fixed route and delay plan owned by an isolated export session.
    pub(crate) bounce_latency: Option<graph::bounce_latency::FixedBounceLatency>,
}

impl GraphState {
    /// The custom engine a track plays, if any.
    fn track_engine(&self, track: usize) -> Option<&EngineNodeIds> {
        self.track_engine_ids
            .get(track)
            .and_then(|engine_id| *engine_id)
            .and_then(|engine_id| self.engine_node_ids.get(engine_id))
            .and_then(|engine| engine.as_ref())
    }

    /// Mod output ports the track's strip shows: 1 for a Modulator, one per
    /// declared `@modulator` output (at most `MAX_TRACK_MOD_OUTPUTS`) for a
    /// custom instrument, else 0.
    pub fn track_mod_output_count(&self, track: usize) -> usize {
        match self.track_instrument_types.get(track).copied() {
            Some(InstrumentType::Modulator) => 1,
            Some(InstrumentType::Custom) => self.track_engine(track).map_or(0, |engine| {
                engine.mod_output_channels.len().min(crate::sequencer::MAX_TRACK_MOD_OUTPUTS)
            }),
            _ => 0,
        }
    }

    /// The names of `track_mod_output_count`'s outputs (empty for a Modulator).
    pub fn track_mod_output_names(&self, track: usize) -> Vec<String> {
        let count = self.track_mod_output_count(track);
        self.track_engine(track)
            .map(|engine| engine.mod_output_names.iter().take(count).cloned().collect())
            .unwrap_or_default()
    }

    /// The labels of the track's ext inputs 1-4 (empty when unnamed).
    pub fn track_ext_input_names(&self, track: usize) -> Vec<String> {
        self.track_engine(track)
            .map(|engine| engine.ext_input_names.to_vec())
            .unwrap_or_else(|| vec![String::new(); crate::sequencer::EXT_MOD_INPUT_COUNT])
    }

    /// Whether the track is a module: it makes no audio, only mod outputs (a
    /// Modulator, or a patch whose every output is a `@modulator` output).
    /// Its strip drops the audio controls and shows labeled jacks instead.
    pub fn track_is_module(&self, track: usize) -> bool {
        match self.track_instrument_types.get(track).copied() {
            Some(InstrumentType::Modulator) => true,
            Some(InstrumentType::Custom) => self.track_engine(track).is_some_and(|engine| {
                engine.audio_output_channels.is_empty() && !engine.mod_output_channels.is_empty()
            }),
            _ => false,
        }
    }

    /// Mod inputs the track's strip shows: the ports its outputs leave
    /// (docs/mod-input-roles-spec.md). A Modulator shows them too, for
    /// trigger/value roles. A module's strip has room for all four.
    pub fn track_visible_mod_inputs(&self, track: usize) -> usize {
        if self.track_is_module(track) {
            return crate::sequencer::EXT_MOD_INPUT_COUNT;
        }
        crate::sequencer::visible_mod_inputs(self.track_mod_output_count(track))
    }

    pub fn track_exposes_mod_output(&self, track: usize) -> bool {
        match self.track_instrument_types.get(track).copied() {
            Some(InstrumentType::Modulator) => true,
            Some(InstrumentType::Custom) => self
                .track_engine_ids
                .get(track)
                .and_then(|engine_id| *engine_id)
                .and_then(|engine_id| self.engine_node_ids.get(engine_id))
                .and_then(|engine| engine.as_ref())
                .map(|engine| !engine.mod_output_channels.is_empty())
                .unwrap_or(false),
            Some(InstrumentType::Empty | InstrumentType::Audio | InstrumentType::Sampler | InstrumentType::Rack) | None => false,
        }
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum InputMode {
    Normal,
    ValueEntry,
    Dropdown,
    PatternSelect,
    PresetNameEntry,
    ProjectNameEntry,
    WavExportNameEntry,
    EffectPicker,
    InstrumentPicker,
    ProjectPicker,
    StepInsert,
    StepSelect,
    StepArm,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum SidebarMode {
    InstrumentPicker,
    AddTrack,
    Audition,
    Presets,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum PresetPromptKind {
    SaveNew,
}

#[derive(PartialEq, Eq, Clone, Copy)]
pub enum Region {
    Cirklon,
    Sidebar,
    Params,
}

impl Region {
    fn next(self) -> Region {
        match self {
            Region::Cirklon => Region::Sidebar,
            Region::Sidebar => Region::Params,
            Region::Params => Region::Cirklon,
        }
    }

    fn prev(self) -> Region {
        match self {
            Region::Cirklon => Region::Params,
            Region::Sidebar => Region::Cirklon,
            Region::Params => Region::Sidebar,
        }
    }
}

/// Per-track node IDs needed for graph rewiring.
#[derive(Clone)]
#[allow(dead_code)]
pub struct TrackNodeIds {
    pub sampler_ids: Vec<i32>, // up to MAX_VOICES
    pub sampler_gatepitch_ids: Vec<i32>,
    pub sampler_modulator_ids: Vec<i32>,
    pub voice_sum_id: i32,
    pub voice_sum_r_id: i32,
    pub pan_id: i32,
    pub filter_id: i32,
    /// Post-FX stereo fader node.
    pub delay_id: i32,
    /// Plugin-delay-compensation node on the primary output edge
    /// (delay_id → pdc → MIX/bus). `delay_id` is the post-FX fader: track
    /// volume, mute, and solo-mute live there, and post-fader sends tap it
    /// before this pad. Sidechains and post-FX analyzers tap pdc after it.
    pub pdc_id: i32,
    pub send_id: i32,
    /// One mod output hub per possible `@modulator` output, in declaration
    /// order (a built-in Modulator uses the first).
    pub mod_out_ids: [i32; crate::sequencer::MAX_TRACK_MOD_OUTPUTS],
    pub mod_in_clip_ids: [i32; crate::sequencer::EXT_MOD_INPUT_COUNT],
    pub mod_env_id: i32,
    pub bus_send_ids: Vec<BusSendNodeIds>,
    pub rack_slots: Vec<RackSlotNodeIds>,
    pub rack_signature: Option<graph::RackTopologySignature>,
    /// The `TrackOutput` whose edge `apply_track_output_routing` last wired
    /// from `pdc_id`; `None` until the first apply. Lets a scene switch skip
    /// the rewire when the incoming pattern routes the track the same way.
    pub applied_output: Option<crate::sequencer::TrackOutput>,
    /// The region player of an audio track (docs/audio-tracks-spec.md §9.2).
    pub audio_player: Option<crate::audio_track::AudioPlayerNode>,
}

#[derive(Clone)]
#[allow(dead_code)]
pub struct RackSlotNodeIds {
    pub sampler_pool_id: Option<usize>,
    pub engine_id: Option<usize>,
    pub sampler_voice_lids: Vec<u64>,
    pub sampler_ids: Vec<i32>,
    pub sampler_gatepitch_ids: Vec<i32>,
    pub sampler_modulator_ids: Vec<i32>,
    pub slot_sum_l_id: i32,
    pub slot_sum_r_id: i32,
    pub slot_pan_id: i32,
}

#[derive(Clone)]
pub struct BusSendNodeIds {
    pub destination: BusId,
    pub left_id: i32,
    pub right_id: i32,
    /// Per-send-edge delay compensation node (track fx out → pdc → send gains).
    pub pdc_id: i32,
}

/// Audio bus node IDs, passed to App::new to reduce parameter count.
#[derive(Clone)]
pub struct AudioBuses {
    pub bus_l_id: i32,
    pub bus_r_id: i32,
    pub default_bus_nodes: Vec<BusNodeIds>,
    pub bus_effect_runtime: Arc<Mutex<Arc<Vec<BusEffectRuntimeState>>>>,
    pub reverb_bus_id: i32,
    pub reverb_node_id: i32,
}

#[derive(Clone)]
pub struct BusNodeIds {
    pub id: BusId,
    pub left_id: i32,
    pub right_id: i32,
    pub merge_id: i32,
    pub gate_id: i32,
    pub volume_id: i32,
    /// Delay compensation node on the bus output edge (volume → pdc → MIX).
    /// The FX host terminates at `volume_id`, so this is a post-FX fader.
    pub pdc_id: i32,
    /// Watched peak-meter sink fed from the post-PDC bus output.
    pub meter_id: i32,
    pub mod_in_clip_ids: [i32; crate::sequencer::EXT_MOD_INPUT_COUNT],
}

#[derive(Clone)]
pub struct BusEffectRuntimeState {
    pub id: BusId,
    pub effect_slots: Vec<EffectSlotSnapshot>,
}

#[derive(Clone)]
pub struct BusChannelState {
    pub id: BusId,
    pub name: String,
    pub volume: f32,
    pub mute: bool,
    pub solo: bool,
    pub effect_descriptors: Vec<EffectDescriptor>,
    pub effect_slots: Vec<EffectSlotSnapshot>,
    pub custom_effect_names: Vec<Option<String>>,
    /// Current scene's post-fader destination. Nested rack buses are owned by
    /// group membership; other bus and group outputs are scene choices.
    pub output: crate::project::BusOutput,
}

impl BusChannelState {
    pub fn new(id: BusId, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            volume: crate::mixer_volume::default_fader(),
            mute: false,
            solo: false,
            effect_descriptors: Self::default_effect_descriptors(),
            effect_slots: Self::default_effect_slots(),
            custom_effect_names: vec![None; crate::lisp_host::MAX_CUSTOM_FX],
            output: crate::project::BusOutput::Mix,
        }
    }

    pub fn default_effect_descriptors() -> Vec<EffectDescriptor> {
        (0..crate::lisp_host::MAX_CUSTOM_FX)
            .map(|_| EffectDescriptor::empty_custom_slot())
            .collect()
    }

    pub fn default_effect_slots() -> Vec<EffectSlotSnapshot> {
        (0..crate::lisp_host::MAX_CUSTOM_FX)
            .map(|_| EffectSlotSnapshot::new_empty())
            .collect()
    }

    pub fn default_buses() -> Vec<Self> {
        vec![
            Self::new(BusId::MIX, "Mix"),
            Self::new(BusId::DEFAULT_A, "Bus A"),
            Self::new(BusId::DEFAULT_B, "Bus B"),
        ]
    }
}

fn restored_bus_effect_default(
    descriptor: Option<&EffectDescriptor>,
    param_idx: usize,
    value: f32,
) -> f32 {
    descriptor
        .and_then(|descriptor| descriptor.params.get(param_idx))
        .map(|param| {
            if value.is_finite() {
                param.clamp(value)
            } else {
                param.default
            }
        })
        .unwrap_or(value)
}

#[cfg(test)]
mod bus_effect_default_tests {
    use super::restored_bus_effect_default;
    use crate::effects::EffectDescriptor;

    #[test]
    fn restored_bus_effect_defaults_enforce_descriptor_ranges() {
        let ott = EffectDescriptor::builtin_ott();
        let low_above_threshold = ott
            .params
            .iter()
            .position(|param| param.name == "low above thr")
            .unwrap();

        assert_eq!(
            restored_bus_effect_default(Some(&ott), low_above_threshold, 100.0),
            0.0
        );
        assert_eq!(
            restored_bus_effect_default(Some(&ott), low_above_threshold, f32::NAN),
            ott.params[low_above_threshold].default
        );
    }
}

pub struct UiState {
    pub cursor_step: usize,
    pub cursor_track: usize,
    pub active_param: StepParam,
    pub input_mode: InputMode,
    pub value_buffer: String,
    pub selection_anchor: Option<usize>,
    pub track_selection_anchor: Option<usize>,
    pub track_drag_anchor: Option<usize>,
    pub step_drag_anchor: Option<usize>,
    pub visual_steps: HashSet<usize>,
    pub should_quit: bool,
    pub focused_region: Region,
    pub sidebar_tab: SidebarTab,
    pub sidebar_mode: SidebarMode,
    pub params_column: usize,
    pub tools_cursor: usize,
    pub tools_scroll_offset: usize,
    pub effect_tab: EffectTab,
    pub effect_tab_cursor: usize,
    pub effect_param_cursor: usize,
    pub effect_scroll_offset: usize,
    pub dropdown_open: bool,
    pub dropdown_cursor: usize,
    pub track_param_dropdown: bool,
    pub last_step_click: Option<(usize, Instant)>,
    pub last_x_press: Option<Instant>,
    pub pattern_clone_pending: bool,
    pub pattern_page: usize,
    pub pattern_btn_layout: Vec<(u16, u16, PatternBtn)>,
    pub page_btn_layout: Vec<(u16, u16, usize)>,
    pub bpm_entry: bool,
    pub reverb_param_cursor: usize,
    pub reverb_size: f32,
    pub reverb_brightness: f32,
    pub reverb_replace: f32,
    pub recording: bool,
    pub keyboard_octave: i32,
    pub held_notes: Vec<HeldKeyboardNote>,
    pub piano_notes: Vec<(i32, Instant)>,
    pub piano_last_step: usize,
    pub piano_last_track: usize,
    pub piano_lo: i32,
    pub follow_override_until: Option<Instant>,
    pub instrument_picker_cursor: usize,
    pub instrument_param_cursor: usize,
    pub synth_scroll_offset: usize,
    pub mod_param_cursor: usize,
    pub mod_scroll_offset: usize,
    pub source_param_cursor: usize,
    pub source_scroll_offset: usize,
    pub preset_prompt_kind: PresetPromptKind,
    pub param_mouse_drag: Option<ParamMouseDrag>,
    /// Step clipboard: source track plus (relative offset from anchor, snapshot) pairs.
    pub step_clipboard: Option<(usize, Vec<(usize, StepSnapshot)>)>,
    pub master_recording: bool,
    /// Whether the sidebar search/filter bar has keyboard focus.
    /// When false, char keys are not consumed by the filter so armed tracks can play.
    pub sidebar_search_focused: bool,
}

/// Snapshot of a copied session MIDI/pattern clip held by `App` for pasting
/// into mixer clip slots (on the same track or onto another MIDI/instrument
/// track, preserving the destination track's sound).
#[derive(Clone, Debug)]
pub struct PatternClipClipboard {
    pub seq: crate::sequencer::TrackPatternSeq,
    pub data: crate::sequencer::TrackPatternData,
    pub name: String,
    pub source_track_id: Option<crate::sequencer::TrackId>,
}

pub struct App {
    pub state: Arc<SequencerState>,
    pub track_registry: crate::sequencer::TrackRegistry,
    pub device_registry: DeviceIdentityRegistry,
    pub history: history::UndoManager<history::EditPatch>,
    effect_clipboard: Option<effects::EffectClipboard>,
    pub macro_engine: crate::macro_engine::MacroEngine,
    scene_macro_runtime: HashMap<crate::macro_engine::MacroId, SceneMacroRuntime>,
    /// Debug tripwire for the override-leak invariant (takes spec §17.10 /
    /// macro spec §8.7): per engaged override, the base value the capture
    /// seams are allowed to persist. Save-back writes pool ENTITIES now, so
    /// one leaked override into a shared Patch/Mix corrupts every referent
    /// silently — the capture seams assert against this shadow.
    #[cfg(debug_assertions)]
    pub(crate) macro_base_shadow:
        std::sync::Mutex<HashMap<crate::macro_engine::MacroParamKey, f32>>,
    pub tracks: Vec<String>,
    /// True after an explicit user rename. Automatic instrument/sample names
    /// may update only unpinned tracks.
    pub track_name_user_authored: Vec<bool>,
    pub track_colors: Vec<TrackColor>,
    pub track_collapsed: Vec<bool>,
    pub buses: Vec<BusChannelState>,
    pub groups: Vec<crate::project::ProjectTrackGroup>,
    /// The display order of the tracks (eseq-ssd6), by stable id: the order
    /// the step grid, the mixer and the arrangement draw rows in. Track
    /// indices never move; this list is presentation only. Empty means the
    /// legacy order (see `track_order::display_track_order`). Ids of deleted
    /// tracks may linger so an undone delete returns to its old place.
    pub track_order: Vec<crate::sequencer::TrackId>,
    /// The project groove pool (docs/rack-groove-spec.md §Three tiers): every
    /// groove a drum rack can play; racks point into it by id
    /// (`RackGrooveSettings::active`). Undo/redo carries it with the group
    /// structure (`BusGroupStructureState::grooves`).
    pub grooves: Vec<crate::project::ProjectGroove>,
    /// Host-owned instances of package kinds (docs/instance-kinds-spec.md §5).
    pub instances: crate::project::ProjectInstances,
    /// Engaged sequenced mute/solo holds keyed by resolved target
    /// (docs/jaki-mixer-control-routes-spec.md §3); values are release samples.
    pub(crate) mixer_control_holds: crate::mixer_control::MixerControlHolds<mixer_controls::MixerControlHoldKey>,
    /// Fades and bookkeeping of the slice voice pool (docs/voice-pool-spec.md).
    pub(crate) voice_pool_runtime: voice_pool::VoicePoolRuntime,
    /// The arrangement's combo lane as last published and driven.
    pub(crate) combo_lane: combo_lane::ComboLaneDriver,
    pub sampler_paths: Vec<Option<PathBuf>>,
    /// Audio-track region players and their published snapshots.
    pub(crate) audio_players: crate::audio_track::AudioTrackPlayers,
    /// Decoded audio sources and what each player last published.
    pub(crate) audio_tracks: audio_tracks::AudioTrackRuntime,
    /// Audio-track inputs, monitoring and the takes being recorded
    /// (docs/audio-tracks-spec.md §12).
    pub(crate) audio_input: audio_tracks::AudioInputRuntime,
    /// Session audio clips, their decoded sources and each audio track's
    /// launch (docs/audio-session-clips-spec.md).
    pub(crate) audio_clips: audio_clips::AudioClipRuntime,
    /// Session MIDI/pattern clip clipboard for mixer Cmd+C / Cmd+V and slot
    /// context menu Paste.
    pub pattern_clip_clipboard: Option<PatternClipClipboard>,
    pub rack_selected_slots: Vec<usize>,
    pub sample_path_registry: HashMap<String, PathBuf>,
    pub sample_buffer_path_registry: HashMap<i32, PathBuf>,
    blank_sample_buffers: HashSet<i32>,
    /// Samples controlled imports decoded, shared by content
    /// (docs/rig-spec.md §8, `project_import::assets`).
    pub(crate) import_samples: project_import::ImportSampleCache,
    pub current_project_name: Option<String>,
    project_saves: project_save::ProjectSaves,
    pub ui: UiState,
    pub editor: EditorState,
    pub preset_browser: PresetBrowserState,
    pub agent_panel: AgentPanelState,
    pub agent_store: ConversationStore,
    pub graph: GraphState,
    pub master_recorder: Arc<MasterRecorder>,
    pub sample_analysis: AnalysisService,
    pub pending_recording_take: Option<RecordingTake>,
    pub retrospective: retrospective::RetrospectiveCapture,
    recording_history: Option<RecordingHistoryTransaction>,
    /// The single active launch authority (docs/song-mode-spec.md 13); all
    /// transitions go through the methods in `song_transport.rs`.
    pub song_transport_mode: song_transport::SongTransportMode,
    /// What the engaged recording writes (docs/unified-transport-spec.md 5):
    /// stamped from the record target when recording engages, cleared
    /// at Stop (or when Record is disengaged during `SongPlayback`). `Capture`
    /// accompanies `ArrangementCapture` (takes, audio takes, and scene/clip
    /// launches into the arrangement); `Overdub` rides `SongPlayback` and
    /// routes armed notes into the looping live pattern without capturing
    /// launches.
    pub recording_kind: Option<song_transport::RecordingKind>,
    /// Armed state for arrangement capture at the next Play (spec 7.4/7.5;
    /// `seq-song-capture-arm`).
    pub song_capture_armed: bool,
    /// Tracks the performer keeps on the arrangement: Play's own scene
    /// launch (a silent start) skips them. Until a launch on the track, an
    /// overdub into it or a project switch; never serialized.
    pub(crate) arrangement_held: std::collections::HashSet<crate::sequencer::TrackId>,
    /// The tracks armed for takes at the last `sync_take_arm_holds`, and
    /// those of them whose hold arming set (disarming ends it).
    pub(crate) take_armed: std::collections::HashSet<crate::sequencer::TrackId>,
    pub(crate) take_arm_holds: std::collections::HashSet<crate::sequencer::TrackId>,
    /// The preflighted song currently handed to the scheduler while
    /// `SongPlayback` is active; used to mirror row transitions control-side.
    pub active_runtime_song: Option<std::sync::Arc<crate::sequencer::RuntimeSong>>,
    /// Song-timeline beat corresponding to scheduler beat zero for the active
    /// playback. Capture uses the same offset so recorded events remain on
    /// the arrangement timeline after a mid-song start.
    pub active_song_start_beat: Option<f64>,
    /// Last row ordinal mirrored control-side (skips the duplicate initial
    /// `RowApplied` notice for the selected start row).
    pub song_mirrored_row: Option<usize>,
    /// Bumped whenever the control-side mirror repaints live state from a
    /// song row (row transitions, Back to Song). The reactive tick treats it
    /// like a pattern-epoch change so the Seq view follows the arrangement —
    /// the real pattern epoch must NOT bump mid-playback (it would
    /// invalidate the scheduler's in-flight lookahead window).
    pub song_row_mirror_epoch: u64,
    /// Bumped whenever a scene's bus/group values are recalled into
    /// `buses` ([`App::restore_bus_pattern_snapshot`]). The UI diffs it to
    /// refresh its shared bus copy, which the bus effect params read.
    pub bus_pattern_restore_epoch: u64,
    /// The non-destructive staging take while `ArrangementCapture` is active
    /// (docs/song-mode-spec.md 7.4/10.3). Owned by the control thread;
    /// `apply_pattern_launch` appends one lightweight event per audible
    /// launch.
    pub(crate) song_capture_take: Option<song_capture::SongCaptureTake>,
    /// The automation lanes shown under arrangement tracks.
    pub(crate) automation_lanes: automation_lane::AutomationLanes,
    /// The scene push gesture state shared by the live transport gesture
    /// and arrangement replay (epic eseq-vum0, `scene_push_lane`).
    /// Automated parameters set by hand while their automation played, with
    /// the value they hold until Back to Arrangement.
    pub(crate) automation_overrides:
        std::collections::HashMap<crate::macro_engine::ScopedParamTarget, f32>,
    pub(crate) scene_push_owner: scene_push_lane::ScenePushOwner,
    /// What `schedule_arrangement_params` last handed the scheduler.
    pub(crate) scheduled_arrangement_params: scene_push_lane::ScheduledParamsKey,
    /// True when the most recent arrangement capture failed to commit
    /// (overflow, normalization, validation). Cleared when the next capture
    /// starts. Read as `song.capture-failed` (the host kinds).
    pub song_capture_failed: bool,
    /// The actionable error for the most recent failed capture, read as
    /// `song.capture-error`.
    pub song_capture_error: Option<String>,
    /// The most recent song editing-primitive rejection, pushed as
    /// `song.edit-error` so the arrangement view can surface it (the
    /// step tile hides the global status line). Cleared by the next
    /// successful song edit.
    pub song_edit_error: Option<String>,
    /// In-flight take recording while `ArrangementCapture` is active (takes
    /// spec 8): armed-track note input retargets into detached pending
    /// chunks here; the capture stop-commit registers them as takes.
    pub(crate) take_recording: Option<take_recording::TakeRecordingSession>,
    /// Change counter for PROVISIONAL capture content
    /// (docs/realtime-arrangement-feedback-spec.md 3.3): bumped by the
    /// writers of pending take notes and captured launches, and when a
    /// capture take begins or ends (begin / discard / finish), and by
    /// nothing else. `song.pending-*` rebuilds its dots only when this (or
    /// the pool / scenes content the launches name, `pending_content_key`)
    /// moves, so a recording never invalidates the committed-lane caches
    /// per note. It is deliberately neither `committed_song_revision`
    /// (nothing is committed yet) nor `pool_content_revision` (slice 3's
    /// counter, for COMMITTED pool edits).
    pub pending_revision: u64,
    /// Set after project load: the loaded per-track record-arm flags in
    /// `graph.record_armed` must be pushed INTO the UI-shared arm vector
    /// (the per-tick sync runs the other way).
    pub record_arm_sync_pending: bool,
    /// Persistent arrangement clip selection (takes spec 16.6) — rule 1 of
    /// the sound-binding order. Timeline state, not view state: it survives
    /// view switches and transport and never decays implicitly.
    pub song_clip_selection: Option<sound_binding::SongClipSelection>,
    /// Persistent arrangement REGION selection
    /// (docs/arrangement-region-editing-spec.md 4.1) — a time x track
    /// rectangle. Rust-owned for the same reason as the clip selection: it
    /// survives view switches and buffer reloads, and the copy/paste/delete
    /// primitives read it directly. Mutually exclusive with the clip and
    /// scene-row selections.
    pub song_region_selection: Option<song_region::SongRegionSelection>,
    /// The open sound-palette overlay (takes spec §17.6): the track it was
    /// opened on and the referent its Apply/Fork gestures target. `None` =
    /// closed (`sound-palette.open` false).
    pub sound_palette_open: Option<(usize, sound_palette::PaletteTarget)>,
    /// Mirror of the arrangement edit cursor (region spec 5.3). The Lisp view
    /// owns the click gesture, but the Cmd-V seam lives in Rust and needs a
    /// paste target, so `seq-song-set-arr-cursor` reflects the cursor here
    /// alongside the region.
    pub arrangement_cursor_beat: f64,
    /// Track the cursor is parked on; -1 is the scene lane.
    pub arrangement_cursor_track: isize,
    /// Whether the arrangement view is on screen. The clip selection is
    /// DORMANT while it is not (takes spec 16.6): a take selected in the
    /// timeline must not keep owning the device panel after the user has
    /// switched to the Seq tab, where nothing shows what the panel is bound
    /// to. Returning to the arrangement re-binds to the same selection.
    pub(crate) arrangement_view_visible: bool,
    /// Per-track pinned session pattern for editing in `*piano-roll*` without
    /// launching/playing it (keyed by stable `TrackId`). Cleared when that
    /// track explicitly launches a clip or when scenes switch.
    pub(crate) session_clip_edit_focus: HashMap<crate::sequencer::TrackId, crate::sequencer::PatternId>,
    /// Per track, the non-scene source whose device state is currently
    /// loaded into the live mirror (takes spec 16.2). `None` = the mirror
    /// holds the effective scene pattern's devices, i.e. nothing is borrowed.
    pub(crate) loaded_sound_binding: Vec<Option<sound_binding::BoundSource>>,
    /// Per track, the last non-empty source rule 2 resolved under song
    /// playback. Gaps hold refs (takes spec §17.3): an empty span is *no
    /// events*, not *no sound*, so the binding retains this instead of
    /// resetting to the scene pattern between clips. Cleared when song
    /// playback stops being authoritative for the lane.
    pub(crate) song_held_sources: Vec<Option<sound_binding::BoundSource>>,
    /// Per track, whether the ENGINE currently reflects the loaded binding
    /// (takes spec 16.7). False while a non-audible clip is bound during song
    /// playback: the panel and the edit target move, the sound does not —
    /// the arrangement keeps playing what it was playing.
    pub(crate) sound_binding_monitored: Vec<bool>,
    /// Deferred edit-through target (takes spec 16.7): a device edit made
    /// during a coalescing drag records its pool pattern here and the
    /// gesture end re-preflights once, instead of per drag frame.
    pub(crate) pending_song_row_invalidation: Option<(usize, crate::sequencer::PatternId)>,
    /// Live preset browsing (palette Load Preset, the instrument header's
    /// preset menu): the instrument's or variant pad's values before the first
    /// previewed preset, restored on cancel or before the committing recorded
    /// load.
    pub preset_preview: Option<edit::PresetPreviewCheckpoint>,
    /// An open device-value drag has written values the scheduler snapshot
    /// does not hold yet. Sounding voices hear a drag through the direct
    /// engine push, but a sequenced trigger resolves its params from the
    /// snapshot, so the event loop republishes it at a bounded rate
    /// (`edit::publish_open_gesture_device_values`) instead of only when the
    /// gesture ends.
    pub(crate) gesture_scheduler_publish_pending: bool,
    pub(crate) last_gesture_scheduler_publish: Option<Instant>,
    /// An in-flight drag whose writes go straight to state, committed as one
    /// history entry when its gesture finishes: a process lane slider drag
    /// (the scene structure captured before its first write, see
    /// `edit::apply_process_lane_drag_steps`), a rack groove amount drag
    /// (Timing / Velocity / Random: the bus/group structure, see
    /// `edit::apply_rack_groove_amount_drag`) or a script note drag
    /// (kind-bindings spec §14, stage 7e: the focus steps, every frame
    /// rebuilt from them, see `edit::note_drag_frame`).
    pub(crate) pending_drag: Option<edit::PendingDrag>,
    /// Bumped by every undo and redo that replays an entry (the host kinds
    /// forget the note ids of a source a replay changed).
    pub history_replays: u64,
    /// Bumped by every focus step edit that commits, rolls back or writes a
    /// drag frame (`edit::FocusStepGesture`, the script note and focus step
    /// drags): a pinned source's pool writes move no other counter, so the
    /// host kinds re-read the piano roll's notes and steps when it moves.
    pub focus_step_edits: u64,
    /// Bumped whenever a track's loaded binding actually moves. The device
    /// panels are rebuilt from epochs, not polled, so swapping the mirror is
    /// invisible until this tells the reactive tick to republish them.
    pub sound_binding_epoch: usize,
    /// Where the Filter Table editor saves its assets; `None` is the user
    /// library (tests point it at scratch space).
    pub filter_table_save_dir: Option<std::path::PathBuf>,
}

struct RecordingHistoryTransaction {
    before: crate::sequencer::ProjectScenes,
    changed: bool,
}

/// Where a device sat, with no identity bound yet, when the registry
/// allocated one for it (its family and position then): what lets a reader
/// that keyed the unbound device by position carry it over to the new
/// identity (the host kinds' device instances), rather than guess by
/// position afterwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevicePlaceholder {
    AudioEffect {
        track: crate::sequencer::TrackId,
        slot: usize,
    },
    BusEffect {
        bus: crate::sequencer::BusId,
        slot: usize,
    },
    MidiEffect {
        track: crate::sequencer::TrackId,
        slot: usize,
    },
    RackSlot {
        track: crate::sequencer::TrackId,
        slot: usize,
    },
    /// `rack_slot` is the rack slot's position on `track` at the allocation.
    RackEffect {
        track: crate::sequencer::TrackId,
        rack_slot: usize,
        slot: usize,
    },
}

/// The stable identities of a project's devices: track chain effects, bus
/// effects, drum rack slots and their effects, MIDI effects. All come from
/// one allocator (`next_id`, advanced past every id bound), and an identity
/// is bound in at most one family: every `bind_*` refuses an id another
/// family holds, and a project load reallocates a persisted id two records
/// share (`Project::normalize_device_instances`). So a device's id is
/// unique across families, which the host kinds rely on (a track's devices
/// of every family share one key space).
#[derive(Clone, Default)]
pub struct DeviceIdentityRegistry {
    /// Moved by every change to the bindings below (an allocation, a bind,
    /// a clear), so a reader can tell when an id may have been bound.
    generation: u64,
    next_id: u64,
    /// Identity -> where its device sat unbound when it was allocated
    /// ([`DevicePlaceholder`]); only identities allocated for an existing
    /// unbound device have one.
    placeholders: HashMap<u64, DevicePlaceholder>,
    audio_effects: HashMap<(crate::sequencer::TrackId, usize), crate::sequencer::EffectInstanceId>,
    audio_effect_locations:
        HashMap<crate::sequencer::EffectInstanceId, (crate::sequencer::TrackId, usize)>,
    bus_audio_effects:
        HashMap<(crate::sequencer::BusId, usize), crate::sequencer::EffectInstanceId>,
    bus_audio_effect_locations:
        HashMap<crate::sequencer::EffectInstanceId, (crate::sequencer::BusId, usize)>,
    rack_audio_effects:
        HashMap<(crate::sequencer::RackSlotId, usize), crate::sequencer::EffectInstanceId>,
    rack_audio_effect_locations:
        HashMap<crate::sequencer::EffectInstanceId, (crate::sequencer::RackSlotId, usize)>,
    midi_effects: HashMap<(crate::sequencer::TrackId, usize), crate::sequencer::MidiFxInstanceId>,
    midi_effect_locations:
        HashMap<crate::sequencer::MidiFxInstanceId, (crate::sequencer::TrackId, usize)>,
    rack_slots: HashMap<(crate::sequencer::TrackId, usize), crate::sequencer::RackSlotId>,
    rack_slot_locations:
        HashMap<crate::sequencer::RackSlotId, (crate::sequencer::TrackId, usize)>,
}

impl DeviceIdentityRegistry {
    /// Moves whenever a binding may have changed (the host kinds' device
    /// sync re-reads device ids only then).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Where `id`'s device sat unbound when it was allocated, if it was
    /// allocated for an existing unbound device ([`DevicePlaceholder`]).
    pub fn placeholder(&self, id: u64) -> Option<DevicePlaceholder> {
        self.placeholders.get(&id).copied()
    }

    /// Allocate an identity for the unbound device at `placeholder`.
    fn allocate_for(&mut self, placeholder: DevicePlaceholder) -> u64 {
        let id = self.allocate();
        self.placeholders.insert(id, placeholder);
        id
    }

    /// The family other than `own` that holds `id`, if any (an identity is
    /// bound in at most one family).
    fn bound_elsewhere(&self, id: u64, own: DeviceFamily) -> Option<&'static str> {
        let effect = crate::sequencer::EffectInstanceId(id);
        [
            (
                DeviceFamily::AudioEffect,
                self.audio_effect_locations.contains_key(&effect),
            ),
            (
                DeviceFamily::BusEffect,
                self.bus_audio_effect_locations.contains_key(&effect),
            ),
            (
                DeviceFamily::RackEffect,
                self.rack_audio_effect_locations.contains_key(&effect),
            ),
            (
                DeviceFamily::MidiEffect,
                self.midi_effect_locations
                    .contains_key(&crate::sequencer::MidiFxInstanceId(id)),
            ),
            (
                DeviceFamily::RackSlot,
                self.rack_slot_locations
                    .contains_key(&crate::sequencer::RackSlotId(id)),
            ),
        ]
        .into_iter()
        .find(|(family, bound)| *bound && *family != own)
        .map(|(family, _)| family.label())
    }

    /// Refuse binding `ids` to `own` when another family holds one.
    fn check_unbound_elsewhere(
        &self,
        ids: impl IntoIterator<Item = u64>,
        own: DeviceFamily,
    ) -> Result<(), String> {
        for id in ids {
            if let Some(family) = self.bound_elsewhere(id, own) {
                return Err(format!(
                    "device instance {id} is already bound to a {family}"
                ));
            }
        }
        Ok(())
    }

    fn observe(&mut self, id: u64) {
        self.next_id = self.next_id.max(id);
    }
    fn allocate(&mut self) -> u64 {
        self.generation += 1;
        self.next_id = self.next_id.checked_add(1).expect("device instance id exhausted");
        self.next_id
    }

    pub(crate) fn allocate_effect_instance(&mut self) -> crate::sequencer::EffectInstanceId {
        crate::sequencer::EffectInstanceId(self.allocate())
    }

    pub(crate) fn audio_effect(
        &mut self,
        track: crate::sequencer::TrackId,
        slot: usize,
    ) -> crate::sequencer::EffectInstanceId {
        if let Some(id) = self.audio_effects.get(&(track, slot)).copied() {
            return id;
        }
        let id = crate::sequencer::EffectInstanceId(
            self.allocate_for(DevicePlaceholder::AudioEffect { track, slot }),
        );
        self.audio_effects.insert((track, slot), id);
        self.audio_effect_locations.insert(id, (track, slot));
        id
    }

    pub fn audio_effect_location(
        &self,
        id: crate::sequencer::EffectInstanceId,
    ) -> Option<(crate::sequencer::TrackId, usize)> {
        self.audio_effect_locations.get(&id).copied()
    }

    /// The stable identity bound to `track`'s effect chain slot `slot`, if
    /// one is (a read-only [`Self::audio_effect`]: never allocates).
    pub fn audio_effect_id(
        &self,
        track: crate::sequencer::TrackId,
        slot: usize,
    ) -> Option<crate::sequencer::EffectInstanceId> {
        self.audio_effects.get(&(track, slot)).copied()
    }

    pub(crate) fn audio_effect_chain(
        &mut self,
        track: crate::sequencer::TrackId,
        slots: impl IntoIterator<Item = usize>,
    ) -> Vec<crate::sequencer::EffectInstanceId> {
        slots
            .into_iter()
            .map(|slot| self.audio_effect(track, slot))
            .collect()
    }

    pub(crate) fn bind_audio_effect_chain(
        &mut self,
        track: crate::sequencer::TrackId,
        first_slot: usize,
        instances: &[crate::sequencer::EffectInstanceId],
    ) -> Result<(), String> {
        self.generation += 1;
        for id in instances {
            self.observe(id.0);
        }
        let end_slot = first_slot
            .checked_add(crate::lisp_host::MAX_CUSTOM_FX)
            .ok_or_else(|| "audio-effect chain range overflow".to_string())?;
        let retained = self
            .audio_effects
            .iter()
            .filter(|((owner, slot), _)| {
                *owner != track || *slot < first_slot || *slot >= end_slot
            })
            .map(|(location, id)| (*location, *id))
            .collect::<Vec<_>>();
        if instances.iter().enumerate().any(|(index, id)| instances[..index].contains(id)) {
            return Err("audio-effect chain contains a duplicate stable identity".to_string());
        }
        self.check_unbound_elsewhere(instances.iter().map(|id| id.0), DeviceFamily::AudioEffect)?;
        for id in instances {
            if let Some((owner, slot)) = self.audio_effect_locations.get(id).copied() {
                if owner != track || slot < first_slot || slot >= end_slot {
                    return Err(format!(
                        "audio-effect instance {} is already bound to another device",
                        id.0
                    ));
                }
            }
        }
        self.audio_effects.clear();
        self.audio_effect_locations.clear();
        for (location, id) in retained {
            self.audio_effects.insert(location, id);
            self.audio_effect_locations.insert(id, location);
        }
        for (offset, id) in instances.iter().copied().enumerate() {
            let location = (track, first_slot + offset);
            self.audio_effects.insert(location, id);
            self.audio_effect_locations.insert(id, location);
        }
        Ok(())
    }

    pub(crate) fn bus_audio_effect(
        &mut self,
        bus: crate::sequencer::BusId,
        slot: usize,
    ) -> crate::sequencer::EffectInstanceId {
        if let Some(id) = self.bus_audio_effects.get(&(bus, slot)).copied() {
            return id;
        }
        let id = crate::sequencer::EffectInstanceId(
            self.allocate_for(DevicePlaceholder::BusEffect { bus, slot }),
        );
        self.bus_audio_effects.insert((bus, slot), id);
        self.bus_audio_effect_locations.insert(id, (bus, slot));
        id
    }

    pub fn bus_audio_effect_location(
        &self,
        id: crate::sequencer::EffectInstanceId,
    ) -> Option<(crate::sequencer::BusId, usize)> {
        self.bus_audio_effect_locations.get(&id).copied()
    }

    /// The identity bound to `bus`'s effect slot `slot`, if one is (never
    /// allocates).
    pub fn bus_audio_effect_id(
        &self,
        bus: crate::sequencer::BusId,
        slot: usize,
    ) -> Option<crate::sequencer::EffectInstanceId> {
        self.bus_audio_effects.get(&(bus, slot)).copied()
    }

    pub(crate) fn bind_bus_audio_effect_chain(
        &mut self,
        bus: crate::sequencer::BusId,
        instances: &[crate::sequencer::EffectInstanceId],
    ) -> Result<(), String> {
        self.generation += 1;
        for id in instances {
            self.observe(id.0);
        }
        if instances.iter().enumerate().any(|(index, id)| instances[..index].contains(id)) {
            return Err("bus effect chain contains a duplicate stable identity".to_string());
        }
        self.check_unbound_elsewhere(instances.iter().map(|id| id.0), DeviceFamily::BusEffect)?;
        for id in instances {
            if let Some((owner, _)) = self.bus_audio_effect_locations.get(id).copied() {
                if owner != bus {
                    return Err(format!(
                        "effect instance {} is already bound to another bus",
                        id.0
                    ));
                }
            }
        }
        let retained = self
            .bus_audio_effects
            .iter()
            .filter(|((owner, _), _)| *owner != bus)
            .map(|(location, id)| (*location, *id))
            .collect::<Vec<_>>();
        self.bus_audio_effects.clear();
        self.bus_audio_effect_locations.clear();
        for (location, id) in retained {
            self.bus_audio_effects.insert(location, id);
            self.bus_audio_effect_locations.insert(id, location);
        }
        for (slot, id) in instances.iter().copied().enumerate() {
            self.bus_audio_effects.insert((bus, slot), id);
            self.bus_audio_effect_locations.insert(id, (bus, slot));
        }
        Ok(())
    }

    pub(crate) fn rack_audio_effect(
        &mut self,
        rack_slot: crate::sequencer::RackSlotId,
        slot: usize,
    ) -> crate::sequencer::EffectInstanceId {
        if let Some(id) = self.rack_audio_effects.get(&(rack_slot, slot)).copied() {
            return id;
        }
        let id = match self.rack_slot_locations.get(&rack_slot).copied() {
            Some((track, position)) => self.allocate_for(DevicePlaceholder::RackEffect {
                track,
                rack_slot: position,
                slot,
            }),
            None => self.allocate(),
        };
        let id = crate::sequencer::EffectInstanceId(id);
        self.rack_audio_effects.insert((rack_slot, slot), id);
        self.rack_audio_effect_locations.insert(id, (rack_slot, slot));
        id
    }

    pub fn rack_audio_effect_location(
        &self,
        id: crate::sequencer::EffectInstanceId,
    ) -> Option<(crate::sequencer::RackSlotId, usize)> {
        self.rack_audio_effect_locations.get(&id).copied()
    }

    /// The identity bound to effect slot `slot` of rack slot `rack_slot`,
    /// if one is (never allocates).
    pub fn rack_audio_effect_id(
        &self,
        rack_slot: crate::sequencer::RackSlotId,
        slot: usize,
    ) -> Option<crate::sequencer::EffectInstanceId> {
        self.rack_audio_effects.get(&(rack_slot, slot)).copied()
    }

    pub(crate) fn bind_rack_audio_effect_chain(
        &mut self,
        rack_slot: crate::sequencer::RackSlotId,
        instances: &[crate::sequencer::EffectInstanceId],
    ) -> Result<(), String> {
        self.generation += 1;
        for id in instances {
            self.observe(id.0);
        }
        if instances.iter().enumerate().any(|(index, id)| instances[..index].contains(id)) {
            return Err("rack-slot effect chain contains a duplicate stable identity".to_string());
        }
        self.check_unbound_elsewhere(instances.iter().map(|id| id.0), DeviceFamily::RackEffect)?;
        for id in instances {
            if let Some((owner, _)) = self.rack_audio_effect_locations.get(id).copied() {
                if owner != rack_slot {
                    return Err(format!(
                        "effect instance {} is already bound to another rack slot",
                        id.0
                    ));
                }
            }
        }
        let retained = self.rack_audio_effects.iter()
            .filter(|((owner, _), _)| *owner != rack_slot)
            .map(|(location, id)| (*location, *id))
            .collect::<Vec<_>>();
        self.rack_audio_effects.clear();
        self.rack_audio_effect_locations.clear();
        for (location, id) in retained {
            self.rack_audio_effects.insert(location, id);
            self.rack_audio_effect_locations.insert(id, location);
        }
        for (slot, id) in instances.iter().copied().enumerate() {
            self.rack_audio_effects.insert((rack_slot, slot), id);
            self.rack_audio_effect_locations.insert(id, (rack_slot, slot));
        }
        Ok(())
    }

    pub(crate) fn midi_effect(
        &mut self,
        track: crate::sequencer::TrackId,
        slot: usize,
    ) -> crate::sequencer::MidiFxInstanceId {
        if let Some(id) = self.midi_effects.get(&(track, slot)).copied() {
            return id;
        }
        let id = crate::sequencer::MidiFxInstanceId(
            self.allocate_for(DevicePlaceholder::MidiEffect { track, slot }),
        );
        self.midi_effects.insert((track, slot), id);
        self.midi_effect_locations.insert(id, (track, slot));
        id
    }

    pub fn midi_effect_location(
        &self,
        id: crate::sequencer::MidiFxInstanceId,
    ) -> Option<(crate::sequencer::TrackId, usize)> {
        self.midi_effect_locations.get(&id).copied()
    }

    /// The identity bound to `track`'s MIDI-FX slot `slot`, if one is
    /// (never allocates).
    pub fn midi_effect_id(
        &self,
        track: crate::sequencer::TrackId,
        slot: usize,
    ) -> Option<crate::sequencer::MidiFxInstanceId> {
        self.midi_effects.get(&(track, slot)).copied()
    }

    pub(crate) fn midi_effect_chain(
        &mut self,
        track: crate::sequencer::TrackId,
        slot_count: usize,
    ) -> Vec<crate::sequencer::MidiFxInstanceId> {
        (0..slot_count)
            .map(|slot| self.midi_effect(track, slot))
            .collect()
    }

    pub(crate) fn bind_midi_effect_chain(
        &mut self,
        track: crate::sequencer::TrackId,
        instances: &[crate::sequencer::MidiFxInstanceId],
    ) -> Result<(), String> {
        self.generation += 1;
        for id in instances {
            self.observe(id.0);
        }
        if instances.iter().enumerate().any(|(index, id)| instances[..index].contains(id)) {
            return Err("MIDI-FX chain contains a duplicate stable identity".to_string());
        }
        self.check_unbound_elsewhere(instances.iter().map(|id| id.0), DeviceFamily::MidiEffect)?;
        let retained = self
            .midi_effects
            .iter()
            .filter(|((owner, _), _)| *owner != track)
            .map(|(location, id)| (*location, *id))
            .collect::<Vec<_>>();
        for id in instances {
            if self
                .midi_effect_locations
                .get(id)
                .is_some_and(|(owner, _)| *owner != track)
            {
                return Err(format!(
                    "MIDI-FX instance {} is already bound to another track",
                    id.0
                ));
            }
        }
        self.midi_effects.clear();
        self.midi_effect_locations.clear();
        for (location, id) in retained {
            self.midi_effects.insert(location, id);
            self.midi_effect_locations.insert(id, location);
        }
        for (slot, id) in instances.iter().copied().enumerate() {
            let location = (track, slot);
            self.midi_effects.insert(location, id);
            self.midi_effect_locations.insert(id, location);
        }
        Ok(())
    }

    pub(crate) fn insert_midi_effect_identity(
        &mut self,
        track: crate::sequencer::TrackId,
        slot: usize,
        old_len: usize,
    ) -> Result<crate::sequencer::MidiFxInstanceId, String> {
        let mut instances = self.midi_effect_chain(track, old_len);
        let id = crate::sequencer::MidiFxInstanceId(self.allocate());
        instances.insert(slot.min(instances.len()), id);
        self.bind_midi_effect_chain(track, &instances)?;
        Ok(id)
    }

    pub(crate) fn remove_midi_effect_identity(
        &mut self,
        track: crate::sequencer::TrackId,
        slot: usize,
        old_len: usize,
    ) -> Result<crate::sequencer::MidiFxInstanceId, String> {
        let mut instances = self.midi_effect_chain(track, old_len);
        if slot >= instances.len() {
            return Err("MIDI-FX identity removal is out of range".to_string());
        }
        let removed = instances.remove(slot);
        self.bind_midi_effect_chain(track, &instances)?;
        Ok(removed)
    }

    pub(crate) fn move_midi_effect_identity(
        &mut self,
        track: crate::sequencer::TrackId,
        source: usize,
        target: usize,
        len: usize,
    ) -> Result<(), String> {
        let mut instances = self.midi_effect_chain(track, len);
        if source >= instances.len() || target >= instances.len() {
            return Err("MIDI-FX identity move is out of range".to_string());
        }
        let id = instances.remove(source);
        instances.insert(target, id);
        self.bind_midi_effect_chain(track, &instances)
    }

    pub(crate) fn rack_slot(
        &mut self,
        track: crate::sequencer::TrackId,
        slot: usize,
    ) -> crate::sequencer::RackSlotId {
        if let Some(id) = self.rack_slots.get(&(track, slot)).copied() {
            return id;
        }
        let id = crate::sequencer::RackSlotId(
            self.allocate_for(DevicePlaceholder::RackSlot { track, slot }),
        );
        self.rack_slots.insert((track, slot), id);
        self.rack_slot_locations.insert(id, (track, slot));
        id
    }

    pub fn rack_slot_location(
        &self,
        id: crate::sequencer::RackSlotId,
    ) -> Option<(crate::sequencer::TrackId, usize)> {
        self.rack_slot_locations.get(&id).copied()
    }

    /// The identity bound to `track`'s rack slot `slot`, if one is (never
    /// allocates).
    pub fn rack_slot_id(
        &self,
        track: crate::sequencer::TrackId,
        slot: usize,
    ) -> Option<crate::sequencer::RackSlotId> {
        self.rack_slots.get(&(track, slot)).copied()
    }

    pub(crate) fn bind_rack_slot(
        &mut self,
        track: crate::sequencer::TrackId,
        slot: usize,
        id: crate::sequencer::RackSlotId,
    ) -> Result<(), String> {
        self.generation += 1;
        self.observe(id.0);
        self.check_unbound_elsewhere([id.0], DeviceFamily::RackSlot)?;
        if let Some((owner, owner_slot)) = self.rack_slot_locations.get(&id).copied() {
            if owner != track || owner_slot != slot {
                return Err(format!("rack-slot instance {} is already bound", id.0));
            }
        }
        if let Some(previous) = self.rack_slots.insert((track, slot), id) {
            self.rack_slot_locations.remove(&previous);
        }
        self.rack_slot_locations.insert(id, (track, slot));
        Ok(())
    }

    pub(crate) fn clear_rack_track(&mut self, track: crate::sequencer::TrackId) {
        self.generation += 1;
        let removed = self.rack_slots.iter()
            .filter(|((owner, _), _)| *owner == track)
            .map(|(location, id)| (*location, *id))
            .collect::<Vec<_>>();
        for (location, rack_slot) in removed {
            self.rack_slots.remove(&location);
            self.rack_slot_locations.remove(&rack_slot);
            self.forget_rack_slot_effects(rack_slot);
        }
    }

    /// Forget the identities of rack slot `slot`'s audio effects.
    fn forget_rack_slot_effects(&mut self, slot: crate::sequencer::RackSlotId) {
        let effects = self
            .rack_audio_effects
            .iter()
            .filter(|((owner, _), _)| *owner == slot)
            .map(|(effect_location, id)| (*effect_location, *id))
            .collect::<Vec<_>>();
        for (effect_location, effect_id) in effects {
            self.rack_audio_effects.remove(&effect_location);
            self.rack_audio_effect_locations.remove(&effect_id);
        }
    }

    /// Re-key `track`'s rack slot identities by a positional edit: each
    /// keeps its identity at its new position, so no identity passes to
    /// another slot. Returns the identity of a deleted slot.
    fn shift_rack_slots(
        &mut self,
        track: crate::sequencer::TrackId,
        shift: crate::process::RackSlotShift,
    ) -> Option<crate::sequencer::RackSlotId> {
        self.generation += 1;
        let bound = self
            .rack_slots
            .iter()
            .filter(|((owner, _), _)| *owner == track)
            .map(|((_, at), id)| (*at, *id))
            .collect::<Vec<_>>();
        for (at, id) in &bound {
            self.rack_slots.remove(&(track, *at));
            self.rack_slot_locations.remove(id);
        }
        let mut removed = None;
        for (at, id) in bound {
            match shift.apply(at) {
                Some(moved) => {
                    self.rack_slots.insert((track, moved), id);
                    self.rack_slot_locations.insert(id, (track, moved));
                }
                None => removed = Some(id),
            }
        }
        removed
    }

    /// Forget `track`'s rack slot `slot` (a deleted slot) and its effects'
    /// identities; the slots after it keep theirs, each one position down.
    pub fn remove_rack_slot(&mut self, track: crate::sequencer::TrackId, slot: usize) {
        if let Some(id) = self.shift_rack_slots(track, crate::process::RackSlotShift::Removed(slot)) {
            self.forget_rack_slot_effects(id);
        }
    }

    /// A slot was inserted at `slot` on `track` (eseq-ka5t.9): the slots at
    /// and after it keep their identities one position down, and `slot`
    /// itself has none until first asked for.
    pub fn insert_rack_slot(&mut self, track: crate::sequencer::TrackId, slot: usize) {
        self.shift_rack_slots(track, crate::process::RackSlotShift::Inserted(slot));
    }

    pub(crate) fn clear_track(&mut self, track: crate::sequencer::TrackId) {
        self.generation += 1;
        let audio_effects = self.audio_effects.iter()
            .filter(|((owner, _), _)| *owner == track)
            .map(|(location, id)| (*location, *id))
            .collect::<Vec<_>>();
        for (location, id) in audio_effects {
            self.audio_effects.remove(&location);
            self.audio_effect_locations.remove(&id);
        }
        let midi_effects = self.midi_effects.iter()
            .filter(|((owner, _), _)| *owner == track)
            .map(|(location, id)| (*location, *id))
            .collect::<Vec<_>>();
        for (location, id) in midi_effects {
            self.midi_effects.remove(&location);
            self.midi_effect_locations.remove(&id);
        }
        self.clear_rack_track(track);
    }

    pub(crate) fn clear(&mut self) {
        self.generation += 1;
        self.placeholders.clear();
        self.audio_effects.clear();
        self.audio_effect_locations.clear();
        self.bus_audio_effects.clear();
        self.bus_audio_effect_locations.clear();
        self.rack_audio_effects.clear();
        self.rack_audio_effect_locations.clear();
        self.midi_effects.clear();
        self.midi_effect_locations.clear();
        self.rack_slots.clear();
        self.rack_slot_locations.clear();
    }
}

/// A [`DeviceIdentityRegistry`] family, for its cross-family check.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceFamily {
    AudioEffect,
    BusEffect,
    RackEffect,
    MidiEffect,
    RackSlot,
}

impl DeviceFamily {
    fn label(self) -> &'static str {
        match self {
            Self::AudioEffect => "track effect",
            Self::BusEffect => "bus effect",
            Self::RackEffect => "rack-slot effect",
            Self::MidiEffect => "MIDI effect",
            Self::RackSlot => "rack slot",
        }
    }
}

#[cfg(test)]
mod device_identity_registry_tests {
    use super::DeviceIdentityRegistry;
    use crate::effects::BUILTIN_SLOT_COUNT;
    use crate::sequencer::{BusId, EffectInstanceId, TrackId};

    #[test]
    fn persisted_device_identities_advance_future_allocation() {
        let mut registry = DeviceIdentityRegistry::default();
        registry.bind_audio_effect_chain(
            TrackId(1),
            BUILTIN_SLOT_COUNT,
            &[EffectInstanceId(100)],
        ).unwrap();

        let allocated = registry.bus_audio_effect(BusId::DEFAULT_A, 0);

        assert_eq!(allocated, EffectInstanceId(101));
    }

    /// An identity allocated for an unbound device records where the device
    /// sat (its family and position); one minted for a new device does not.
    #[test]
    fn allocations_for_unbound_devices_record_their_placeholder() {
        use super::DevicePlaceholder;
        let mut registry = DeviceIdentityRegistry::default();
        let track = TrackId(1);
        let ids = registry.midi_effect_chain(track, 2);
        assert_eq!(
            registry.placeholder(ids[1].0),
            Some(DevicePlaceholder::MidiEffect { track, slot: 1 })
        );
        let inserted = registry.insert_midi_effect_identity(track, 0, 2).unwrap();
        assert_eq!(registry.placeholder(inserted.0), None, "a new device");
        let rack_slot = registry.rack_slot(track, 3);
        let effect = registry.rack_audio_effect(rack_slot, 1);
        assert_eq!(
            registry.placeholder(effect.0),
            Some(DevicePlaceholder::RackEffect {
                track,
                rack_slot: 3,
                slot: 1
            })
        );
        let generation = registry.generation();
        registry.clear();
        assert!(registry.generation() > generation);
        assert_eq!(registry.placeholder(ids[1].0), None);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatternLaunchOutcome {
    pub token: Option<crate::quantized_launch::QuantizedLaunchToken>,
    pub target: PatternLaunchTarget,
    /// Non-transactional graph repair failures are reported without hiding
    /// the fact that project state was successfully launched.
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug)]
struct SceneMacroRuntime {
    origin_scene: usize,
    target_token: Option<crate::quantized_launch::QuantizedLaunchToken>,
    return_token: Option<crate::quantized_launch::QuantizedLaunchToken>,
    target_applied: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PatternLaunchError {
    SceneOutOfRange { scene: usize },
    EmptyTrackMask,
    TrackOutOfRange { track: usize },
    MissingSceneCell { scene: usize, track: usize },
    /// Manual launches are rejected while song playback is the launch
    /// authority (docs/song-mode-spec.md 7.3); surface
    /// `song_transport::MANUAL_LAUNCH_DURING_SONG_ERROR` to the user.
    SongPlaybackActive,
}

impl App {
    /// Central audible-launch seam (docs/song-mode-spec.md 8.1): every
    /// audible launch — UI, Lisp, MIDI, keyboard; immediate or quantized —
    /// flows through here. `audible_beats` is the scheduler-stamped deadline
    /// for quantized launches; `None` means "audible now" and the beat is
    /// read from the scheduler's rendered-beat clock at application time
    /// (spec 8.2, never snapped). Song capture observes successful launches
    /// here.
    pub fn apply_pattern_launch(
        &mut self,
        target: &PatternLaunchTarget,
    ) -> Result<PatternLaunchOutcome, PatternLaunchError> {
        self.apply_pattern_launch_at(target, None, false)
    }

    /// `mirror` marks the control-side mirror of a boundary launch the
    /// scheduler already applied audibly via its chunk split: identical
    /// state/graph work, but WITHOUT a pattern-epoch bump — a bump would
    /// drop the in-flight scheduled events (including the boundary step the
    /// split just scheduled), exactly like the song-row mirror
    /// (`apply_song_row_control`).
    fn apply_pattern_launch_at(
        &mut self,
        target: &PatternLaunchTarget,
        audible_beats: Option<f64>,
        mirror: bool,
    ) -> Result<PatternLaunchOutcome, PatternLaunchError> {
        // Publish the completed launch once, after the scene, graph bindings,
        // defaults and override pins agree. Intermediate captures are both
        // expensive and incomplete descriptions of the launched sound.
        let state = Arc::clone(&self.state);
        state.coalesce_publishes(|| self.apply_pattern_launch_inner(target, audible_beats, mirror))
    }

    fn apply_pattern_launch_inner(
        &mut self,
        target: &PatternLaunchTarget,
        audible_beats: Option<f64>,
        mirror: bool,
    ) -> Result<PatternLaunchOutcome, PatternLaunchError> {
        // Launch save-back seam (takes spec 17.10): the scene capture below
        // must persist base values, never an engaged macro override.
        self.debug_assert_no_macro_override_leak();
        let num_tracks = self.tracks.len();
        let scene = match target {
            PatternLaunchTarget::Scene { scene }
            | PatternLaunchTarget::SceneTracks { scene, .. } => Some(*scene),
            // Override launches and stops carry no scene: they launch a pool
            // pattern into (or silence) the lane without touching the cells.
            PatternLaunchTarget::TrackPattern { .. } | PatternLaunchTarget::TrackStop { .. } => {
                None
            }
        };
        if let Some(scene) = scene {
            if scene >= self.state.scene_count() {
                return Err(PatternLaunchError::SceneOutOfRange { scene });
            }
        }

        let sample_ids = match target {
            PatternLaunchTarget::Scene { scene } => {
                if *scene != self.state.current_scene_index() {
                    self.switch_bus_pattern(*scene);
                }
                let launched = if mirror {
                    self.state.launch_scene_mirror(
                        *scene,
                        num_tracks,
                        &self.graph.track_buffer_ids,
                        &self.graph.track_sample_rates,
                        &self.tracks,
                        &self.graph.track_instrument_types,
                    )
                } else {
                    self.state.launch_scene(
                        *scene,
                        num_tracks,
                        &self.graph.track_buffer_ids,
                        &self.graph.track_sample_rates,
                        &self.tracks,
                        &self.graph.track_instrument_types,
                    )
                };
                launched.ok_or(PatternLaunchError::SceneOutOfRange { scene: *scene })?
            }
            PatternLaunchTarget::SceneTracks { scene, tracks } => {
                if tracks.is_empty() {
                    return Err(PatternLaunchError::EmptyTrackMask);
                }
                if let Some(track) = tracks.iter().copied().find(|track| *track >= num_tracks) {
                    return Err(PatternLaunchError::TrackOutOfRange { track });
                }
                if let Some(track) = tracks
                    .iter()
                    .copied()
                    .find(|track| self.state.scene_track_pattern_id(*scene, *track).is_none())
                {
                    return Err(PatternLaunchError::MissingSceneCell {
                        scene: *scene,
                        track,
                    });
                }
                let launched = if mirror {
                    self.state.launch_scene_tracks_mirror(
                        *scene,
                        tracks,
                        num_tracks,
                        &self.graph.track_buffer_ids,
                        &self.graph.track_sample_rates,
                        &self.tracks,
                        &self.graph.track_instrument_types,
                    )
                } else {
                    self.state.launch_scene_tracks(
                        *scene,
                        tracks,
                        num_tracks,
                        &self.graph.track_buffer_ids,
                        &self.graph.track_sample_rates,
                        &self.tracks,
                        &self.graph.track_instrument_types,
                    )
                };
                if !launched {
                    return Err(PatternLaunchError::MissingSceneCell {
                        scene: *scene,
                        track: tracks[0],
                    });
                }
                self.state.effective_pattern_sample_ids(num_tracks)
            }
            PatternLaunchTarget::TrackPattern { track, pattern } => {
                if *track >= num_tracks {
                    return Err(PatternLaunchError::TrackOutOfRange { track: *track });
                }
                if !self.state.launch_track_pattern_with_epoch(
                    *track,
                    crate::sequencer::PatternId(*pattern),
                    num_tracks,
                    &self.graph.track_buffer_ids,
                    &self.graph.track_sample_rates,
                    &self.tracks,
                    &self.graph.track_instrument_types,
                    !mirror,
                ) {
                    return Err(PatternLaunchError::MissingSceneCell {
                        scene: self.state.current_scene_index(),
                        track: *track,
                    });
                }
                self.state.effective_pattern_sample_ids(num_tracks)
            }
            PatternLaunchTarget::TrackStop { track } => {
                if *track >= num_tracks {
                    return Err(PatternLaunchError::TrackOutOfRange { track: *track });
                }
                // The mirror of a scheduler-applied stop skips the epoch
                // bump, as the SceneTracks mirror does.
                let stopped = self.state.stop_track_lane(
                    *track,
                    num_tracks,
                    &self.graph.track_buffer_ids,
                    &self.graph.track_sample_rates,
                    &self.tracks,
                    &self.graph.track_instrument_types,
                    !mirror,
                );
                if !stopped {
                    return Err(PatternLaunchError::TrackOutOfRange { track: *track });
                }
                self.state.effective_pattern_sample_ids(num_tracks)
            }
        };

        self.graph_controller().apply_sample_ids(&sample_ids);
        let mut warnings = Vec::new();
        if let Err(error) = self
            .graph_controller()
            .sync_track_instrument_run_modes_from_live_state()
        {
            warnings.push(error);
        }
        if matches!(target, PatternLaunchTarget::Scene { .. }) {
            self.graph_controller().sync_current_pattern_mod_routes();
        }
        match target {
            PatternLaunchTarget::Scene { .. } => self.clear_all_session_clip_edit_focus(),
            PatternLaunchTarget::SceneTracks { tracks, .. } => {
                for &track in tracks {
                    self.clear_session_clip_edit_focus_for_track(track);
                }
            }
            PatternLaunchTarget::TrackPattern { track, .. }
            | PatternLaunchTarget::TrackStop { track } => {
                self.clear_session_clip_edit_focus_for_track(*track);
            }
        }
        self.push_all_restored_defaults();
        // Manual-override latch (takes spec 10, unified-transport rev 3):
        // EVERY manual launch is an override of the arrangement — playing or
        // stopped, empty arrangement included (user-decided: one gesture,
        // one meaning, always the lit indicator). Cleared only by Back to
        // Arrangement, a capture punch-out, or a project switch.
        {
            match target {
                PatternLaunchTarget::Scene { .. } => {
                    // A scene launch claims EVERY lane, takes included:
                    // "everyone play this scene" (takes spec 10, rev 5).
                    // Capture is no exception — the launch stops the take
                    // and the commit splices the scene over it from the
                    // launch beat onward, which is what the performer hears
                    // and sees. The earlier capture-time carve-out for take
                    // lanes left them unlatched but still repainted by
                    // `launch_scene`, so a track-owned lane carried the
                    // scene cell's devices into the stop save-back and
                    // poisoned the shared track sound (eseq-ut5j).
                    let claimed: Vec<usize> = (0..num_tracks.min(64)).collect();
                    self.state
                        .latch_song_manual_override(claimed.iter().copied());
                    // The scene identity (current scene, `current_pattern`
                    // atomic, bus pattern) is the performer's too: a later
                    // row mirror re-applying the row's scene there would
                    // audibly recall the row's bus/group fx and re-key every
                    // scene-indexed reactive binding while the latched lanes
                    // keep playing the performer's patterns. Audio tracks
                    // never latch, so a project of only those claims nothing.
                    if self.state.song_manual_latch_mask() != 0 {
                        self.state.latch_song_scene_override();
                    }
                    // Pin each claimed lane's override to the pattern it now
                    // plays (the launched scene's cell): the masked scene
                    // save-backs treat latched lanes as stale UNLESS the
                    // override pins a self-write, so without the pin,
                    // session-style editing on a stopped-but-latched scene
                    // would silently stop persisting.
                    for track in claimed {
                        self.state.pin_track_override_to_effective(track);
                    }
                }
                PatternLaunchTarget::SceneTracks { tracks, .. } => {
                    // `launch_scene_tracks` already pinned these lanes'
                    // overrides to the launched pattern ids.
                    self.state.latch_song_manual_override(tracks.iter().copied());
                }
                PatternLaunchTarget::TrackPattern { track, .. } => {
                    // `launch_track_pattern` already pinned the lane's
                    // override to the launched pattern id.
                    self.state.latch_song_manual_override([*track]);
                }
                PatternLaunchTarget::TrackStop { track } => {
                    // A stop is the performer's too. Its override is empty,
                    // so the masked save-backs skip the blanked lane as
                    // stale rather than writing silence into a cell.
                    self.state.latch_song_manual_override([*track]);
                }
            }
        }
        // A launch claims its tracks, so it ends their arrangement hold.
        match target {
            PatternLaunchTarget::Scene { .. } => {
                self.arrangement_held.clear();
                self.take_arm_holds.clear();
            }
            PatternLaunchTarget::SceneTracks { tracks, .. } => {
                for &track in tracks {
                    self.clear_arrangement_hold(track);
                }
            }
            PatternLaunchTarget::TrackPattern { track, .. }
            | PatternLaunchTarget::TrackStop { track } => self.clear_arrangement_hold(*track),
        }
        // Explicit scene/pattern launch clears any timeline clip selection on
        // the launched tracks so the devices panel immediately reflects the
        // launched scene/pattern's sound (track-sound spec §2.10).
        let clear_selection = match (self.song_clip_selection, target) {
            (Some(_), PatternLaunchTarget::Scene { .. }) => true,
            (Some(sel), PatternLaunchTarget::SceneTracks { tracks, .. }) => {
                tracks.contains(&sel.track)
            }
            (Some(sel), PatternLaunchTarget::TrackPattern { track, .. }) => sel.track == *track,
            _ => false,
        };
        // The setter resyncs the bindings itself; a launch that clears
        // nothing still resyncs, since the launched tracks' sounds moved.
        if !(clear_selection && self.set_song_clip_selection(None)) {
            self.sync_track_sound_bindings();
        }
        // Slice C capture observation (spec 8.1/10.3): record the audible
        // launch after it successfully applied. Cheap control-thread Vec
        // push; no-op unless an arrangement-capture take is active.
        // Immediate launches stamp the latency-compensated audible beat
        // from the audio-anchored record clock — the same clock live note
        // recording resolves against — so the captured row lands where the
        // performer HEARD the launch, not at the scheduler's rendered
        // frontier (that gap is the audio output latency, ~a 16th at
        // 120 BPM). Quantized launches keep their scheduler-stamped grid
        // deadline via `audible_beats`.
        let beat = audible_beats.unwrap_or_else(|| {
            self.state.record_beats_now()
        });
        self.record_song_capture_launch(target, beat);
        Ok(PatternLaunchOutcome {
            token: None,
            target: target.clone(),
            warnings,
        })
    }

    /// The manual-launch preamble: cancel pending quantized launches and end
    /// every scene macro, returning the targets the caller must send (after
    /// any remap it does first).
    fn reset_scene_launch_state(&mut self) -> Vec<crate::macro_engine::ScopedParamTarget> {
        let _ = self.state.quantized_launches().cancel_all();
        self.scene_macro_runtime.clear();
        let mut touched = self.macro_engine.release_all_scene_macros();
        touched.extend(self.macro_engine.end_scene_push());
        if self.scene_push_owner.is_live() {
            self.observe_scene_push(song_capture::ScenePushStep::End);
        }
        self.scene_push_owner = scene_push_lane::ScenePushOwner::Idle;
        touched
    }

    pub fn apply_manual_pattern_launch(
        &mut self,
        target: &PatternLaunchTarget,
    ) -> Result<PatternLaunchOutcome, PatternLaunchError> {
        // Spec 7.3: during song playback the song is the only launch
        // authority — manual launches from every source hit this wall.
        if self.manual_launch_rejection().is_some() {
            return Err(PatternLaunchError::SongPlaybackActive);
        }
        let state = Arc::clone(&self.state);
        state.coalesce_publishes(|| {
            let touched = self.reset_scene_launch_state();
            self.send_macro_targets(touched);
            self.apply_pattern_launch(target)
        })
    }

    /// A performer's unquantized launch while the transport plays. Hits the
    /// scheduler already handed to the audio thread play out as the old scene
    /// and the new one starts right after them: nothing in flight is dropped
    /// or rescheduled.
    ///
    /// - Song playback (Play always runs the arrangement; manual launches
    ///   latch): applied here as a mirror, without the pattern-epoch bump that
    ///   would drop the in-flight hits. The scheduler reads latched lanes from
    ///   the live snapshot every chunk, so it switches at its frontier.
    /// - Session playback: the scheduler applies it at its frontier (see
    ///   `SequencerState::schedule_live_pattern_launch`) and the control
    ///   thread mirrors it from `drain_due_pattern_launches`.
    ///
    /// `Ok(false)` when it cannot go live (stopped, or the target does not
    /// preflight): the caller applies it with `apply_manual_pattern_launch`.
    /// On `Ok(true)` the UI follows through `song_row_mirror_epoch`.
    pub fn try_queue_live_pattern_launch(
        &mut self,
        target: &PatternLaunchTarget,
    ) -> Result<bool, PatternLaunchError> {
        if self.manual_launch_rejection().is_some() {
            return Err(PatternLaunchError::SongPlaybackActive);
        }
        if !self.state.is_playing() {
            return Ok(false);
        }
        let song = self.song_playback_authority_active();
        if crate::scheduled_event::launch_trace_enabled() {
            eprintln!(
                "[launch] control-live-request target={target:?} song={song} rendered_beats={:.4}",
                self.state.scheduler_rendered_beats()
            );
        }
        // Preflight before the preamble, so a launch that falls back to
        // `apply_manual_pattern_launch` runs it once.
        // A clip launch replaces only its own track's pending one; the
        // others, and the scene macros, are not its to end.
        let clip_owner = match target {
            PatternLaunchTarget::TrackPattern { track, .. } => {
                Some(crate::quantized_launch::QuantizedLaunchOwner::TrackClip(*track as u32))
            }
            _ => None,
        };
        let snapshot = if song {
            None
        } else {
            match self.state.session_launch_snapshot(target) {
                Some(snapshot) => Some(snapshot),
                None => return Ok(false),
            }
        };
        let state = Arc::clone(&self.state);
        state.coalesce_publishes(|| {
            if let Some(owner) = clip_owner {
                let _ = self.state.quantized_launches().cancel_owner(owner);
            } else {
                let touched = self.reset_scene_launch_state();
                self.send_macro_targets(touched);
            }
            let Some(snapshot) = snapshot else {
                self.apply_pattern_launch_inner(target, None, true)?;
                // The scheduler re-adopts the lanes this switched (it reads
                // latched lanes live, so nothing else tells it).
                match target {
                    PatternLaunchTarget::Scene { .. } => {
                        self.state.bump_track_launch_generations(0..self.tracks.len())
                    }
                    PatternLaunchTarget::SceneTracks { tracks, .. } => {
                        self.state.bump_track_launch_generations(tracks.iter().copied())
                    }
                    PatternLaunchTarget::TrackPattern { track, .. }
                    | PatternLaunchTarget::TrackStop { track } => {
                        self.state.bump_track_launch_generations([*track])
                    }
                }
                self.state.publish_transport_only();
                self.song_row_mirror_epoch += 1;
                return Ok(true);
            };
            if self
                .state
                .schedule_live_pattern_launch(
                    target.clone(),
                    clip_owner.unwrap_or(crate::quantized_launch::QuantizedLaunchOwner::Transport),
                    snapshot,
                )
                .is_err()
            {
                // A full request channel launches immediately; the
                // preamble already ran.
                self.apply_pattern_launch(target)?;
                self.song_row_mirror_epoch += 1;
            }
            Ok(true)
        })
    }

    pub fn drain_due_pattern_launches(
        &mut self,
    ) -> Vec<Result<PatternLaunchOutcome, PatternLaunchError>> {
        // Belt-and-braces for spec 7.3: the song start flow cancels pending
        // quantized launches and scheduling is gated, but any launch that
        // still becomes due during song playback is dropped, not applied.
        if self.manual_launch_rejection().is_some() {
            let _ = self.state.quantized_launches().cancel_all();
            let _ = self.state.quantized_launches().drain_valid_due();
            return Vec::new();
        }
        let due = self.state.quantized_launches().drain_valid_due();
        due.into_iter()
            .map(
                |DuePatternLaunch {
                     token,
                     target,
                     deadline_beats,
                     scheduler_applied,
                 }| {
                    // Quantized launches capture the scheduler-stamped
                    // audible boundary, not the drain time (spec 8.3).
                    // Scheduler-applied boundary launches are mirrored
                    // without an epoch bump; the acknowledgement lets the
                    // scheduler drop its snapshot override — sent even on a
                    // failed mirror so the override never leaks.
                    if crate::scheduled_event::launch_trace_enabled() {
                        eprintln!(
                            "[launch] control-mirror token={token} target={target:?} deadline_beats={deadline_beats:.4} scheduler_applied={scheduler_applied} epoch_before={}",
                            self.state.transport.pattern_epoch.load(std::sync::atomic::Ordering::Relaxed)
                        );
                    }
                    let result = self
                        .apply_pattern_launch_at(&target, Some(deadline_beats), scheduler_applied)
                        .map(|mut outcome| {
                            self.note_scene_macro_launch_applied(token);
                            outcome.token = Some(token);
                            outcome
                        });
                    if crate::scheduled_event::launch_trace_enabled() {
                        eprintln!(
                            "[launch] control-mirror-done token={token} ok={} epoch_after={}",
                            result.is_ok(),
                            self.state.transport.pattern_epoch.load(std::sync::atomic::Ordering::Relaxed)
                        );
                    }
                    if scheduler_applied {
                        let _ = self.state.quantized_launches().acknowledge_mirror(token);
                        if result.is_err() {
                            // The scene it adopted never publishes; drop the
                            // expectation so nothing keeps waiting for it.
                            let _ = self.state.quantized_launches().cancel_token(token);
                        }
                        if result.is_ok() {
                            // No pattern-epoch bump on the mirror, so the UI's
                            // epoch-keyed pattern resync (scene number, step
                            // grids, device panels) rides the mirror-epoch
                            // seam song rows use (reactive_tick).
                            self.song_row_mirror_epoch += 1;
                        }
                    }
                    result
                },
            )
            .collect()
    }

    fn note_scene_macro_launch_applied(
        &mut self,
        token: crate::quantized_launch::QuantizedLaunchToken,
    ) {
        let mut completed_return = None;
        for (id, runtime) in &mut self.scene_macro_runtime {
            if runtime.target_token == Some(token) {
                runtime.target_token = None;
                runtime.target_applied = true;
            }
            if runtime.return_token == Some(token) {
                completed_return = Some(*id);
            }
        }
        if let Some(id) = completed_return {
            self.scene_macro_runtime.remove(&id);
            let touched = self.macro_engine.release(id);
            self.send_macro_targets(touched);
        }
    }

    pub fn handle_scene_reordered(&mut self, source: usize, target: usize) {
        if source == target {
            return;
        }
        let touched = self.reset_scene_launch_state();
        self.macro_engine
            .remap_scene_targets_after_move(source, target);
        self.send_macro_targets(touched);
    }

    pub fn handle_scene_deleted(&mut self, deleted: usize) {
        let touched = self.reset_scene_launch_state();
        self.macro_engine
            .remap_scene_targets_after_delete(deleted, self.state.scene_count());
        self.send_macro_targets(touched);
    }

    pub fn next_track_color(&self) -> TrackColor {
        TrackColor::next_for_existing(&self.track_colors)
    }

    pub fn push_next_track_color(&mut self) {
        let color = self.next_track_color();
        self.track_colors.push(color);
    }

    pub fn push_default_track_collapsed(&mut self) {
        self.track_collapsed.push(false);
    }

    pub fn set_track_color(&mut self, track: usize, color: TrackColor) {
        self.normalize_track_colors();
        if let Some(slot) = self.track_colors.get_mut(track) {
            *slot = color.clamped();
        }
    }

    pub fn normalize_track_name_authorship(&mut self) {
        self.track_name_user_authored.truncate(self.tracks.len());
        self.track_name_user_authored.resize(self.tracks.len(), false);
    }

    pub fn set_automatic_track_name(&mut self, track: usize, name: String) {
        self.normalize_track_name_authorship();
        if !self.track_name_user_authored.get(track).copied().unwrap_or(false) {
            if let Some(current) = self.tracks.get_mut(track) {
                *current = name;
            }
        }
    }

    pub fn normalize_track_colors(&mut self) {
        self.track_colors.truncate(self.tracks.len());
        while self.track_colors.len() < self.tracks.len() {
            self.push_next_track_color();
        }
    }

    pub fn normalize_track_collapsed(&mut self) {
        self.track_collapsed.truncate(self.tracks.len());
        while self.track_collapsed.len() < self.tracks.len() {
            self.push_default_track_collapsed();
        }
    }

    pub fn set_track_collapsed(&mut self, track: usize, collapsed: bool) {
        self.normalize_track_collapsed();
        if let Some(slot) = self.track_collapsed.get_mut(track) {
            *slot = collapsed;
        }
    }

    pub fn replace_track_collapsed(&mut self, collapsed: Vec<bool>) {
        self.track_collapsed = collapsed;
        self.normalize_track_collapsed();
    }

    pub fn normalize_rack_selected_slots(&mut self) {
        self.rack_selected_slots.truncate(self.tracks.len());
        while self.rack_selected_slots.len() < self.tracks.len() {
            self.rack_selected_slots.push(0);
        }
    }

    pub fn rack_selected_slot(&self, track: usize, slot_count: usize) -> usize {
        if slot_count == 0 {
            return 0;
        }
        self.rack_selected_slots
            .get(track)
            .copied()
            .unwrap_or(0)
            .min(slot_count - 1)
    }

    pub fn set_rack_selected_slot(&mut self, track: usize, slot_idx: usize) {
        self.normalize_rack_selected_slots();
        if let Some(selected) = self.rack_selected_slots.get_mut(track) {
            *selected = slot_idx;
        }
    }

    /// Select a physical rack slot while preserving each rack routing mode's
    /// selection identity: a rack selects by slot index.
    pub fn select_rack_slot(
        &mut self,
        track: usize,
        rack: &RackTrackSnapshot,
        slot_idx: usize,
    ) -> bool {
        if rack.slots.get(slot_idx).is_none() {
            return false;
        }
        self.set_rack_selected_slot(track, slot_idx);
        true
    }

    pub fn selected_rack_slot_index_for_rack(
        &self,
        track: usize,
        rack: &RackTrackSnapshot,
    ) -> Option<usize> {
        (!rack.slots.is_empty()).then(|| self.rack_selected_slot(track, rack.slots.len()))
    }

    pub fn submit_sample_analysis(&self, loaded: &crate::instruments::sampler::LoadedSample) {
        self.sample_analysis.submit(AnalysisJob::new(
            loaded.buffer_id,
            Arc::new(loaded.mono_samples.clone()),
            loaded.sample_rate,
        ));
    }

    pub fn reset_sampler_bpm_for_analysis(&self, track: usize) {
        if let Some(slot) = self.state.pattern.instrument_slots.get(track) {
            slot.defaults.set(11, 120.0);
        }
    }

    pub fn publish_sampler_analysis_runtime(&self, track: usize) {
        let Some(&buffer_id) = self.graph.track_buffer_ids.get(track) else {
            return;
        };
        let edits = self
            .state
            .pattern
            .instrument_slots
            .get(track)
            .and_then(|slot| slot.sampler_slice_edits.read().unwrap().clone());
        let edits = self.sampler_slice_edits_for_track(track, edits.as_ref());
        self.publish_sampler_analysis_pool_runtime(track, buffer_id, edits);
    }

    pub fn publish_sampler_analysis_pool_runtime(
        &self,
        pool: usize,
        buffer_id: i32,
        edits: Option<&crate::analysis::SamplerSliceEdits>,
    ) {
        use std::sync::atomic::Ordering;

        let runtime = &self.state.runtime;
        let Some(buffer_id_cell) = runtime.sampler_analysis_buffer_ids.get(pool) else {
            return;
        };
        buffer_id_cell.store(buffer_id as u32, Ordering::Release);
        match self.sample_analysis.cache().get(buffer_id) {
            Some(entry) => match entry.as_ref() {
                crate::analysis::AnalysisEntry::Pending => {
                    runtime.sampler_analysis_status[pool].store(1, Ordering::Release);
                    runtime.sampler_onset_ptr_lo[pool].store(0, Ordering::Release);
                    runtime.sampler_onset_ptr_hi[pool].store(0, Ordering::Release);
                }
                crate::analysis::AnalysisEntry::Ready(result) => {
                    runtime.sampler_analysis_bpm[pool]
                        .store(result.bpm.to_bits(), Ordering::Release);
                    if pool < crate::sequencer::MAX_TRACKS {
                        if let Some(slot) = self.state.pattern.instrument_slots.get(pool) {
                            if (slot.defaults.get(11) - 120.0).abs() < 0.001 && result.bpm > 0.0 {
                                slot.defaults.set(11, result.bpm.clamp(20.0, 400.0));
                            }
                        }
                    }
                    if let Some(table) = self
                        .sample_analysis
                        .cache()
                        .table_for_pool(pool, buffer_id, edits)
                    {
                        let (lo, hi) = crate::analysis::pack_ptr(Arc::as_ptr(&table));
                        runtime.sampler_onset_ptr_lo[pool].store(lo.to_bits(), Ordering::Release);
                        runtime.sampler_onset_ptr_hi[pool].store(hi.to_bits(), Ordering::Release);
                    }
                    runtime.sampler_analysis_status[pool].store(2, Ordering::Release);
                }
                crate::analysis::AnalysisEntry::Failed(_) => {
                    runtime.sampler_analysis_status[pool].store(3, Ordering::Release);
                    runtime.sampler_onset_ptr_lo[pool].store(0, Ordering::Release);
                    runtime.sampler_onset_ptr_hi[pool].store(0, Ordering::Release);
                }
            },
            None => {
                runtime.sampler_analysis_status[pool].store(0, Ordering::Release);
                runtime.sampler_onset_ptr_lo[pool].store(0, Ordering::Release);
                runtime.sampler_onset_ptr_hi[pool].store(0, Ordering::Release);
            }
        }
    }

    pub fn publish_all_sampler_analysis_runtime(&self) {
        for track in 0..self.graph.track_buffer_ids.len() {
            self.publish_sampler_analysis_runtime(track);
        }
        let snapshot = self.state.latest_scheduler_snapshot();
        for (track_idx, track) in snapshot.tracks.iter().enumerate() {
            let Some(rack) = track.rack_track.as_ref() else {
                continue;
            };
            for (slot_idx, slot) in rack.slots.iter().enumerate() {
                let (Some(pool), Some(sample)) = (
                    crate::sequencer::rack_slot_pool_index(track_idx, slot_idx),
                    slot.sample_id.as_ref(),
                ) else {
                    continue;
                };
                self.publish_sampler_analysis_pool_runtime(
                    pool,
                    sample.0,
                    self.sampler_slice_edits_for_sample(
                        slot.instrument_slot.sampler_slice_edits.as_ref(),
                        sample.0,
                        &sample.1,
                    ),
                );
            }
        }
    }

    pub fn capture_bus_pattern_snapshot(&self) -> Vec<BusPatternSnapshot> {
        self.buses
            .iter()
            .map(|bus| BusPatternSnapshot {
                id: bus.id,
                output: bus.output,
                effect_plocks: bus
                    .effect_slots
                    .iter()
                    .map(|slot| slot.plocks.to_vec())
                    .collect(),
                effect_defaults: bus
                    .effect_slots
                    .iter()
                    .map(|slot| slot.defaults.clone())
                    .collect(),
            })
            .collect()
    }

    pub fn restore_bus_pattern_snapshot(&mut self, snapshot: &[BusPatternSnapshot]) {
        self.bus_pattern_restore_epoch += 1;
        for bus in &mut self.buses {
            bus.output = snapshot.iter().find(|saved| saved.id == bus.id)
                .map(|saved| saved.output).unwrap_or_default();
        }
        self.normalize_bus_output_routing();
        for bus in &mut self.buses {
            let Some(saved) = snapshot.iter().find(|saved| saved.id == bus.id) else {
                for slot in &mut bus.effect_slots {
                    slot.plocks.clear();
                    slot.plock_param_ids.clear();
                }
                continue;
            };
            let descriptors = &bus.effect_descriptors;
            for (slot_idx, slot) in bus.effect_slots.iter_mut().enumerate() {
                // Recall per-scene base parameter values. Legacy snapshots (and
                // slots missing from the saved set) carry no defaults, so the
                // slot's current values are left untouched.
                if let Some(saved_defaults) = saved.effect_defaults.get(slot_idx) {
                    for (param_idx, value) in saved_defaults.iter().copied().enumerate() {
                        if param_idx < slot.defaults.len() {
                            let restored = restored_bus_effect_default(
                                descriptors.get(slot_idx),
                                param_idx,
                                value,
                            );
                            slot.defaults[param_idx] = restored;
                        }
                    }
                    // A scene saved before the effect grew params (Space Echo's
                    // appended spring block) stores a shorter vector. Those
                    // params take the descriptor default here, so a value set
                    // in one scene does not leak into every scene that never
                    // stored one.
                    if !saved_defaults.is_empty() {
                        if let Some(desc) = descriptors.get(slot_idx) {
                            for param_idx in saved_defaults.len()..slot.defaults.len() {
                                if let Some(param) = desc.params.get(param_idx) {
                                    slot.defaults[param_idx] = param.default;
                                }
                            }
                        }
                    }
                }
                let Some(saved_plocks) = saved.effect_plocks.get(slot_idx) else {
                    slot.plocks.clear();
                    slot.plock_param_ids.clear();
                    continue;
                };
                let param_count = slot.num_params as usize;
                slot.plocks = saved_plocks.iter().take(MAX_STEPS)
                    .map(|row| row.iter().copied().take(param_count).enumerate().map(|(param_idx, value)| {
                        value.map(|value| restored_bus_effect_default(descriptors.get(slot_idx), param_idx, value))
                    }).collect())
                    .collect();
                slot.rebuild_lock_param_ids();
            }
        }
        self.publish_bus_effect_runtime();
        // Push the recalled base values to the live audio nodes so the scene's
        // effect settings take immediately.
        for bus_idx in 0..self.buses.len() {
            let slot_count = self.buses[bus_idx].effect_slots.len();
            for slot_idx in 0..slot_count {
                self.push_bus_effect_slot_defaults(bus_idx, slot_idx);
            }
        }
        self.graph_controller().apply_all_bus_output_routing();
        self.push_solo_mutes();
    }

    pub fn save_current_bus_pattern(&self) {
        self.state
            .save_current_bus_pattern_snapshot(self.capture_bus_pattern_snapshot());
    }

    pub fn ensure_bus_pattern_bank_len(&mut self, len: usize) {
        let default_snapshot = self.capture_bus_pattern_snapshot();
        self.state
            .ensure_bus_pattern_repository_len(len, &default_snapshot);
    }

    pub fn switch_bus_pattern(&mut self, new_idx: usize) {
        self.save_current_bus_pattern();
        let default_snapshot = self.capture_bus_pattern_snapshot();
        let snapshot = self
            .state
            .bus_pattern_snapshot_or_default(new_idx, &default_snapshot);
        self.restore_bus_pattern_snapshot(&snapshot);
    }

    pub fn clone_bus_pattern_from_to(&mut self, source_idx: usize, new_idx: usize) {
        self.save_current_bus_pattern();
        let default_snapshot = self.capture_bus_pattern_snapshot();
        let source = self
            .state
            .clone_bus_pattern_snapshot(source_idx, new_idx, &default_snapshot);
        self.restore_bus_pattern_snapshot(&source);
    }

    pub fn delete_bus_pattern_at(&mut self, deleted_idx: usize, new_idx: usize) {
        let default_snapshot = self.capture_bus_pattern_snapshot();
        let snapshot =
            self.state
                .delete_bus_pattern_snapshot(deleted_idx, new_idx, &default_snapshot);
        self.restore_bus_pattern_snapshot(&snapshot);
    }

    /// Publishes drum rack v2 choke assignments into the lock-free per-track
    /// runtime table the audio thread reads when a pad triggers
    /// (docs/drum-rack-v2-spec.md, "Trigger routing"). Choke lives on the pad
    /// list, but the audio thread only ever knows track indices, so the pad
    /// map is flattened here: every member track backing a pad with a choke
    /// group gets the packed (group id, choke group) key, everything else
    /// gets 0. Call after any change to group membership or a pad's choke.
    /// Republishing is a clear-then-write over the whole table: a hit landing
    /// inside that window simply doesn't choke, which is inaudible next to the
    /// edit that caused it.
    pub fn publish_rack_choke_runtime(&self) {
        use std::sync::atomic::Ordering;
        // Rack membership rides along: every site that republishes choke keys
        // is a group-topology change, which is exactly when rack-owned graph
        // sequencers' member routes need re-resolving.
        self.state.set_rack_memberships(self.rack_memberships());
        // Rack grooves ride the same funnel: every rack config edit (groove
        // pick, amounts, pad notes, extraction) and every membership change
        // lands here, so the scheduler's per-track groove table is rebuilt
        // exactly when it can change (docs/rack-groove-spec.md). Clips with
        // their own groove publish a variant each; scenes pick among them by
        // the clip they point at, so a clip launch needs no republish.
        self.state.set_rack_groove_variants(self.rack_groove_variants());
        // Pad variants ride the same funnel: every pad edit (add, move,
        // value change) and every membership change lands here
        // (docs/rack-pad-variants-spec.md §3.3).
        self.state.set_rack_pad_variants(self.rack_pad_variant_runtime());
        let keys = &self.state.runtime.rack_choke_keys;
        for key in keys.iter() {
            key.store(0, Ordering::Release);
        }
        for group in &self.groups {
            let Some(rack) = group.rack.as_ref() else {
                continue;
            };
            for (pad_idx, pad) in rack.pads.iter().enumerate() {
                // The runtime choke key is per member track: a member chokes
                // by its plain pad's group, whatever its variants say.
                if !pad.is_plain() {
                    continue;
                }
                let Some(choke) = rack.choke_group(pad_idx) else {
                    continue;
                };
                let Some(track) = group.members.get(pad.member).copied() else {
                    continue;
                };
                let Some(slot) = keys.get(track) else {
                    continue;
                };
                slot.store(
                    crate::sequencer::rack_choke_key(group.id, choke),
                    Ordering::Release,
                );
            }
        }
    }

    /// Every rack member's variant pads as the sequencer state mirrors them:
    /// member track, variant id and values by param name. Plain pads layer
    /// nothing and are left out.
    pub(crate) fn rack_pad_variant_runtime(
        &self,
    ) -> Vec<crate::sequencer::pad_variants::RackPadVariantRuntime> {
        let mut out = Vec::new();
        for group in &self.groups {
            let Some(rack) = group.rack.as_ref() else {
                continue;
            };
            for pad in rack.pads.iter().filter(|pad| !pad.is_plain()) {
                let Some(track) = group.members.get(pad.member).copied() else {
                    continue;
                };
                out.push(crate::sequencer::pad_variants::RackPadVariantRuntime {
                    track,
                    variant: pad.variant,
                    values: pad
                        .values
                        .iter()
                        .map(|(name, value)| (name.clone(), *value))
                        .collect(),
                });
            }
        }
        out
    }

    pub fn publish_bus_effect_runtime(&self) {
        let runtime = self
            .buses
            .iter()
            .filter_map(|bus| {
                self.graph
                    .bus_node_ids
                    .iter()
                    .find(|nodes| nodes.id == bus.id)?;
                let mut effect_slots = bus.effect_slots.clone();
                for (slot_idx, slot) in effect_slots.iter_mut().enumerate() {
                    let count = (slot.num_params as usize).min(slot.defaults.len());
                    for param_idx in 0..count {
                        let Some(key) =
                            bus_effect_param_macro_key(bus.id, slot_idx, slot, param_idx)
                        else {
                            continue;
                        };
                        slot.defaults[param_idx] = self
                            .macro_engine
                            .effective_value(&key, slot.defaults[param_idx]);
                    }
                }
                Some(BusEffectRuntimeState {
                    id: bus.id,
                    effect_slots,
                })
            })
            .collect();
        *self.graph.bus_effect_runtime.lock().unwrap() = Arc::new(runtime);
    }

    pub fn new(
        state: Arc<SequencerState>,
        lg: LiveGraphPtr,
        sample_rate: u32,
        buses: AudioBuses,
        master_recorder: Arc<MasterRecorder>,
        keyboard_tx: std::sync::mpsc::Sender<crate::sequencer::LiveInputEvent>,
    ) -> Self {
        let has_tracks = state.active_track_count() > 0;
        let focused_region = if has_tracks {
            Region::Cirklon
        } else {
            Region::Sidebar
        };
        let sidebar_mode = if has_tracks {
            SidebarMode::Audition
        } else {
            SidebarMode::InstrumentPicker
        };
        let sidebar_tab = if has_tracks {
            SidebarTab::Tools
        } else {
            SidebarTab::Sounds
        };
        let (provider_state, catalog_error) = match AgentProviderState::from_env() {
            Ok(state) => (state, None),
            Err(error) => {
                eprintln!("[agent] {error}");
                (
                    AgentProviderState {
                        selected_provider: crate::agent::providers::AgentProviderKind::OpenAi,
                        providers: Vec::new(),
                    },
                    Some(error),
                )
            }
        };
        let load_error = catalog_error.or_else(|| AgentToolRuntime::load_default().err());

        let mut app = Self {
            state,
            track_registry: crate::sequencer::TrackRegistry::default(),
            device_registry: DeviceIdentityRegistry::default(),
            history: history::UndoManager::default(),
            effect_clipboard: None,
            macro_engine: crate::macro_engine::MacroEngine::default(),
            #[cfg(debug_assertions)]
            macro_base_shadow: std::sync::Mutex::new(HashMap::new()),
            scene_macro_runtime: HashMap::new(),
            tracks: Vec::new(),
            track_name_user_authored: Vec::new(),
            track_colors: Vec::new(),
            track_collapsed: Vec::new(),
            buses: BusChannelState::default_buses(),
            groups: Vec::new(),
            track_order: Vec::new(),
            grooves: Vec::new(),
            instances: crate::project::ProjectInstances::default(),
            mixer_control_holds: crate::mixer_control::MixerControlHolds::default(),
            voice_pool_runtime: voice_pool::VoicePoolRuntime::default(),
            combo_lane: combo_lane::ComboLaneDriver::default(),
            sampler_paths: Vec::new(),
            audio_players: Default::default(),
            audio_tracks: Default::default(),
            audio_input: Default::default(),
            audio_clips: Default::default(),
            pattern_clip_clipboard: None,
            rack_selected_slots: Vec::new(),
            sample_path_registry: HashMap::new(),
            sample_buffer_path_registry: HashMap::new(),
            blank_sample_buffers: HashSet::new(),
            import_samples: Default::default(),
            current_project_name: None,
            project_saves: Default::default(),
            ui: UiState {
                cursor_step: 0,
                cursor_track: 0,
                active_param: StepParam::Velocity,
                input_mode: InputMode::Normal,
                value_buffer: String::new(),
                selection_anchor: None,
                track_selection_anchor: None,
                track_drag_anchor: None,
                step_drag_anchor: None,
                visual_steps: HashSet::new(),
                should_quit: false,
                focused_region,
                sidebar_tab,
                sidebar_mode,
                params_column: 1,
                tools_cursor: 0,
                tools_scroll_offset: 0,
                effect_tab: EffectTab::Slot(0),
                effect_tab_cursor: 0,
                effect_param_cursor: 0,
                effect_scroll_offset: 0,
                dropdown_open: false,
                dropdown_cursor: 0,
                track_param_dropdown: false,
                last_step_click: None,
                last_x_press: None,
                pattern_clone_pending: false,
                pattern_page: 0,
                pattern_btn_layout: Vec::new(),
                page_btn_layout: Vec::new(),
                bpm_entry: false,
                reverb_param_cursor: 0,
                reverb_size: 0.2,
                reverb_brightness: 0.8,
                reverb_replace: 0.3,
                recording: false,
                keyboard_octave: 0,
                held_notes: Vec::new(),
                piano_notes: Vec::new(),
                piano_last_step: usize::MAX,
                piano_last_track: usize::MAX,
                piano_lo: -12,
                follow_override_until: None,
                instrument_picker_cursor: 0,
                instrument_param_cursor: 0,
                synth_scroll_offset: 0,
                mod_param_cursor: 0,
                mod_scroll_offset: 0,
                source_param_cursor: 0,
                source_scroll_offset: 0,
                preset_prompt_kind: PresetPromptKind::SaveNew,
                param_mouse_drag: None,
                step_clipboard: None,
                master_recording: false,
                sidebar_search_focused: false,
            },
            editor: EditorState {
                pending_editor: None,
                pending_compile: None,
                pending_project_load: None,
                dylib_cache: DylibCacheManager::workspace_default(),
                lisp_libs: Vec::new(),
                effect_chain_leases: fx_chain::FxChainLeaseStore::default(),
                instrument_libs: Vec::new(),
                instrument_lib_leases: Vec::new(),
                compiled_sequencer_overrides: HashMap::new(),
                picker_cursor: 0,
                picker_filter: String::new(),
                picker_items: Vec::new(),
                status_message: None,
                engine_registry: EngineRegistry::default(),
                scratch_buffer: String::new(),
                views_state: String::new(),
                scratch_cursor: (0, 0),
                scratch_runtime: None,
                ui_process_authoring: None,
                hooks: Vec::new(),
                pending_hook_invocations: VecDeque::new(),
                next_hook_id: 1,
                next_hook_callback_id: 1,
                last_hook_step_16th: None,
            },
            preset_browser: PresetBrowserState {
                cursor: 0,
                filter: String::new(),
                scroll_offset: 0,
            },
            agent_panel: AgentPanelState {
                kind: AgentKind::General,
                provider_state,
                transcript: Vec::new(),
                conversation: Vec::new(),
                input_buffer: String::new(),
                input_cursor: 0,
                scroll_offset: 0,
                auto_retry_budget: 0,
                model_dropdown_open: false,
                model_dropdown_cursor: 0,
                current_effect_artifact: None,
                pending_request: None,
                load_error,
            },
            agent_store: ConversationStore::new(sample_rate),
            master_recorder,
            sample_analysis: AnalysisService::new(),
            pending_recording_take: None,
            recording_history: None,
            retrospective: retrospective::RetrospectiveCapture::default(),
            song_transport_mode: song_transport::SongTransportMode::Stopped,
            recording_kind: None,
            song_capture_armed: false,
            arrangement_held: std::collections::HashSet::new(),
            take_armed: std::collections::HashSet::new(),
            take_arm_holds: std::collections::HashSet::new(),
            active_runtime_song: None,
            active_song_start_beat: None,
            song_mirrored_row: None,
            song_row_mirror_epoch: 0,
            bus_pattern_restore_epoch: 0,
            song_capture_take: None,
            automation_overrides: Default::default(),
            automation_lanes: Default::default(),
            scene_push_owner: Default::default(),
            scheduled_arrangement_params: Default::default(),
            song_capture_failed: false,
            song_capture_error: None,
            song_edit_error: None,
            take_recording: None,
            pending_revision: 0,
            record_arm_sync_pending: false,
            song_clip_selection: None,
            song_region_selection: None,
            sound_palette_open: None,
            arrangement_cursor_beat: 0.0,
            arrangement_cursor_track: -1,
            arrangement_view_visible: false,
            session_clip_edit_focus: HashMap::new(),
            loaded_sound_binding: Vec::new(),
            song_held_sources: Vec::new(),
            sound_binding_monitored: Vec::new(),
            pending_song_row_invalidation: None,
            preset_preview: None,
            gesture_scheduler_publish_pending: false,
            last_gesture_scheduler_publish: None,
            pending_drag: None,
            history_replays: 0,
            focus_step_edits: 0,
            sound_binding_epoch: 0,
            filter_table_save_dir: None,
            graph: GraphState {
                lg,
                track_node_ids: Vec::new(),
                sample_rate,
                bus_l_id: buses.bus_l_id,
                bus_r_id: buses.bus_r_id,
                bus_node_ids: buses.default_bus_nodes,
                bus_effect_runtime: buses.bus_effect_runtime,
                reverb_bus_id: buses.reverb_bus_id,
                reverb_node_id: buses.reverb_node_id,
                track_buffer_ids: Vec::new(),
                track_sample_rates: Vec::new(),
                track_voice_lids: Vec::new(),
                track_instrument_types: Vec::new(),
                track_instrument_run_modes: Vec::new(),
                track_engine_ids: Vec::new(),
                track_synth_node_ids: Vec::new(),
                track_gatepitch_node_ids: Vec::new(),
                engine_node_ids: Vec::new(),
                effect_descriptors: Vec::new(),
                instrument_descriptors: Vec::new(),
                record_armed: Vec::new(),
                keyboard_tx,
                applied_mod_routes: Vec::new(),
                deferred_rack_teardowns: Vec::new(),
                applied_latency_pads: Vec::new(),
                bounce_latency: None,
            },
        };
        app.ensure_bus_pattern_bank_len(1);
        app.publish_bus_effect_runtime();
        app
    }

    fn selected_range(&self) -> (usize, usize) {
        match self.ui.selection_anchor {
            Some(anchor) => {
                let lo = anchor.min(self.ui.cursor_step);
                let hi = anchor.max(self.ui.cursor_step);
                (lo, hi)
            }
            None => (self.ui.cursor_step, self.ui.cursor_step),
        }
    }

    fn has_selection(&self) -> bool {
        self.ui.selection_anchor.is_some() || !self.ui.visual_steps.is_empty()
    }

    fn clear_step_selection(&mut self) {
        self.ui.selection_anchor = None;
        self.ui.visual_steps.clear();
    }

    fn track_selected_range(&self) -> (usize, usize) {
        match self.ui.track_selection_anchor {
            Some(anchor) => {
                let lo = anchor.min(self.ui.cursor_track);
                let hi = anchor.max(self.ui.cursor_track);
                (lo, hi)
            }
            None => (self.ui.cursor_track, self.ui.cursor_track),
        }
    }

    fn has_track_selection(&self) -> bool {
        self.ui.track_selection_anchor.is_some()
    }

    fn selected_tracks(&self) -> Vec<usize> {
        let (lo, hi) = self.track_selected_range();
        (lo..=hi).collect()
    }

    pub(super) fn effective_sidebar_mode(&self) -> SidebarMode {
        match self.ui.sidebar_mode {
            SidebarMode::InstrumentPicker | SidebarMode::AddTrack => self.ui.sidebar_mode,
            _ => {
                if !self.tracks.is_empty() && !self.is_sampler_track(self.ui.cursor_track) {
                    SidebarMode::Presets
                } else {
                    SidebarMode::Audition
                }
            }
        }
    }

    pub(super) fn focus_sidebar_sounds(&mut self) {
        self.ui.sidebar_tab = SidebarTab::Sounds;
        self.ui.focused_region = Region::Sidebar;
        self.ui.sidebar_search_focused = true;
    }

    pub(super) fn selected_agent_provider(
        &self,
    ) -> Option<&crate::agent::providers::ProviderAvailability> {
        self.agent_panel
            .provider_state
            .providers
            .iter()
            .find(|entry| entry.provider == self.agent_panel.provider_state.selected_provider)
    }

    pub(super) fn agent_model_options(
        &self,
    ) -> Vec<(crate::agent::providers::AgentProviderKind, String)> {
        let mut flattened = Vec::new();
        for provider in &self.agent_panel.provider_state.providers {
            for model in &provider.available_models {
                flattened.push((provider.provider, model.id.clone()));
            }
        }
        flattened
    }

    pub(super) fn selected_agent_model_index(&self) -> Option<usize> {
        let state = &self.agent_panel.provider_state;
        self.agent_model_options()
            .iter()
            .position(|(provider, model)| {
                *provider == state.selected_provider
                    && state
                        .providers
                        .iter()
                        .find(|entry| entry.provider == *provider)
                        .map(|entry| entry.selected_model == *model)
                        .unwrap_or(false)
            })
    }

    pub(super) fn select_agent_model_index(&mut self, index: usize) {
        let flattened = self.agent_model_options();
        let Some((provider_kind, model_id)) = flattened.get(index) else {
            return;
        };
        let state = &mut self.agent_panel.provider_state;
        state.selected_provider = *provider_kind;
        if let Some(provider) = state
            .providers
            .iter_mut()
            .find(|entry| entry.provider == *provider_kind)
        {
            provider.selected_model = model_id.clone();
        }
        self.agent_panel.model_dropdown_cursor = index;
    }

    pub(super) fn submit_agent_prompt(&mut self) -> Result<(), String> {
        if self.agent_panel.pending_request.is_some() {
            return Err("Agent request already in flight.".to_string());
        }
        let prompt = self.agent_panel.input_buffer.trim().to_string();
        if prompt.is_empty() {
            return Err("Agent prompt is empty.".to_string());
        }

        if prompt == "/new" {
            self.clear_agent_session();
            return Ok(());
        }

        self.agent_panel.transcript.push(AgentTranscriptEntry {
            role: "user".to_string(),
            text: prompt.clone(),
        });
        self.agent_panel.scroll_offset = 0;
        self.agent_panel.conversation.push(AgentMessage {
            role: AgentMessageRole::User,
            content: prompt.clone(),
            tool_name: None,
            reasoning_content: None,
        });
        self.agent_panel.input_buffer.clear();
        self.agent_panel.input_cursor = 0;
        self.agent_panel.auto_retry_budget = 1;

        self.start_agent_request()
    }

    fn current_agent_system_prompt(&self) -> String {
        crate::agent::task::system_prompt_for(self.agent_panel.kind).to_string()
    }

    fn current_agent_session_context(&self) -> AgentSessionContext {
        let current_track_index = (!self.tracks.is_empty()).then_some(self.ui.cursor_track);
        let current_track_name = self.tracks.get(self.ui.cursor_track).cloned();
        let current_instrument_name = current_track_index.and_then(|track| {
            if self.graph.track_instrument_types.get(track) != Some(&InstrumentType::Custom) {
                return None;
            }
            self.graph
                .track_engine_ids
                .get(track)
                .and_then(|engine_id| *engine_id)
                .and_then(|engine_id| self.editor.engine_registry.get(engine_id))
                .map(|engine| engine.name.clone())
                .or_else(|| current_track_name.clone())
        });
        let current_instrument_source = current_instrument_name
            .as_deref()
            .and_then(|name| crate::lisp_host::load_instrument_source(name).ok());
        let current_effect_slot = self
            .selected_effect_slot()
            .filter(|slot| !self.tracks.is_empty() && *slot >= crate::effects::BUILTIN_SLOT_COUNT);
        let current_effect_name = current_effect_slot.and_then(|slot| {
            self.graph
                .effect_descriptors
                .get(self.ui.cursor_track)
                .and_then(|descs| descs.get(slot))
                .map(|desc| desc.name.clone())
        });
        let current_effect_source = current_effect_name
            .as_deref()
            .and_then(|name| crate::lisp_host::load_effect_source(name).ok());
        let current_effect_ui_source = current_effect_name
            .as_deref()
            .and_then(|name| crate::lisp_host::load_effect_ui_source(name).ok());
        let current_instrument_preset_schema = self.current_agent_instrument_preset_schema(
            current_track_index,
            current_instrument_name.as_deref(),
        );
        AgentSessionContext {
            has_tracks: !self.tracks.is_empty(),
            current_track_name,
            current_track_index,
            can_apply_effect_to_current_track: self.next_free_custom_slot().is_some(),
            current_effect_name,
            current_effect_source: current_effect_source.clone(),
            current_effect_ui_source,
            current_effect_slot,
            can_update_current_effect: current_effect_source.is_some(),
            can_update_current_instrument: current_instrument_source.is_some(),
            current_instrument_name,
            current_instrument_source,
            current_instrument_preset_schema,
        }
    }

    fn start_agent_request(&mut self) -> Result<(), String> {
        if self.agent_panel.pending_request.is_some() {
            return Err("Agent request already in flight.".to_string());
        }

        let selected = self
            .selected_agent_provider()
            .ok_or_else(|| "No agent model selected.".to_string())?;
        let provider = selected.provider;
        let model = selected.selected_model.clone();
        let system_prompt = self.current_agent_system_prompt();
        let kind = self.agent_panel.kind;
        let conversation = self.agent_panel.conversation.clone();
        let session_context = self.current_agent_session_context();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = match crate::agent::network::AgentNetworkClient::load_default() {
                Ok(client) => client.execute_turn_with_progress_for_kind(
                    provider,
                    &model,
                    &system_prompt,
                    &conversation,
                    session_context,
                    kind,
                    None,
                ),
                Err(error) => Err(AgentTurnError {
                    message: error,
                    tool_outcomes: Vec::new(),
                }),
            };
            let _ = tx.send(result);
        });
        self.agent_panel.pending_request = Some(PendingAgentRequest {
            receiver: rx,
            started_at: Instant::now(),
        });
        Ok(())
    }

    pub(super) fn poll_agent_request(&mut self) {
        let Some(pending) = self.agent_panel.pending_request.as_ref() else {
            return;
        };
        match pending.receiver.try_recv() {
            Ok(Ok(result)) => {
                self.agent_panel.pending_request = None;
                let tool_count = result.tool_outcomes.len();
                let history_checkpoint = self.history.clone();
                let history_checkpoint_len = self.history.undo_len();
                let routed_intent = result
                    .pending_actions
                    .iter()
                    .any(|action| matches!(action, AgentAppAction::SetAgentIntent { .. }));
                let action_results = result
                    .pending_actions
                    .into_iter()
                    .map(|action| self.apply_agent_action(action))
                    .collect::<Vec<_>>();
                let mut action_errors = action_results
                    .iter()
                    .filter_map(|result| result.as_ref().err().cloned())
                    .collect::<Vec<_>>();
                if action_errors.is_empty() {
                    edit::squash_history_since(
                        self,
                        history_checkpoint_len,
                        "Agent authoring edit",
                    );
                } else if let Err(error) = edit::rollback_history_to(self, history_checkpoint) {
                    action_errors.push(format!(
                        "Agent edit rollback failed: {error:?}"
                    ));
                }
                self.record_agent_tool_outcomes(&result.tool_outcomes, Some(&action_results));
                if !result.text.trim().is_empty() {
                    self.agent_panel.transcript.push(AgentTranscriptEntry {
                        role: "assistant".to_string(),
                        text: result.text.clone(),
                    });
                    self.agent_panel.scroll_offset = 0;
                    self.agent_panel.conversation.push(AgentMessage {
                        role: AgentMessageRole::Assistant,
                        content: result.text,
                        tool_name: None,
                        reasoning_content: result.reasoning_content,
                    });
                }
                self.editor.status_message = Some((
                    format!(
                        "Agent response received{}",
                        if tool_count > 0 {
                            format!(" ({tool_count} tools)")
                        } else {
                            String::new()
                        }
                    ),
                    Instant::now(),
                ));
                for action_result in action_results {
                    let (role, text) = match action_result {
                        Ok(message) => ("system".to_string(), message),
                        Err(error) => ("error".to_string(), error),
                    };
                    self.agent_panel.conversation.push(AgentMessage {
                        role: AgentMessageRole::System,
                        content: text.clone(),
                        tool_name: None,
                        reasoning_content: None,
                    });
                    self.agent_panel
                        .transcript
                        .push(AgentTranscriptEntry { role, text });
                }
                self.agent_panel.scroll_offset = 0;

                if !action_errors.is_empty() && self.agent_panel.auto_retry_budget > 0 {
                    self.agent_panel.auto_retry_budget -= 1;
                    let repair_message = format!(
                        "Applying your last generated change failed with these errors:\n{}\nRevise the code and try again using the appropriate tool. Do not claim success unless the tool actually succeeds.",
                        action_errors.join("\n")
                    );
                    self.agent_panel.conversation.push(AgentMessage {
                        role: AgentMessageRole::System,
                        content: repair_message.clone(),
                        tool_name: None,
                        reasoning_content: None,
                    });
                    self.agent_panel.transcript.push(AgentTranscriptEntry {
                        role: "system".to_string(),
                        text: repair_message,
                    });
                    if let Err(error) = self.start_agent_request() {
                        self.editor.status_message =
                            Some((format!("Agent retry failed: {error}"), Instant::now()));
                    }
                } else if routed_intent && action_errors.is_empty() {
                    if let Err(error) = self.start_agent_request() {
                        self.agent_panel.transcript.push(AgentTranscriptEntry {
                            role: "system".to_string(),
                            text: format!("Failed to continue after routing: {error}"),
                        });
                        self.editor.status_message =
                            Some((format!("Agent routing failed: {error}"), Instant::now()));
                    }
                }
            }
            Ok(Err(error)) => {
                self.agent_panel.pending_request = None;
                self.record_agent_tool_outcomes(&error.tool_outcomes, None);
                self.agent_panel.transcript.push(AgentTranscriptEntry {
                    role: "error".to_string(),
                    text: error.message.clone(),
                });
                self.agent_panel.scroll_offset = 0;
                self.editor.status_message =
                    Some((format!("Agent error: {}", error.message), Instant::now()));
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.agent_panel.pending_request = None;
                self.editor.status_message =
                    Some(("Agent worker crashed".to_string(), Instant::now()));
            }
        }
    }

    fn record_agent_tool_outcomes(
        &mut self,
        tool_outcomes: &[ToolCallOutcome],
        action_results: Option<&[Result<String, String>]>,
    ) {
        let mut action_result_idx = 0usize;
        for outcome in tool_outcomes {
            let action_count = outcome.pending_actions.len();
            let mut tool_ok = outcome.ok;
            let mut details = vec![outcome.summary.clone()];

            if !outcome.content.trim().is_empty()
                && outcome.content.trim() != outcome.summary.trim()
            {
                details.push(outcome.content.clone());
            }

            if let Some(action_results) = action_results.filter(|_| action_count > 0) {
                let end = action_result_idx + action_count;
                let related_results = &action_results[action_result_idx..end];
                action_result_idx = end;
                tool_ok = related_results.iter().all(|result| result.is_ok());
                for result in related_results {
                    match result {
                        Ok(message) => details.push(message.clone()),
                        Err(error) => details.push(error.clone()),
                    }
                }
            }

            let tool_text = format!(
                "{} [{}]\n{}",
                outcome.name,
                if tool_ok { "ok" } else { "error" },
                details.join("\n\n")
            );
            self.agent_panel.conversation.push(AgentMessage {
                role: AgentMessageRole::Tool,
                content: tool_text.clone(),
                tool_name: Some(outcome.name.clone()),
                reasoning_content: None,
            });
            self.agent_panel.transcript.push(AgentTranscriptEntry {
                role: "tool".to_string(),
                text: tool_text,
            });
        }
    }

    pub(super) fn scroll_agent_transcript(&mut self, delta: isize) {
        if delta > 0 {
            self.agent_panel.scroll_offset = self
                .agent_panel
                .scroll_offset
                .saturating_add(delta as usize);
        } else if delta < 0 {
            self.agent_panel.scroll_offset = self
                .agent_panel
                .scroll_offset
                .saturating_sub((-delta) as usize);
        }
    }

    pub(super) fn cancel_agent_request(&mut self) {
        if self.agent_panel.pending_request.take().is_some() {
            self.agent_panel.auto_retry_budget = 0;
            self.agent_panel.transcript.push(AgentTranscriptEntry {
                role: "system".to_string(),
                text: "Interrupted agent request.".to_string(),
            });
            self.agent_panel.scroll_offset = 0;
            self.editor.status_message =
                Some(("Agent request interrupted".to_string(), Instant::now()));
        }
    }

    fn clear_agent_session(&mut self) {
        self.agent_panel.pending_request = None;
        self.agent_panel.transcript.clear();
        self.agent_panel.conversation.clear();
        self.agent_panel.input_buffer.clear();
        self.agent_panel.input_cursor = 0;
        self.agent_panel.scroll_offset = 0;
        self.agent_panel.auto_retry_budget = 0;
        self.agent_panel.kind = AgentKind::General;
        self.agent_panel.model_dropdown_open = false;
        self.agent_panel.current_effect_artifact = None;
        self.editor.status_message = Some(("Cleared agent session".to_string(), Instant::now()));
    }

    fn create_agent_effect_artifact(
        &mut self,
        name: String,
        dsp_source: String,
        ui_source: String,
    ) -> Result<String, String> {
        self.validate_agent_effect_artifact(&name, &dsp_source, &ui_source)?;
        self.agent_panel.current_effect_artifact = Some(EffectDraft {
            name: name.clone(),
            dsp_source,
            ui_source,
        });
        Ok(format!("Created validated draft effect artifact '{name}'."))
    }

    fn update_agent_effect_artifact(
        &mut self,
        name: Option<String>,
        dsp_source: String,
        ui_source: String,
    ) -> Result<String, String> {
        let existing = self
            .agent_panel
            .current_effect_artifact
            .as_ref()
            .ok_or_else(|| "No draft effect artifact exists to update.".to_string())?;
        let name = name.unwrap_or_else(|| existing.name.clone());
        self.validate_agent_effect_artifact(&name, &dsp_source, &ui_source)?;
        self.agent_panel.current_effect_artifact = Some(EffectDraft {
            name: name.clone(),
            dsp_source,
            ui_source,
        });
        Ok(format!("Updated validated draft effect artifact '{name}'."))
    }

    fn validate_agent_effect_artifact(
        &self,
        name: &str,
        dsp_source: &str,
        ui_source: &str,
    ) -> Result<(), String> {
        crate::agent::verify::verify_sources(
            crate::agent::verify::ArtifactKind::Effect,
            crate::agent::verify::VerifyMode::Agent,
            dsp_source,
            Some(ui_source),
            self.graph.sample_rate,
            None,
        )
        .map(|_| ())
        .map_err(|failure| format!("'{name}': {failure}"))
    }

    fn finalize_agent_effect_artifact(&mut self, name: String) -> Result<String, String> {
        let artifact = self
            .agent_panel
            .current_effect_artifact
            .clone()
            .ok_or_else(|| "No validated draft effect artifact exists to finalize.".to_string())?;
        let final_name = format!("{}/", name.trim_end_matches('/'));
        if crate::lisp_host::effect_source_path(&final_name).exists()
            || crate::lisp_host::effect_ui_path(&final_name).exists()
        {
            return Err(format!(
                "Effect '{}' already exists.",
                name.trim_end_matches('/')
            ));
        }
        self.validate_agent_effect_artifact(
            &final_name,
            &artifact.dsp_source,
            &artifact.ui_source,
        )?;
        self.save_effect_artifact_sources_with_rollback(
            &final_name,
            &artifact.dsp_source,
            &artifact.ui_source,
        )?;
        Ok(format!("Finalized effect artifact as '{final_name}'."))
    }

    fn save_effect_artifact_sources_with_rollback(
        &self,
        name: &str,
        dsp_source: &str,
        ui_source: &str,
    ) -> Result<(), String> {
        let previous_source = crate::lisp_host::load_effect_source(name).ok();
        let previous_ui = crate::lisp_host::load_effect_ui_source(name).ok();
        crate::lisp_host::save_effect(name, dsp_source)
            .map_err(|error| format!("Failed to save effect '{}': {error}", name))?;
        if let Err(error) = crate::lisp_host::save_effect_ui(name, ui_source) {
            self.restore_effect_source(name, previous_source.as_deref())?;
            self.restore_effect_ui_source(name, previous_ui.as_deref())?;
            return Err(format!("Failed to save effect UI '{}': {error}", name));
        }
        Ok(())
    }

    fn apply_agent_action(&mut self, action: AgentAppAction) -> Result<String, String> {
        match action {
            AgentAppAction::SetAgentIntent { kind } => {
                if kind == AgentKind::General {
                    return Err("General is not a focused agent intent.".to_string());
                }
                self.agent_panel.kind = kind;
                Ok(match kind {
                    AgentKind::Instrument => {
                        "Intent selected: instrument. Continuing with the focused instrument agent."
                            .to_string()
                    }
                    AgentKind::Effect => {
                        "Intent selected: effect. Continuing with the focused effect agent."
                            .to_string()
                    }
                    AgentKind::General => unreachable!(),
                })
            }
            AgentAppAction::CreateInstrumentArtifact { .. } => Err(
                "create_instrument_artifact is only supported by the conversation agent panel."
                    .to_string(),
            ),
            AgentAppAction::UpdateInstrumentArtifact { .. } => Err(
                "update_instrument_artifact is only supported by the conversation agent panel."
                    .to_string(),
            ),
            AgentAppAction::CreateEffectArtifact {
                name,
                dsp_source,
                ui_source,
            } => self.create_agent_effect_artifact(name, dsp_source, ui_source),
            AgentAppAction::UpdateEffectArtifact {
                name,
                dsp_source,
                ui_source,
            } => self.update_agent_effect_artifact(name, dsp_source, ui_source),
            AgentAppAction::FinalizeEffectArtifact { name } => {
                self.finalize_agent_effect_artifact(name)
            }
            AgentAppAction::CreateInstrumentTrack { name, source } => {
                let previous_source = crate::lisp_host::load_instrument_source(&name).ok();
                crate::lisp_host::save_instrument(&name, &source)
                    .map_err(|error| format!("Failed to save instrument '{}': {error}", name))?;
                let track_idx = match self.add_saved_instrument_track_sync(&name) {
                    Ok(track_idx) => track_idx,
                    Err(error) => {
                        self.restore_instrument_source(&name, previous_source.as_deref())?;
                        return Err(error);
                    }
                };
                Ok(format!(
                    "Created instrument track '{}' at track {}.",
                    name,
                    track_idx + 1
                ))
            }
            AgentAppAction::ApplyEffectToCurrentTrack { name, source } => {
                if self.tracks.is_empty() {
                    return Err(
                        "No current track is available. Create a track first, then apply the effect."
                            .to_string(),
                    );
                }
                let track = self.ui.cursor_track;
                let slot_idx = self.next_free_custom_slot().ok_or_else(|| {
                    format!(
                        "Track '{}' has no free custom effect slot.",
                        self.tracks
                            .get(track)
                            .cloned()
                            .unwrap_or_else(|| "current track".to_string())
                    )
                })?;
                let previous_source = crate::lisp_host::load_effect_source(&name).ok();
                crate::lisp_host::save_effect(&name, &source)
                    .map_err(|error| format!("Failed to save effect '{}': {error}", name))?;
                if let Err(error) = self.load_saved_effect_to_slot_recorded(track, slot_idx, &name) {
                    self.restore_effect_source(&name, previous_source.as_deref())?;
                    return Err(error);
                }
                Ok(format!(
                    "Applied effect '{}' to track '{}' in slot {}.",
                    name,
                    self.tracks
                        .get(track)
                        .cloned()
                        .unwrap_or_else(|| "current track".to_string()),
                    slot_idx + 1
                ))
            }
            AgentAppAction::UpdateCurrentEffect { name, source } => {
                let previous_source = crate::lisp_host::load_effect_source(&name).ok();
                if let Err(error) = self.replace_current_effect_sync(&name, &source) {
                    self.restore_effect_source(&name, previous_source.as_deref())?;
                    return Err(error);
                }
                Ok(format!("Updated current effect to '{}'.", name))
            }
            AgentAppAction::UpdateCurrentInstrument { name, source } => {
                let previous_source = crate::lisp_host::load_instrument_source(&name).ok();
                crate::lisp_host::save_instrument(&name, &source)
                    .map_err(|error| format!("Failed to save instrument '{}': {error}", name))?;
                if let Err(error) = self.replace_current_custom_instrument_sync(&name, &source) {
                    self.restore_instrument_source(&name, previous_source.as_deref())?;
                    return Err(error);
                }
                Ok(format!("Updated current instrument track to '{}'.", name))
            }
            AgentAppAction::SaveCurrentInstrumentPresets {
                instrument_name,
                presets,
            } => self.save_agent_instrument_presets(&instrument_name, &presets),
        }
    }

    fn current_agent_instrument_preset_schema(
        &self,
        current_track_index: Option<usize>,
        current_instrument_name: Option<&str>,
    ) -> Option<AgentInstrumentPresetSchema> {
        let track = current_track_index?;
        let instrument_name = current_instrument_name?;
        let desc = self.graph.instrument_descriptors.get(track)?;
        let slot = self.state.pattern.instrument_slots.get(track)?;
        let existing_presets =
            crate::lisp_host::load_instrument_preset_names(instrument_name).unwrap_or_default();
        let synth_indices = self.synth_param_indices(track);
        let mod_indices = self.mod_param_indices(track);
        let source_indices = self.source_param_actual_indices(track);

        let mut params = Vec::new();
        for (group, indices) in [
            ("synth", synth_indices),
            ("mod", mod_indices),
            ("source", source_indices),
        ] {
            for idx in indices {
                let Some(param) = desc.params.get(idx) else {
                    continue;
                };
                params.push(AgentInstrumentParamSchema {
                    name: param.name.clone(),
                    group: group.to_string(),
                    min: param.min,
                    max: param.max,
                    default: param.default,
                    current_value: Some(slot.defaults.get(idx)),
                    unit: param_unit(param),
                    enum_labels: param_enum_labels(param),
                    scaling: param_scaling(param),
                });
            }
        }

        Some(AgentInstrumentPresetSchema {
            instrument_name: instrument_name.to_string(),
            source_file: Some(format!("instruments/{instrument_name}.lisp")),
            base_note_offset: self.instrument_base_note_offset(track),
            existing_presets,
            params,
        })
    }

    fn save_agent_instrument_presets(
        &mut self,
        instrument_name: &str,
        drafts: &[AgentInstrumentPresetDraft],
    ) -> Result<String, String> {
        let current_name = self
            .current_custom_instrument_name()
            .ok_or_else(|| "No current custom instrument track is selected.".to_string())?;
        if current_name != instrument_name {
            return Err(format!(
                "Current custom instrument is '{}', but the queued presets target '{}'. Re-select the intended instrument and try again.",
                current_name, instrument_name
            ));
        }
        let track = self.ui.cursor_track;
        let desc = self
            .current_instrument_descriptor()
            .ok_or_else(|| "No current instrument descriptor is available.".to_string())?;
        // Writable bank only (the user overlay for factory instruments); the
        // merged factory ∪ user list must not be written back into it.
        let existing =
            crate::lisp_host::load_user_instrument_presets(instrument_name).map_err(|error| {
                format!(
                    "Failed to load preset bank for '{}': {error}",
                    instrument_name
                )
            })?;
        let mut presets_by_name = existing
            .into_iter()
            .map(|preset| (preset.name.clone(), preset))
            .collect::<std::collections::BTreeMap<_, _>>();

        for draft in drafts {
            let mut params = std::collections::BTreeMap::new();
            let slot = &self.state.pattern.instrument_slots[track];
            for (idx, param) in desc.params.iter().enumerate() {
                params.insert(param.name.clone(), slot.defaults.get(idx));
            }
            for (param_name, value) in &draft.params {
                let (idx, param_desc) = desc
                    .params
                    .iter()
                    .enumerate()
                    .find(|(_, param)| param.name == *param_name)
                    .ok_or_else(|| {
                        format!(
                            "Preset '{}' references unknown parameter '{}'.",
                            draft.name, param_name
                        )
                    })?;
                validate_runtime_preset_value(&draft.name, param_name, *value, param_desc)?;
                let _ = idx;
                params.insert(param_name.clone(), *value);
            }
            let preset = crate::lisp_host::InstrumentPreset {
                id: draft.name.clone(),
                name: draft.name.clone(),
                tags: Vec::new(),
                base_note_offset: draft
                    .base_note_offset
                    .unwrap_or_else(|| self.instrument_base_note_offset(track)),
                params,
                key_locks: crate::effects::capture_key_locks_by_param_name(slot, desc),
            };
            presets_by_name.insert(draft.name.clone(), preset);
        }

        let mut presets = presets_by_name.into_values().collect::<Vec<_>>();
        presets.sort_by(|a, b| a.name.cmp(&b.name));
        crate::lisp_host::save_instrument_presets(instrument_name, &presets).map_err(|error| {
            format!(
                "Failed to save preset bank for '{}': {error}",
                instrument_name
            )
        })?;
        Ok(format!(
            "Saved {} preset(s) for '{}': {}.",
            drafts.len(),
            instrument_name,
            drafts
                .iter()
                .map(|preset| preset.name.clone())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }

    fn restore_instrument_source(
        &self,
        name: &str,
        previous_source: Option<&str>,
    ) -> Result<(), String> {
        match previous_source {
            Some(source) => crate::lisp_host::save_instrument(name, source)
                .map_err(|error| format!("Failed to restore instrument '{}': {error}", name)),
            None => std::fs::remove_file(
                crate::app_paths::app_paths()
                    .user_instruments_dir()
                    .join(format!("{name}.lisp")),
            )
                .or_else(|error| {
                    if error.kind() == std::io::ErrorKind::NotFound {
                        Ok(())
                    } else {
                        Err(error)
                    }
                })
                .map_err(|error| format!("Failed to remove instrument '{}': {error}", name)),
        }
    }

    fn restore_effect_source(
        &self,
        name: &str,
        previous_source: Option<&str>,
    ) -> Result<(), String> {
        match previous_source {
            Some(source) => crate::lisp_host::save_effect(name, source)
                .map_err(|error| format!("Failed to restore effect '{}': {error}", name)),
            None => std::fs::remove_file(crate::lisp_host::effect_source_path(name))
                .or_else(|error| {
                    if error.kind() == std::io::ErrorKind::NotFound {
                        Ok(())
                    } else {
                        Err(error)
                    }
                })
                .map_err(|error| format!("Failed to remove effect '{}': {error}", name)),
        }
    }

    fn restore_effect_ui_source(
        &self,
        name: &str,
        previous_source: Option<&str>,
    ) -> Result<(), String> {
        match previous_source {
            Some(source) => crate::lisp_host::save_effect_ui(name, source)
                .map_err(|error| format!("Failed to restore effect UI '{}': {error}", name)),
            None => std::fs::remove_file(crate::lisp_host::effect_ui_path(name))
                .or_else(|error| {
                    if error.kind() == std::io::ErrorKind::NotFound {
                        Ok(())
                    } else {
                        Err(error)
                    }
                })
                .map_err(|error| format!("Failed to remove effect UI '{}': {error}", name)),
        }
    }

    /// Return all selected step indices (visual or contiguous range, falls back to cursor).
    fn selected_steps(&self) -> Vec<usize> {
        if !self.ui.visual_steps.is_empty() {
            let mut steps: Vec<usize> = self.ui.visual_steps.iter().copied().collect();
            steps.sort();
            steps
        } else {
            let (lo, hi) = self.selected_range();
            (lo..=hi).collect()
        }
    }

    fn num_steps(&self) -> usize {
        if self.tracks.is_empty() {
            STEPS_PER_PAGE
        } else {
            self.state.pattern.track_params[self.ui.cursor_track].get_num_steps()
        }
    }

    fn current_page(&self) -> usize {
        self.ui.cursor_step / STEPS_PER_PAGE
    }

    /// Page to display: follows playhead when playing, unless the user recently
    /// interacted or has a selection active.
    fn display_page(&self) -> usize {
        if !self.state.is_playing() {
            return self.current_page();
        }
        // Selection active → stay on cursor page
        if self.ui.selection_anchor.is_some() {
            return self.current_page();
        }
        // User recently interacted → stay on cursor page
        if let Some(until) = self.ui.follow_override_until {
            if Instant::now() < until {
                return self.current_page();
            }
        }
        // Follow playhead
        let ns = self.num_steps();
        let ph = self.state.track_step(self.ui.cursor_track) % ns;
        ph / STEPS_PER_PAGE
    }

    fn page_range(&self) -> (usize, usize) {
        let page = self.display_page();
        let page_start = page * STEPS_PER_PAGE;
        let page_end = (page_start + STEPS_PER_PAGE).min(self.num_steps());
        (page_start, page_end)
    }

    /// Pause page-follow for 5 seconds after user interaction.
    fn touch_follow_timer(&mut self) {
        self.ui.follow_override_until = Some(Instant::now() + std::time::Duration::from_secs(5));
    }

    /// Whether the given track is a Sampler instrument.
    pub fn is_sampler_track(&self, track: usize) -> bool {
        track >= self.graph.track_instrument_types.len()
            || self.graph.track_instrument_types[track] == InstrumentType::Sampler
    }

    /// Load a decoded sample onto plain sampler `track`: the voices play it
    /// now, and it is stored as content of the sound the lane is playing
    /// (the track sound in the arrangement, the scene pattern in Seq, the
    /// bound take/clip while one holds the lane) — so the next row apply,
    /// take bind or launch keeps it instead of restoring an older pick.
    /// Patterns that never had a sample get it as their first.
    pub fn load_sample_into_sampler_track(
        &mut self,
        track: usize,
        buffer_id: i32,
        sample_rate: u32,
        name: String,
    ) {
        let sample_id = (buffer_id, name, sample_rate);
        self.graph_controller()
            .put_sample_on_voices(track, &sample_id);
        self.tracks[track] = sample_id.1.clone();
        self.state.set_lane_sound_sample(track, sample_id.clone());
        self.state.seed_unset_pattern_sample_ids(track, sample_id);
    }

    fn selected_effect_slot(&self) -> Option<usize> {
        match self.ui.effect_tab {
            EffectTab::Slot(idx) => Some(idx),
            EffectTab::Synth | EffectTab::Mod | EffectTab::Sources | EffectTab::Reverb => None,
        }
    }

    /// Clamp cursor_step to the current track's num_steps.
    fn clamp_cursor_to_steps(&mut self) {
        let ns = self.num_steps();
        if self.ui.cursor_step >= ns {
            self.ui.cursor_step = ns - 1;
        }
    }

    pub fn register_sample_path(&mut self, sample_name: &str, path: PathBuf) {
        self.sample_path_registry
            .insert(sample_name.to_string(), path);
    }

    pub fn register_loaded_sample_path(
        &mut self,
        sample_name: &str,
        buffer_id: i32,
        path: PathBuf,
    ) {
        self.register_sample_path(sample_name, path.clone());
        if buffer_id >= 0 {
            self.blank_sample_buffers.remove(&buffer_id);
            self.sample_buffer_path_registry.insert(buffer_id, path);
        }
    }

    /// Allocate an authored blank and retain its source identity independently
    /// of display names. Unknown buffers must not become silent during capture.
    pub(super) fn create_blank_sampler_buffer(&mut self) -> Result<i32, String> {
        let buffer = crate::instruments::sampler::create_silent_buffer(self.graph.lg.0)?;
        self.blank_sample_buffers.insert(buffer);
        Ok(buffer)
    }

    pub(super) fn capture_sampler_source_path(
        &self, buffer: i32, name: &str,
    ) -> Result<Option<PathBuf>, String> {
        projects::resolve_sampler_source_path(
            &self.blank_sample_buffers,
            &self.sample_buffer_path_registry,
            &self.sample_path_registry,
            buffer,
            name,
        )
    }

    /// Manual slice overrides only apply to the sample they were authored
    /// against. Sample swaps reach the sampler through several paths (project
    /// load, scene switch, a browser drop on a live track), so consumers
    /// resolve edits through these filters rather than trusting every writer
    /// to have discarded them first.
    pub fn sampler_slice_edits_for_track<'a>(
        &self,
        track: usize,
        edits: Option<&'a crate::analysis::SamplerSliceEdits>,
    ) -> Option<&'a crate::analysis::SamplerSliceEdits> {
        let path = self.sampler_path_for_track(track);
        crate::analysis::edits_for_sample_path(edits, path.as_deref())
    }

    pub fn sampler_slice_edits_for_sample<'a>(
        &self,
        edits: Option<&'a crate::analysis::SamplerSliceEdits>,
        buffer_id: i32,
        sample_name: &str,
    ) -> Option<&'a crate::analysis::SamplerSliceEdits> {
        let path = self.sample_path_for_buffer(buffer_id, sample_name);
        crate::analysis::edits_for_sample_path(edits, path.as_deref())
    }

    pub fn sample_path_for_buffer(&self, buffer_id: i32, sample_name: &str) -> Option<PathBuf> {
        projects::lookup_sample_path(
            &self.blank_sample_buffers,
            &self.sample_buffer_path_registry,
            &self.sample_path_registry,
            buffer_id,
            sample_name,
        )
    }

    pub fn sampler_path_for_track(&self, track: usize) -> Option<PathBuf> {
        self.sampler_path_ref_for_track(track).cloned()
    }

    /// [`Self::sampler_path_for_track`], borrowed (a per-tick comparison
    /// allocates nothing).
    pub fn sampler_path_ref_for_track(&self, track: usize) -> Option<&PathBuf> {
        if self
            .graph
            .track_buffer_ids
            .get(track)
            .is_some_and(|buffer| self.blank_sample_buffers.contains(buffer))
        {
            return None;
        }
        self.sampler_paths
            .get(track)
            .and_then(|path| path.as_ref())
            .or_else(|| {
                self.graph
                    .track_buffer_ids
                    .get(track)
                    .and_then(|buffer_id| self.sample_buffer_path_registry.get(buffer_id))
            })
            .or_else(|| {
                self.tracks
                    .get(track)
                    .and_then(|name| self.sample_path_registry.get(name))
            })
    }

    pub(super) fn sync_sampler_path_from_sample(
        &mut self,
        track: usize,
        buffer_id: i32,
        sample_name: &str,
    ) {
        if track >= self.sampler_paths.len() {
            return;
        }
        self.sampler_paths[track] = self.sample_path_for_buffer(buffer_id, sample_name);
        // An unresolved path is *unknown*, not *different*. Both registries are
        // still being populated during a load, and this wipe bypasses undo and
        // is persisted by the next save, so a transient miss here would destroy
        // the user's markers with no way back. Only discard on a positive
        // mismatch.
        let Some(sample_hash) = self.sampler_paths[track]
            .as_ref()
            .and_then(|path| crate::analysis::sample_path_hash(&path.to_string_lossy()))
        else {
            return;
        };
        if let Some(slot) = self.state.pattern.instrument_slots.get(track) {
            let mut edits = slot.sampler_slice_edits.write().unwrap();
            if edits
                .as_ref()
                .is_some_and(|edits| edits.sample_hash != sample_hash)
            {
                *edits = None;
            }
        }
    }

    /// Copy session MIDI/pattern clip `pattern_id` of `track` onto the
    /// session pattern-clip clipboard (saving live edits first if active).
    pub fn copy_pattern_clip_to_clipboard(
        &mut self,
        track: usize,
        pattern_id: crate::sequencer::PatternId,
    ) -> Result<String, String> {
        let num_tracks = self.tracks.len();
        if track >= num_tracks {
            return Err(format!("Track {} is out of range", track + 1));
        }
        if self.is_audio_track(track) {
            return Err("Use audio-clip-copy for audio tracks".to_string());
        }
        let current_snapshot = self.state.capture_current_pattern_snapshot(
            num_tracks,
            &self.graph.track_buffer_ids,
            &self.graph.track_sample_rates,
            &self.tracks,
            &self.graph.track_instrument_types,
        );
        let save_masks = self.state.masked_save_masks();
        let entry = self.state.with_project_scenes_mut(|scenes| {
            let current_scene = scenes.current_scene;
            scenes.save_scene_snapshot_masked(
                current_scene,
                current_snapshot,
                save_masks.0,
                save_masks.1,
                save_masks.2,
            );
            scenes.track_pools.get(track).and_then(|pool| {
                let data = pool.get(pattern_id)?;
                let seq = pool.seq(pattern_id)?.clone();
                let name = pool.name(pattern_id).to_string();
                Some((seq, data, name))
            })
        });
        let Some((seq, data, name)) = entry else {
            return Err(format!(
                "Pattern {} not found on track {}",
                pattern_id.0,
                self.track_number(track)
            ));
        };
        let label = if name.is_empty() {
            format!("Pattern {}", pattern_id.0)
        } else {
            name.clone()
        };
        self.pattern_clip_clipboard = Some(PatternClipClipboard {
            seq,
            data,
            name,
            source_track_id: self.track_registry.id_at(track),
        });
        Ok(label)
    }

    /// Paste the copied MIDI/pattern clip into `slot` of `track` (`None`:
    /// unplaced), replacing any clip currently occupying `slot`. A replaced
    /// clip is deleted, so scenes that played it lose that cell (the pasted
    /// clip joins no scene), and a replaced playing clip silences the track
    /// until the next launch. Pasting onto another MIDI/instrument track keeps
    /// that track's own sound while transferring the copied sequence.
    pub fn paste_pattern_clip_from_clipboard(
        &mut self,
        track: usize,
        slot: Option<usize>,
    ) -> Result<crate::sequencer::PatternId, String> {
        let num_tracks = self.tracks.len();
        if track >= num_tracks {
            return Err(format!("Track {} is out of range", track + 1));
        }
        if self.is_audio_track(track) {
            return Err("Cannot paste a MIDI clip onto an audio track".to_string());
        }
        let clipboard = self
            .pattern_clip_clipboard
            .clone()
            .ok_or_else(|| "Nothing copied".to_string())?;
        let target_track_id = self.track_registry.id_at(track);
        let same_track = clipboard.source_track_id.is_some()
            && clipboard.source_track_id == target_track_id;
        let pasted = self.apply_recorded_scene_structure_mutation("Paste pattern clip", |app| {
            let current_snapshot = app.state.capture_current_pattern_snapshot(
                num_tracks,
                &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates,
                &app.tracks,
                &app.graph.track_instrument_types,
            );
            let save_masks = app.state.masked_save_masks();
            let (new_id, replaced_effective) = app.state.with_project_scenes_mut(|scenes| {
                let current_scene = scenes.current_scene;
                scenes.save_scene_snapshot_masked(
                    current_scene,
                    current_snapshot,
                    save_masks.0,
                    save_masks.1,
                    save_masks.2,
                );
                scenes.ensure_pattern_slots(track);
                let effective_before = scenes.effective_pattern_id(track);
                let mut replaced_effective = false;
                if let Some(dest) = slot {
                    let occupants: Vec<crate::sequencer::PatternId> = scenes
                        .resolved_pattern_slots(track)
                        .into_iter()
                        .filter_map(|(pid, row)| (row == Some(dest)).then_some(pid))
                        .collect();
                    for other in occupants {
                        if effective_before == Some(other) {
                            replaced_effective = true;
                        }
                        scenes.delete_track_pattern(track, other);
                    }
                }
                let data = if same_track {
                    clipboard.data.clone()
                } else {
                    let sound_refs = scenes.effective_sound_refs(track);
                    let pool = scenes.track_pools.get(track);
                    let patch = sound_refs
                        .and_then(|refs| pool.and_then(|p| p.sounds.patches.get(&refs.patch)))
                        .map(|arc| (**arc).clone())
                        .unwrap_or_else(crate::sequencer::Patch::new_default);
                    let mix = sound_refs
                        .and_then(|refs| pool.and_then(|p| p.sounds.mixes.get(&refs.mix)))
                        .map(|arc| (**arc).clone())
                        .unwrap_or_default();
                    crate::sequencer::TrackPatternData::compose(&clipboard.seq, &patch, &mix)
                };
                let pool = scenes
                    .track_pools
                    .get_mut(track)
                    .ok_or_else(|| format!("Track {} has no pattern pool", track + 1))?;
                let id = pool.insert(data);
                pool.slots.insert(id, slot);
                if !clipboard.name.is_empty() {
                    pool.names.insert(id, clipboard.name.clone());
                }
                Ok::<_, String>((id, replaced_effective))
            })?;
            if replaced_effective {
                app.state.clear_live_track_note_content(track);
                app.state.set_scene_silenced(track, true);
                app.state.publish_scheduler_snapshot();
            }
            Ok(new_id)
        })?;
        Ok(pasted)
    }

    /// Insert a brand-new empty MIDI/pattern clip into `slot` of `track`
    /// (`None`: first free slot). Rejects audio tracks and already-occupied
    /// slots. Preserves the track's current sound with per-step p-locks
    /// cleared and never alters scene cell assignments or live playback.
    pub fn insert_empty_pattern_clip(
        &mut self,
        track: usize,
        slot: Option<usize>,
    ) -> Result<crate::sequencer::PatternId, String> {
        let num_tracks = self.tracks.len();
        if track >= num_tracks {
            return Err(format!("Track {} is out of range", track + 1));
        }
        if self.is_audio_track(track) {
            return Err("Cannot insert an empty clip onto an audio track".to_string());
        }
        let fallback_instrument_type = self
            .graph
            .track_instrument_types
            .get(track)
            .copied()
            .unwrap_or(crate::sequencer::InstrumentType::Sampler);
        self.apply_recorded_scene_structure_mutation("Insert empty clip", |app| {
            let current_snapshot = app.state.capture_current_pattern_snapshot(
                num_tracks,
                &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates,
                &app.tracks,
                &app.graph.track_instrument_types,
            );
            let save_masks = app.state.masked_save_masks();
            app.state.with_project_scenes_mut(|scenes| {
                let current_scene = scenes.current_scene;
                scenes.save_scene_snapshot_masked(
                    current_scene,
                    current_snapshot,
                    save_masks.0,
                    save_masks.1,
                    save_masks.2,
                );
                scenes.insert_empty_track_pattern(track, slot, fallback_instrument_type)
            })
        })
    }
}
