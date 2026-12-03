//! Graph-mode sequencer runtime — the engine half of graph-mode `def-sequencer`.
//!
//! A *graph* sequencer is a node field (the *shape*) wired by *edges*, ticked by a
//! native gather/scatter loop. Each grid boundary the engine (1) gathers weighted,
//! delayed contributions along edges into each node's transient input accumulator,
//! (2) runs the node's `:update` rule to decide whether to fire, and (3) scatters a
//! fired node's signal back along its out-edges after a per-node delay.
//!
//! This module owns **only** the timing/ordering/gather-scatter machinery and is
//! deliberately lisp-agnostic: the per-node fire decision is a plain Rust closure
//! (`update_fn`), so the engine is driven directly in unit tests and wired to the
//! scheduler-side lisp VM in `lisp_host.rs`/`scheduler.rs`. This mirrors how
//! [`crate::generator::GeneratorRuntime`] keeps the tick closure external.
//!
//! It is a generalization of the hardcoded neural sequencer (`neural.rs`): the
//! per-neuron `GridBoundaryClock`, the `delay_steps` propagation queue, the
//! `quantize` fire-time snap, and the finest-grid energy decay are all reused here,
//! but over a `Vec`-sized node field with a sparse edge set rather than a fixed
//! 64-neuron dense weight matrix.
//!
//! Status: v1a (grid skeleton) + v1b (payload relay). Nodes accumulate gather into
//! `energy`, fire on a pluggable predicate, propagate after `delay_steps`, and re-emit
//! the incoming payload (Ext 1) with the node's `transpose` added so a seed note
//! ripples and re-pitches on every hop. Edge-state dampening (Ext 2) and the rest of
//! engine reset/seed config (Ext 3) land in v1c — the data carries the fields it needs
//! (`dampening`, `seed_track_mask`, `reset_interval_beats`, `seed_on_reset`).

use crate::generator::{default_resolved, GENERATOR_RESOLUTION_REF_STEPS};
use crate::lisp_host::EmittedAccumulatorEvent;
use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::grid_clock::{next_grid_boundary, sample_time_for_beat};
use crate::neural::NeuralMaxPolySelection;
use crate::sequencer::Timebase;

mod override_slot;
pub use override_slot::{
    graph_group_cells, group_matrix_cell, GraphConfigField, GraphNodeField, GraphOverrideSlot,
    GroupMatrix,
};

/// Reference subdivision used to convert a `Timebase` to beats — only affects
/// `Timebase::Polyrhythm`. Matches the generator/neural convention so all three
/// clocks agree.
pub const GRAPH_RESOLUTION_REF_STEPS: usize = GENERATOR_RESOLUTION_REF_STEPS;

/// Coarsest fallback decay step (quarter note), used when no node declares a
/// resolution. Matches `neural::finest_decay_index`.
const DEFAULT_DECAY_STEP_BEATS: f64 = 0.25;

/// How long a fired graph node stays visible in the runtime telemetry. Matches the
/// native neural visualization hold so both layers read similarly in the UI.
const TRIGGER_VISUAL_HOLD_BEATS: f64 = 0.25;

/// Default per-beat decay of process-authored graph deltas. This is a half-life
/// of approximately 128 beats.
pub const DEFAULT_GRAPH_DELTA_LEAK_PER_BEAT: f32 = 0.9946;
pub const GRAPH_DELTA_EPSILON: f32 = 1e-4;
pub const GRAPH_NODE_DELAY_MIN: f64 = 0.0;
pub const GRAPH_NODE_DELAY_MAX: f64 = 16.0;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum GraphDeltaKey {
    NodeDelay { node: usize },
    NodeParam { node: usize, param: String },
    EdgeParam {
        from: usize,
        to: usize,
        param: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphDeltaEntry {
    pub key: GraphDeltaKey,
    pub delta: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphNudge {
    pub graph_id: u64,
    pub graph_name: String,
    pub key: GraphDeltaKey,
    pub amount: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GraphControlCommand {
    Nudge(GraphNudge),
    Clear {
        graph_id: u64,
        graph_name: String,
    },
    SetLeak {
        graph_id: u64,
        graph_name: String,
        factor: f32,
    },
    /// Reset the graph now, as the periodic bar reset does, or only the
    /// nodes of one neural group (`docs/graph-node-processes-spec.md`
    /// §2.2.2). From a node process the graph fields are filled in by the
    /// runner (`graph-reset!`).
    Reset {
        graph_id: u64,
        graph_name: String,
        group: Option<u8>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GraphDeltaRange {
    pub min: f64,
    pub max: f64,
    pub is_int: bool,
}

impl GraphDeltaRange {
    fn normalized(self) -> Self {
        Self {
            min: self.min.min(self.max),
            max: self.min.max(self.max),
            is_int: self.is_int,
        }
    }

    fn width(self) -> f32 {
        let range = self.normalized();
        (range.max - range.min).max(0.0).min(f32::MAX as f64) as f32
    }
}

/// How a node folds the several edge currents arriving in one boundary into the
/// single `node-input` scalar its `:update` reads. `gather` lives on the edge;
/// `reduce` lives on the node (spec §1.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reduce {
    Sum,
    Max,
    Min,
    Product,
    Count,
}

impl Default for Reduce {
    fn default() -> Self {
        Reduce::Sum
    }
}

impl Reduce {
    /// Fold `incoming` into `acc`. `acc` is the running value; `first` is true when
    /// `incoming` is the first current of the boundary (so `Max`/`Min` seed from it
    /// rather than from a sentinel, and `Count` starts at 1).
    fn fold(self, acc: f64, incoming: f64, first: bool) -> f64 {
        if first {
            return match self {
                Reduce::Count => 1.0,
                _ => incoming,
            };
        }
        match self {
            Reduce::Sum => acc + incoming,
            Reduce::Max => acc.max(incoming),
            Reduce::Min => acc.min(incoming),
            Reduce::Product => acc * incoming,
            Reduce::Count => acc + 1.0,
        }
    }
}

/// How a node picks *which* incoming payload (note/velocity) survives when several
/// propagations deposit into it in one boundary. This is the payload analogue of
/// [`Reduce`]: `reduce` folds the scalar *energy*, `EventSelect` folds the *event*.
/// `Newest` is the historical "last-writer-wins" behavior; the others let a loud seed
/// keep its velocity instead of being clobbered by a decayed neural payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EventSelect {
    /// Last propagation to deposit this boundary wins (historical behavior).
    #[default]
    Newest,
    /// Keep the payload with the highest velocity.
    Loudest,
    /// Prefer an external seed's payload over any non-seed; else newest.
    SeedPriority,
    /// Keep the payload carried by the edge with the largest `gather()`.
    Strongest,
}

impl EventSelect {
    /// Whether an incoming payload should replace the one currently held this boundary.
    /// Ties resolve to the incoming (newest) payload so behavior matches `Newest` when
    /// the deciding field is equal.
    fn prefer(
        self,
        cur_seed: bool,
        cur_strength: f64,
        cur_vel: f32,
        new_seed: bool,
        new_strength: f64,
        new_vel: f32,
    ) -> bool {
        match self {
            EventSelect::Newest => true,
            EventSelect::Loudest => new_vel >= cur_vel,
            EventSelect::Strongest => new_strength >= cur_strength,
            EventSelect::SeedPriority => match (cur_seed, new_seed) {
                (false, true) => true,
                (true, false) => false,
                _ => true,
            },
        }
    }
}

/// How a firing source distributes its outgoing payload across positive outgoing
/// edges. `BroadcastWeighted` is the existing neural-style behavior: every positive
/// edge receives the payload. `WeightedChoice` is Markov-style: exactly one positive
/// outgoing edge is selected with probability proportional to its gathered weight.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum EdgeDistribution {
    #[default]
    BroadcastWeighted,
    WeightedChoice,
}

/// One directed edge in the graph. `weight`/`dampening` are edge fields read by the
/// native gather kernel; `dampening` is mutated at runtime by Ext 2. `delay_steps`
/// is per-edge transport delay; 0 means inherit the source node's `delay_steps`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GraphEdge {
    pub from: usize,
    pub to: usize,
    pub weight: f64,
    pub dampening: f64,
    pub delay_steps: u32,
    pub distribution: EdgeDistribution,
}

/// One materialized graph edge as exposed through runtime visualization. This is a
/// read-only snapshot of [`GraphRuntime`]'s flat edge list; it is not serialized and is
/// never a second source of truth for live dampening.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GraphVisualizationEdge {
    pub from: usize,
    pub to: usize,
    pub weight: f64,
    pub dampening: f64,
    pub delay_steps: u32,
    pub distribution: EdgeDistribution,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GraphVisualizationEvent {
    pub node_index: usize,
    pub track: Option<usize>,
    pub sample_time: u64,
    pub beat: f64,
    pub transpose: f32,
    pub velocity: f32,
}

/// One audible emission's note and gate window, in the scheduler's absolute
/// sample clock (the one `SequencerState::audio_rendered_sample` advances), so
/// the UI can ask "what is this node sounding right now" against the audio
/// clock instead of the lookahead frontier.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GraphSoundingNote {
    pub note: f32,
    pub velocity: f32,
    pub start_sample: u64,
    pub end_sample: u64,
}

impl GraphSoundingNote {
    pub fn is_sounding_at(&self, sample: u64) -> bool {
        self.start_sample <= sample && sample < self.end_sample
    }
}

/// One active parameter-lock emission's effective value and hold window, in
/// the scheduler's absolute sample clock, so p-lock graph UIs can show the
/// effective parameter values each node is sending right now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GraphActiveLockValue {
    pub value: f32,
    pub level: f32,
    pub start_sample: u64,
    pub end_sample: u64,
}

impl GraphActiveLockValue {
    pub fn is_active_at(&self, sample: u64) -> bool {
        self.start_sample <= sample && sample < self.end_sample
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphVisualizationSnapshot {
    pub id: u64,
    pub name: String,
    pub active: bool,
    pub current_beat: f64,
    pub num_nodes: usize,
    pub energy: Vec<f64>,
    pub trigger_activity: Vec<f32>,
    pub node_events: Vec<Option<GraphVisualizationEvent>>,
    pub event_history: Vec<GraphVisualizationEvent>,
    /// Moves whenever `event_history` changed: unique across runtimes and
    /// never reused ([`next_events_stamp`]), so a reader that kept the stamp
    /// of its last read skips an unchanged history without comparing it (0:
    /// no runtime made it).
    pub history_stamp: u64,
    /// Likewise for `node_events` (an emission moves both; a node event
    /// expiring only this one).
    pub node_events_stamp: u64,
    /// Per node, its recent audible notes with gate windows (oldest first,
    /// at most `NODE_SOUNDING_CAP`); filter with `is_sounding_at`.
    pub node_sounding: Vec<Vec<GraphSoundingNote>>,
    /// Per node, its recent effective parameter-lock values with hold windows
    /// (at most `NODE_LOCK_VALUES_CAP`); filter with `is_active_at`.
    pub node_lock_values: Vec<Vec<GraphActiveLockValue>>,
    pub edges: Vec<GraphVisualizationEdge>,
    pub deltas: Vec<GraphDeltaEntry>,
    pub delta_leak_per_beat: f32,
    /// Per-group leaky activity traces (spec §4.4), `NEURAL_GROUP_MAX` entries.
    pub group_activity: Vec<f64>,
    /// Per-group signed threshold offset `Σ_c H[c][g] * activity[c]` (spec §4.5):
    /// positive = suppression, negative = excitation. `NEURAL_GROUP_MAX` entries.
    pub group_suppression: Vec<f64>,
}

const GRAPH_EVENT_HISTORY_CAP: usize = 1024;

/// A fresh [`GraphVisualizationSnapshot::history_stamp`] or
/// `node_events_stamp` (process-wide, from
/// 1; lock-free, so the scheduler may take one per emission).
fn next_events_stamp() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}
/// How many of a node's recent emitted notes `(read (neuron k :key))` sees
/// (`docs/graph-node-processes-spec.md` §4).
pub const NEURON_RECENT_NOTES: usize = 8;
/// How many overlapping notes per node the sounding readout tracks.
pub const NODE_SOUNDING_CAP: usize = 16;
/// How many sounding notes per node the UI readout shows
/// (`graph-node.sounding`).
pub const NODE_SOUNDING_DISPLAY: usize = 8;
/// How many scheduled parameter-lock value entries per node the readout tracks
/// across lookahead windows.
pub const NODE_LOCK_VALUES_CAP: usize = 64;
/// How many active parameter-lock values per node the UI readout shows
/// (`graph-node.lock-values`).
pub const NODE_LOCK_VALUES_DISPLAY: usize = 8;

impl GraphEdge {
    pub fn new(from: usize, to: usize, weight: f64) -> Self {
        Self {
            from,
            to,
            weight,
            dampening: 0.0,
            delay_steps: 0,
            distribution: EdgeDistribution::BroadcastWeighted,
        }
    }

    /// The scalar this edge injects into its target this boundary: `max(0, weight -
    /// dampening)` (spec §2.3 neural case — spike propagation, magnitude independent
    /// of source activation).
    fn gather(self) -> f64 {
        (self.weight - self.dampening).max(0.0)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum GraphDurationSpec {
    Steps {
        value: f64,
    },
    Beats {
        value: f64,
    },
    Timebase {
        index: u8,
    },
    Delay,
    Seed,
    Add {
        items: Vec<GraphDurationSpec>,
    },
    Mul {
        factor: f64,
        item: Box<GraphDurationSpec>,
    },
    Min {
        items: Vec<GraphDurationSpec>,
    },
    Max {
        items: Vec<GraphDurationSpec>,
    },
}

impl Default for GraphDurationSpec {
    fn default() -> Self {
        Self::Steps { value: 1.0 }
    }
}

impl GraphDurationSpec {
    fn resolve_beats(
        &self,
        node_resolution: Timebase,
        node_delay_steps: u32,
        incoming: GraphPayload,
    ) -> f32 {
        fn finite_nonnegative(value: f64) -> f32 {
            if value.is_finite() {
                value.max(0.0) as f32
            } else {
                0.0
            }
        }

        let node_step_beats = node_resolution
            .step_beats(GRAPH_RESOLUTION_REF_STEPS)
            .max(0.0);
        let value = match self {
            Self::Steps { value } => value.max(0.0) * node_step_beats,
            Self::Beats { value } => value.max(0.0),
            Self::Timebase { index } => Timebase::from_index(*index as u32)
                .step_beats(GRAPH_RESOLUTION_REF_STEPS)
                .max(0.0),
            Self::Delay => node_delay_steps as f64 * node_step_beats,
            Self::Seed => incoming.duration_beats as f64,
            Self::Add { items } => items
                .iter()
                .map(|item| item.resolve_beats(node_resolution, node_delay_steps, incoming) as f64)
                .sum(),
            Self::Mul { factor, item } => {
                factor
                    * item
                        .resolve_beats(node_resolution, node_delay_steps, incoming)
                        .max(0.0) as f64
            }
            Self::Min { items } => items
                .iter()
                .map(|item| item.resolve_beats(node_resolution, node_delay_steps, incoming) as f64)
                .reduce(f64::min)
                .unwrap_or(0.0),
            Self::Max { items } => items
                .iter()
                .map(|item| item.resolve_beats(node_resolution, node_delay_steps, incoming) as f64)
                .reduce(f64::max)
                .unwrap_or(0.0),
        };
        finite_nonnegative(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GraphSwingSpec {
    /// Existing sequencer swing convention: 50 is straight, 75 is maximum delayed swing.
    pub amount: f32,
    /// Swing resolution index: 0=1/16, 1=1/8, 2=1/4, 3=1/2.
    pub resolution: u8,
}

impl Default for GraphSwingSpec {
    fn default() -> Self {
        Self {
            amount: 50.0,
            resolution: 0,
        }
    }
}

impl GraphSwingSpec {
    pub fn new(amount: f32, resolution: u8) -> Self {
        Self {
            amount: amount.clamp(50.0, 75.0),
            resolution: resolution.min(3),
        }
    }

    fn resolution_beats(self) -> f64 {
        match self.resolution {
            1 => 0.5,
            2 => 1.0,
            3 => 2.0,
            _ => 0.25,
        }
    }

    fn apply_to_timing(self, sample_time: u64, beats: f64, samples_per_quarter: f64) -> (u64, f64) {
        if self.amount <= 50.0 || !samples_per_quarter.is_finite() || samples_per_quarter <= 0.0 {
            return (sample_time, beats);
        }
        let resolution_beats = self.resolution_beats().max(1e-9);
        let bucket = ((beats + 1e-9) / resolution_beats).floor() as u64;
        if bucket % 2 == 0 {
            return (sample_time, beats);
        }
        let delay_beats = ((self.amount as f64 / 100.0) - 0.5) * 2.0 * resolution_beats;
        let delay_samples = (delay_beats * samples_per_quarter).round().max(0.0) as u64;
        (
            sample_time.saturating_add(delay_samples),
            beats + delay_beats.max(0.0),
        )
    }
}

/// Per-instance node configuration. These are the **intrinsic** fields the engine
/// reads to schedule/route (spec §2.2); they are prototype defaults but per-instance
/// editable. `seed_track_mask` is the resolved `seed-from` track set (Ext 1/§4).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectGraphRouteOverride {
    None,
    Track(usize),
    /// A generator (a jaki instance, by id): fires gate it instead of sounding
    /// a note (docs/jaki-trig-modes-spec.md §6).
    Generator(u64),
    /// A generator whose pattern each fire restarts, in any mode (spec §5).
    GeneratorRestart(u64),
}

impl ProjectGraphRouteOverride {
    fn to_route(&self) -> Option<usize> {
        match self {
            Self::None | Self::Generator(_) | Self::GeneratorRestart(_) => None,
            Self::Track(track) => Some(*track),
        }
    }

    fn to_gate_target(&self) -> Option<GateTarget> {
        match self {
            Self::Generator(id) => Some(GateTarget { id: *id, restart: false }),
            Self::GeneratorRestart(id) => Some(GateTarget { id: *id, restart: true }),
            Self::None | Self::Track(_) => None,
        }
    }
}

/// The generator a node's fires reach instead of a track
/// (docs/jaki-trig-modes-spec.md §6): each fire gates it, or with `restart`
/// only restarts its pattern (§5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GateTarget {
    pub id: u64,
    pub restart: bool,
}

/// Deserialize a `Vec<u8>` that may have been serialized as a bare integer by an
/// older single-value format. Keeps p-locked patterns saved before resolution/quantize
/// became round-robin cycles loadable.
fn de_u8_cycle<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(u8),
        Many(Vec<u8>),
    }
    Ok(match OneOrMany::deserialize(deserializer)? {
        OneOrMany::One(value) => vec![value],
        OneOrMany::Many(values) => values,
    })
}

/// Same as [`de_u8_cycle`] but through an `Option` (an absent field stays `None`).
fn de_opt_u8_cycle<'de, D>(deserializer: D) -> Result<Option<Vec<u8>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(u8),
        Many(Vec<u8>),
    }
    Ok(
        Option::<OneOrMany>::deserialize(deserializer)?.map(|value| match value {
            OneOrMany::One(value) => vec![value],
            OneOrMany::Many(values) => values,
        }),
    )
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectGraphQuantizeOverride {
    Off,
    /// A round-robin cycle of timebase indices, advanced one slot per fire. A bare
    /// integer from the legacy single-value format still loads (see [`de_u8_cycle`]).
    Timebase(#[serde(deserialize_with = "de_u8_cycle")] Vec<u8>),
}

impl ProjectGraphQuantizeOverride {
    /// Expand to a per-fire cycle of resolved quantize grids (`None` = quantize off).
    /// Empty/`Off` collapses to a single `None` slot.
    fn to_quantize_cycle(&self) -> Vec<Option<Timebase>> {
        match self {
            Self::Off => vec![None],
            Self::Timebase(indices) if indices.is_empty() => vec![None],
            Self::Timebase(indices) => indices
                .iter()
                .map(|index| Some(Timebase::from_index(*index as u32)))
                .collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectGraphSeedFrom {
    Route,
    Tracks(Vec<usize>),
}

impl From<&SeedFrom> for ProjectGraphSeedFrom {
    fn from(value: &SeedFrom) -> Self {
        match value {
            SeedFrom::Route => Self::Route,
            SeedFrom::Tracks(tracks) => Self::Tracks(tracks.clone()),
        }
    }
}

impl From<&ProjectGraphSeedFrom> for SeedFrom {
    fn from(value: &ProjectGraphSeedFrom) -> Self {
        match value {
            ProjectGraphSeedFrom::Route => Self::Route,
            ProjectGraphSeedFrom::Tracks(tracks) => Self::Tracks(tracks.clone()),
        }
    }
}

/// Max neural groups in v1 (A–D), neural-groups spec §3.1.
pub const NEURAL_GROUP_MAX: u8 = 4;
/// Cell count of the k×k group matrices (`G` gain / `H` coupling), stored row-major
/// as flat vecs indexed `[from_group * NEURAL_GROUP_MAX + to_group]`.
pub const NEURAL_GROUP_CELLS: usize = (NEURAL_GROUP_MAX as usize) * (NEURAL_GROUP_MAX as usize);
/// `G` propagation-gain cell range (neural-groups spec §3.2). All-ones is inert.
pub const GROUP_GAIN_DEFAULT: f64 = 1.0;
pub const GROUP_GAIN_MIN: f64 = 0.0;
pub const GROUP_GAIN_MAX: f64 = 2.0;
/// `H` activity→threshold coupling cell range (spec §3.2). All-zeros is inert.
pub const GROUP_COUPLING_DEFAULT: f64 = 0.0;
pub const GROUP_COUPLING_MIN: f64 = -2.0;
pub const GROUP_COUPLING_MAX: f64 = 2.0;
/// Per-beat decay of the per-group activity trace (spec §4.4).
pub const GROUP_TRACE_DECAY_DEFAULT: f64 = 0.5;
/// Global multiplier on the whole `H` matrix (spec §4.5). 1 = the authored
/// cells as-is; 0 = coupling layer off. Lets a patch tame a sensitive matrix
/// without retouching sixteen cells.
pub const GROUP_COUPLING_SCALE_DEFAULT: f64 = 1.0;
pub const GROUP_COUPLING_SCALE_MAX: f64 = 2.0;
/// Fraction of a node's authored threshold that excitation (negative `H`) can
/// never push `θ_eff` below (spec §4.5). At 0 a fully excited group fires on
/// zero energy ("guaranteed wake-up"), which self-oscillates far too easily;
/// the default keeps a quarter of the authored threshold so a node still needs
/// real incoming energy to fire.
pub const GROUP_EXCITE_FLOOR_DEFAULT: f64 = 0.25;
/// Activity trace clamp ceiling (spec §4.4).
const GROUP_ACTIVITY_MAX: f64 = 4.0;

/// Force a group matrix to the dense `NEURAL_GROUP_CELLS` shape on ingest into the
/// runtime. Paired with `node_group_index`'s clamp, this makes every group-matrix
/// read provably in range without a per-read bounds check.
fn dense_group_matrix(mut cells: Vec<f64>, default: f64) -> Vec<f64> {
    cells.resize(NEURAL_GROUP_CELLS, default);
    cells
}

/// Clamp an optional flat k×k override into a dense `NEURAL_GROUP_CELLS` vec.
fn normalized_group_matrix(cells: Option<&Vec<f64>>, default: f64, min: f64, max: f64) -> Vec<f64> {
    let mut normalized = vec![default; NEURAL_GROUP_CELLS];
    if let Some(cells) = cells {
        for (idx, value) in cells.iter().take(NEURAL_GROUP_CELLS).enumerate() {
            if value.is_finite() {
                normalized[idx] = value.clamp(min, max);
            }
        }
    }
    normalized
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectGraphNodeIntrinsicOverride {
    pub group: String,
    pub instance: usize,
    /// A round-robin cycle of resolution timebase indices, advanced one slot per fire.
    /// A bare integer from the legacy single-value format still loads.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_opt_u8_cycle"
    )]
    pub resolution: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_steps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantize: Option<ProjectGraphQuantizeOverride>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<ProjectGraphRouteOverride>,
    /// The drum-rack pad variant a routed node's hits play
    /// (docs/rack-pad-variants-spec.md §7); `None`/0 is the plain pad.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_variant: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_from: Option<ProjectGraphSeedFrom>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_on_reset: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<GraphDurationSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub swing: Option<GraphSwingSpec>,
    /// Neural-group (cluster) assignment, `docs/neural-groups-spec.md` §3.1. The
    /// lisp-facing keyword is `:group`; the Rust name dodges the `group` field above,
    /// which holds the prototype name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neural_group: Option<u8>,
    /// The node's process patch (`docs/graph-node-processes-spec.md`): track
    /// process slots that run on the fire payload before it is emitted and
    /// scattered. `None` = empty chain. Slots here are always node-local, never
    /// project-layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_chain: Option<crate::process::TrackProcessChain>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectGraphNodeParamOverride {
    pub group: String,
    pub instance: usize,
    pub param: String,
    pub value: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectGraphEdgeParamOverride {
    pub group: String,
    pub from: usize,
    pub to: usize,
    pub param: String,
    pub value: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectGraphOverrides {
    pub sequencer_id: u64,
    pub sequencer_name: String,
    #[serde(default)]
    pub node_intrinsics: Vec<ProjectGraphNodeIntrinsicOverride>,
    #[serde(default)]
    pub node_params: Vec<ProjectGraphNodeParamOverride>,
    #[serde(default)]
    pub edge_params: Vec<ProjectGraphEdgeParamOverride>,
    /// Sequencer-level overrides (None = inherit the manifest default).
    #[serde(default)]
    pub reset_every_beats: Option<f64>,
    #[serde(default)]
    pub max_poly: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_poly_selection: Option<NeuralMaxPolySelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_count: Option<u32>,
    /// `G` — flat k×k propagation-gain matrix over neural groups (spec §4.3),
    /// row-major `[from_group * NEURAL_GROUP_MAX + to_group]`. None = all-ones (inert).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_gain: Option<Vec<f64>>,
    /// `H` — flat k×k activity→threshold coupling matrix (spec §4.5),
    /// row-major `[active_group * NEURAL_GROUP_MAX + target_group]`. None = all-zeros (inert).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_coupling: Option<Vec<f64>>,
    /// Per-beat decay of the per-group activity trace (spec §4.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_trace_decay: Option<f64>,
    /// Global multiplier applied to every `H` cell (spec §4.5). None = 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_coupling_scale: Option<f64>,
    /// Floor on `θ_eff` as a fraction of the authored threshold (spec §4.5).
    /// None = `GROUP_EXCITE_FLOOR_DEFAULT`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_excite_floor: Option<f64>,
    /// `None` = project-owned: routes and seed tracks are track indices and the
    /// overrides live in the project scene. `Some(group id)` = owned by that
    /// drum rack: routes and seed tracks are MEMBER indices into the rack, the
    /// sequencer instance is namespaced by the rack, and the scheduler resolves
    /// member -> track through the rack membership published with the snapshot
    /// (`docs/rack-clips-and-break-kits-spec.md` §5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_rack: Option<u64>,
}

/// One drum rack's member tracks, in member order, as the sequencer state
/// mirrors them for route resolution (`App::publish_rack_choke_runtime`
/// republishes the mirror whenever group topology changes).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RackMembership {
    pub group_id: u64,
    pub members: Vec<usize>,
}

pub fn rack_members<'a>(memberships: &'a [RackMembership], group_id: u64) -> Option<&'a [usize]> {
    memberships
        .iter()
        .find(|membership| membership.group_id == group_id)
        .map(|membership| membership.members.as_slice())
}

/// Turn a rack-owned config's member-relative routes and seed masks into track
/// indices. A member index the rack no longer has routes nowhere. Project-owned
/// manifests (`owner_rack == None`) pass through untouched.
pub fn resolve_rack_member_routes(
    config: &mut GraphRuntimeConfig,
    owner_rack: Option<u64>,
    memberships: &[RackMembership],
) {
    let Some(group_id) = owner_rack else {
        return;
    };
    let members = rack_members(memberships, group_id).unwrap_or(&[]);
    for node in &mut config.nodes {
        node.route = node.route.and_then(|member| members.get(member).copied());
        let mut mask = 0u128;
        for (member, track) in members.iter().enumerate().take(128) {
            if node.seed_track_mask & (1u128 << member) != 0 && *track < 128 {
                mask |= 1u128 << *track;
            }
        }
        node.seed_track_mask = mask;
    }
}

impl ProjectGraphOverrides {
    /// Remap member-relative routes after member `removed` left the owning
    /// rack: nodes routed to it go silent, later members shift down one.
    /// Project-owned overrides are untouched.
    pub fn remap_after_rack_member_removed(&mut self, group_id: u64, removed: usize) -> bool {
        if self.owner_rack != Some(group_id) {
            return false;
        }
        let shift = |member: usize| -> Option<usize> {
            match member.cmp(&removed) {
                std::cmp::Ordering::Less => Some(member),
                std::cmp::Ordering::Equal => None,
                std::cmp::Ordering::Greater => Some(member - 1),
            }
        };
        let mut changed = false;
        for intrinsic in &mut self.node_intrinsics {
            if let Some(ProjectGraphRouteOverride::Track(member)) = intrinsic.route {
                let next = shift(member)
                    .map(ProjectGraphRouteOverride::Track)
                    .unwrap_or(ProjectGraphRouteOverride::None);
                if Some(&next) != intrinsic.route.as_ref() {
                    intrinsic.route = Some(next);
                    changed = true;
                }
            }
            if let Some(ProjectGraphSeedFrom::Tracks(members)) = &intrinsic.seed_from {
                let next: Vec<usize> = members.iter().filter_map(|m| shift(*m)).collect();
                if &next != members {
                    intrinsic.seed_from = Some(ProjectGraphSeedFrom::Tracks(next));
                    changed = true;
                }
            }
        }
        changed
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GraphNode {
    /// The resolution in effect at the node's current cycle position. Kept in sync with
    /// `resolution_cycle[cycle_pos]` by the runtime so every read site (eval grid,
    /// duration resolve) sees the live slot without threading the cycle through.
    pub resolution: Timebase,
    /// Round-robin cycle of resolutions, advanced one slot per fire. Always non-empty;
    /// a length-1 cycle is the ordinary static-resolution case.
    pub resolution_cycle: Vec<Timebase>,
    pub delay_steps: u32,
    /// The quantize grid in effect at the current cycle position (`None` = off), kept in
    /// sync with `quantize_cycle[cycle_pos]`.
    pub quantize: Option<Timebase>,
    /// Round-robin cycle of quantize grids, advanced one slot per fire. Always non-empty.
    pub quantize_cycle: Vec<Option<Timebase>>,
    pub route: Option<usize>,
    /// The pad variant the routed track's hits play (0 = plain pad); rides
    /// each emission as `step-param:variant` (rack pad variants spec §7).
    pub route_variant: u32,
    /// The generator this node's fires gate (or restart) instead of sounding
    /// a note (docs/jaki-trig-modes-spec.md §6); `route` is `None` when set.
    pub gate_target: Option<GateTarget>,
    pub seed_track_mask: u128,
    pub reduce: Reduce,
    /// Which incoming payload survives when several arrive in one boundary (Layer A).
    pub event_select: EventSelect,
    /// Initial value of the `energy` state cell on reset/seed (per-node, spec §3.3).
    pub seed_on_reset: f64,
    /// Per-node authoring override that also emits a track hit at periodic reset
    /// boundaries. Manifest-wide reset energy remains energy-only for compatibility
    /// with graphs that use it as a bias.
    pub trigger_on_reset: bool,
    /// Semitone offset added to the carried payload note each time this node fires
    /// (Ext 1). Mirrors `neural`'s per-neuron `transpose`; the engine applies it on the
    /// default emit path so the cascade works with a bare threshold `:update`.
    pub transpose: f32,
    /// Threshold cached from params for native max-poly propagation scoring.
    pub threshold: f64,
    /// Musical gate duration policy for emitted graph triggers.
    pub duration: GraphDurationSpec,
    /// Timing swing policy for graph triggers.
    pub swing: GraphSwingSpec,
    /// Cluster assignment for group-scoped control (neural-groups spec §3.1),
    /// clamped to `0..NEURAL_GROUP_MAX`. Inert until per-group arbitration lands.
    pub neural_group: u8,
    /// Process patch run on every accepted fire (spec §2). Empty = no hook.
    pub process_chain: crate::process::TrackProcessChain,
}

impl Default for GraphNode {
    fn default() -> Self {
        Self {
            resolution: Timebase::Sixteenth,
            resolution_cycle: vec![Timebase::Sixteenth],
            delay_steps: 0,
            quantize: None,
            quantize_cycle: vec![None],
            route: None,
            route_variant: 0,
            gate_target: None,
            seed_track_mask: 0,
            reduce: Reduce::Sum,
            event_select: EventSelect::Newest,
            seed_on_reset: 0.0,
            trigger_on_reset: false,
            transpose: 0.0,
            threshold: 1.0,
            duration: GraphDurationSpec::default(),
            swing: GraphSwingSpec::default(),
            neural_group: 0,
            process_chain: crate::process::TrackProcessChain::default(),
        }
    }
}

/// The payload that rides along an edge with a spike (Ext 1, spec §3.1): the seed
/// event (note / velocity) that originated from a step trigger and ripples through the
/// net, re-pitched on every hop. A firing node re-emits its incoming payload with its
/// own `transpose` added — the running sum of transposes around a feedback cycle is
/// the Aphex-Twin melodic-cascade behavior.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GraphPayload {
    /// Accumulated transpose (semitone offset) carried by the signal.
    pub note: f32,
    pub velocity: f32,
    /// Resolved musical gate duration in quarter-note beats.
    pub duration_beats: f32,
    /// General-purpose carried scalar channels propagated along edges
    /// (e.g. normalized accumulating and decaying parameter carriers).
    pub aux: [f32; 4],
}

impl Default for GraphPayload {
    fn default() -> Self {
        Self {
            note: 0.0,
            velocity: 1.0,
            duration_beats: 0.25,
            aux: [0.0, 1.0, 0.0, 0.0],
        }
    }
}

/// A firing's shaped event, built by `(emit …)` in a node's `:update` (Ext B). Each
/// field is optional: an unset field *relays the incoming payload verbatim* (no
/// implicit transpose), so the author owns exactly what they name and nothing else.
/// When a firing carries no `EmitSpec` at all (the `:update` returned a bare truthy
/// value), `commit_firing` falls back to the legacy relay + `transpose` so the native
/// neuron drop-in keeps working unchanged.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EmitSpec {
    /// Absolute emitted/propagated note (semitone offset). `None` relays `in-note`.
    pub note: Option<f32>,
    /// Absolute emitted/propagated velocity. `None` relays `in-vel`.
    pub velocity: Option<f32>,
    /// Emitted/propagated duration policy. `None` falls back to the node duration policy.
    pub duration: Option<GraphDurationSpec>,
    /// Emitted timing swing policy. `None` falls back to the node swing policy.
    pub swing: Option<GraphSwingSpec>,
    /// General-purpose carried scalar overrides (`:aux0`..`:aux3`). `None` relays incoming.
    pub aux: [Option<f32>; 4],
    /// When true, emit a trigless / hit-window parameter lock instead of triggering a note.
    pub lock: bool,
    /// Named parameter locks (`:params (list label value ...)`) attached to this emission
    /// (targeting the node's own routed track).
    pub named_params: Vec<(crate::process::ParamRef, f32)>,
    /// Explicit per-track parameter locks (`:targets (list (list track label value) ...)`)
    /// so a single `:lock true` firing can modulate multiple parameters across multiple tracks.
    pub lock_targets: Vec<(usize, crate::process::ParamRef, f32)>,
}

/// Context passed to the per-node `:update` predicate at one evaluation boundary.
/// Carries only musical/symbolic coordinates and the node's resolved input — never
/// samples (the engine owns all sample math).
/// What the engine hands the host when an accepted fire is about to emit
/// (`docs/graph-node-processes-spec.md` §2.2). The host runs the node's process
/// patch on `payload` and says whether the emission is audible.
#[derive(Clone, Debug)]
pub struct NodeEmitContext {
    pub node_index: usize,
    /// The fire's musical position and sample.
    pub beat: f64,
    pub sample_time: u64,
    /// The node's resolved route track, if any.
    pub route: Option<usize>,
    /// The node's resolution in quarter-note beats.
    pub step_beats: f32,
    /// The node's process patch. Empty chains never reach the hook.
    pub process_chain: crate::process::TrackProcessChain,
    /// Every node's recent emitted notes (oldest first), for neuron-sourced
    /// harmony reads inside the patch (spec §4).
    pub neuron_recent_notes: Vec<Vec<f32>>,
    /// True on the node's first fire after a graph (or group) reset
    /// (`(reset-fired?)` in the patch).
    pub after_reset: bool,
}

/// The host side of `process_block`: the per-node fire predicate plus the
/// emit-time hook. Plain `FnMut(&NodeEval) -> NodeFire` closures implement it
/// with a no-op hook, so unit tests and legacy callers are unchanged.
pub trait GraphDriver {
    fn update(&mut self, eval: &NodeEval) -> NodeFire;
    /// Run the node's process patch on the payload that is about to be emitted
    /// AND scattered. Return `false` to mute the emission (a `veto!`); the fire
    /// still scatters, zeroes energy and advances its cycle (spec §2.2).
    fn emit(&mut self, _ctx: &NodeEmitContext, _payload: &mut GraphPayload) -> bool {
        true
    }
    /// Extra propagation delay, in the node's steps, that the patch just run
    /// by `emit` asked for (a write to the `delay` payload field). Read once
    /// per fire, right after `emit`; applies to this fire's outgoing
    /// propagations only. Default: none.
    fn take_delay_offset_steps(&mut self) -> f32 {
        0.0
    }
    /// Resets the patch just run by `emit` asked for (`graph-reset!`): one
    /// entry per request, `None` = whole graph, `Some(group)` = that neural
    /// group. Read once per fire, right after `emit`.
    fn take_reset_requests(&mut self) -> Vec<Option<u8>> {
        Vec::new()
    }
}

impl<D: GraphDriver + ?Sized> GraphDriver for &mut D {
    fn update(&mut self, eval: &NodeEval) -> NodeFire {
        (**self).update(eval)
    }
    fn emit(&mut self, ctx: &NodeEmitContext, payload: &mut GraphPayload) -> bool {
        (**self).emit(ctx, payload)
    }
    fn take_delay_offset_steps(&mut self) -> f32 {
        (**self).take_delay_offset_steps()
    }
    fn take_reset_requests(&mut self) -> Vec<Option<u8>> {
        (**self).take_reset_requests()
    }
}

/// Adapts a bare fire-predicate closure to `GraphDriver` (no emit hook).
pub struct FnDriver<F>(pub F);

impl<F: FnMut(&NodeEval) -> NodeFire> GraphDriver for FnDriver<F> {
    fn update(&mut self, eval: &NodeEval) -> NodeFire {
        (self.0)(eval)
    }
}

#[derive(Clone, Debug)]
pub struct NodeEval {
    pub node_index: usize,
    /// The reduced gather result this boundary (`node-input`). 0 when nothing arrived.
    pub input: f64,
    /// The node's integrated `energy` state *after* folding `input` in this boundary.
    pub energy: f64,
    /// 0-based count of this node's evaluation boundaries since reset (`node-tick`).
    pub tick_index: u64,
    /// Musical position of this boundary in quarter-note beats.
    pub beat: f64,
    /// Resolved node resolution for this instance.
    pub resolution: Timebase,
    /// Resolved node propagation delay for this instance.
    pub delay_steps: u32,
    /// The payload that arrived this boundary (`node-input-event`), if any.
    pub input_event: Option<GraphPayload>,
    /// Behavioral params for this node instance: prototype defaults plus sparse
    /// per-pattern overrides.
    pub params: HashMap<String, f64>,
    /// Persistent author-defined state cells for this node (`node-state` / `set-state!`).
    pub state: HashMap<String, f64>,
}

/// The decision returned by a node's `:update`. v1a: just whether it fired and the
/// energy to retain if it does *not* fire (so the engine can keep accumulation/decay
/// bookkeeping out of the closure while still letting the rule own the threshold).
#[derive(Clone, Debug, Default)]
pub struct NodeFire {
    pub fired: bool,
    /// The shaped event from `(emit …)`, if the rule emitted one (Ext B). `None` means
    /// the legacy default (relay incoming payload + this node's `transpose`).
    pub emit: Option<EmitSpec>,
    /// If true on an accepted firing, clear the whole graph's runtime state after all
    /// accepted firings at this boundary have emitted.
    pub reset_graph_state: bool,
    /// If set, commit-time edge-state mutation for incoming edges that actually
    /// triggered this node this eval.
    pub dampen_incoming: Option<f64>,
    /// If set, non-fire recovery factor for all incoming edges.
    pub recover_incoming: Option<f64>,
    /// Persistent author state mutations written via `node-set!` / `set-state!`.
    pub state_writes: Vec<(String, f64)>,
}

/// One firing resolved to an absolute sample time, tagged with the node index for the
/// deterministic `(sample_time, node_index)` ordering shared with the neural and
/// generator runtimes.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphEmission {
    pub sample_time: u64,
    /// The fire's STRAIGHT beat: the node boundary after `:quantize`, before
    /// the node's own swing. A rack groove keys on it (rack groove spec
    /// §Sites 2), so a groove lands the same whether the pad was hit by a
    /// step or by a node.
    pub grid_beats: f64,
    pub node_index: usize,
    /// When true, this emission is a trigless / hit-window parameter lock rather
    /// than a note trigger.
    pub lock: bool,
    /// Explicit per-track parameter locks from `(emit :lock true :targets ...)`.
    pub lock_targets: Vec<(usize, crate::process::ParamRef, f32)>,
    pub event: EmittedAccumulatorEvent,
}

/// A scatter scheduled to deposit along a fired node's out-edges after a delay,
/// counted down in integer boundary steps (mirrors `neural::DelayedPropagation`).
#[derive(Clone, Copy, Debug)]
struct GraphPropagation {
    remaining_steps: u32,
    ready_after_beats: f64,
    payload: GraphPayload,
    external_seed: bool,
    edge_index: usize,
}

/// A fired node awaiting `max_poly` selection within one boundary.
#[derive(Clone, Debug)]
struct GraphFiringCandidate {
    node_index: usize,
    fire_sample: u64,
    fire_beats: f64,
    /// `fire_beats` before the node's swing (see `GraphEmission::grid_beats`).
    grid_beats: f64,
    emit: Option<EmitSpec>,
    reset_graph_state: bool,
    dampen_incoming: Option<f64>,
    /// The velocity this firing would emit, for velocity-aware `max_poly` selection.
    velocity: f32,
    /// The note this firing would emit, for transpose-aware `max_poly` selection.
    note: f32,
    /// Whether the surviving incoming payload originated from an external seed, for
    /// `seed-first` `max_poly` selection.
    from_seed: bool,
}

/// Fully materialized, override-resolved graph configuration.
///
/// This is deliberately separate from [`GraphRuntime`]'s mutable state so live UI
/// edits can update routes, delays, params, and weights without replacing energy,
/// pending propagations, RNG, or dampening state.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphRuntimeConfig {
    pub id: u64,
    pub name: String,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub edge_default_dampening: Vec<f64>,
    pub out_edges: Vec<Vec<usize>>,
    pub in_edges: Vec<Vec<usize>>,
    pub energy_decay: f64,
    pub reset_interval_beats: f64,
    pub max_poly: u32,
    pub max_poly_selection: NeuralMaxPolySelection,
    pub default_duration: GraphDurationSpec,
    pub default_swing: GraphSwingSpec,
    pub node_params: Vec<HashMap<String, f64>>,
    pub node_param_ranges: HashMap<String, GraphDeltaRange>,
    pub edge_param_ranges: HashMap<String, GraphDeltaRange>,
    /// `G` gain matrix, dense `NEURAL_GROUP_CELLS` (spec §4.3). All-ones = inert.
    pub group_gain: Vec<f64>,
    /// `H` coupling matrix, dense `NEURAL_GROUP_CELLS` (spec §4.5). All-zeros = inert.
    pub group_coupling: Vec<f64>,
    /// Per-beat activity trace decay (spec §4.4).
    pub group_trace_decay: f64,
    /// Global multiplier on `group_coupling` (spec §4.5).
    pub group_coupling_scale: f64,
    /// Excitation floor as a fraction of the authored threshold (spec §4.5).
    pub group_excite_floor: f64,
}

impl GraphRuntimeConfig {
    pub fn new(
        id: u64,
        name: String,
        nodes: Vec<GraphNode>,
        edges: Vec<GraphEdge>,
        energy_decay: f64,
        reset_interval_beats: f64,
        max_poly: u32,
        max_poly_selection: NeuralMaxPolySelection,
        default_duration: GraphDurationSpec,
        default_swing: GraphSwingSpec,
        node_params: Vec<HashMap<String, f64>>,
    ) -> Self {
        let num_nodes = nodes.len();
        let mut out_edges = vec![Vec::new(); num_nodes];
        let mut in_edges = vec![Vec::new(); num_nodes];
        for (edge_idx, edge) in edges.iter().enumerate() {
            if edge.from < num_nodes {
                out_edges[edge.from].push(edge_idx);
            }
            if edge.to < num_nodes {
                in_edges[edge.to].push(edge_idx);
            }
        }
        let edge_default_dampening = edges.iter().map(|edge| edge.dampening).collect();
        Self {
            id,
            name,
            nodes,
            edges,
            edge_default_dampening,
            out_edges,
            in_edges,
            energy_decay: energy_decay.clamp(0.0, 1.0),
            reset_interval_beats: reset_interval_beats.max(0.0),
            max_poly,
            max_poly_selection,
            default_duration,
            default_swing,
            node_params: normalized_node_params(num_nodes, node_params),
            node_param_ranges: HashMap::new(),
            edge_param_ranges: HashMap::new(),
            group_gain: vec![GROUP_GAIN_DEFAULT; NEURAL_GROUP_CELLS],
            group_coupling: vec![GROUP_COUPLING_DEFAULT; NEURAL_GROUP_CELLS],
            group_trace_decay: GROUP_TRACE_DECAY_DEFAULT,
            group_coupling_scale: GROUP_COUPLING_SCALE_DEFAULT,
            group_excite_floor: GROUP_EXCITE_FLOOR_DEFAULT,
        }
    }

    fn num_nodes(&self) -> usize {
        self.nodes.len()
    }
}

/// The runtime for one graph-mode `def-sequencer`. Structure-of-arrays over the
/// shape; sparse edge set; per-node clocks. Reconciled by id like the generator
/// runtime so hot-reloads preserve live state on compatible edits.
#[derive(Clone, Debug)]
pub struct GraphRuntime {
    pub id: u64,
    pub name: String,
    active: bool,
    num_nodes: usize,

    // ── per-node config (SoA) ──
    nodes: Vec<GraphNode>,

    // ── edges ──
    edges: Vec<GraphEdge>,
    edge_default_dampening: Vec<f64>,
    out_edges: Vec<Vec<usize>>, // node -> edge indices originating there
    in_edges: Vec<Vec<usize>>,  // node -> edge indices terminating there (Ext 2)

    // ── sequencer-level engine config ──
    energy_decay: f64,
    reset_interval_beats: f64,
    max_poly: u32,
    max_poly_selection: NeuralMaxPolySelection,
    default_duration: GraphDurationSpec,
    default_swing: GraphSwingSpec,
    random_state: u64,
    /// Per node, its last `NEURON_RECENT_NOTES` emitted notes, oldest first.
    node_recent_notes: Vec<Vec<f32>>,
    /// Per node, audible notes whose gate may still be open at the audio
    /// clock. Deliberately untouched by resets: a reset does not cut notes
    /// that are already scheduled.
    node_sounding: Vec<Vec<GraphSoundingNote>>,
    /// Per node, effective parameter-lock values whose hold window may still be
    /// active at the audio clock. Untouched by resets for the same reason.
    node_lock_values: Vec<Vec<GraphActiveLockValue>>,
    /// `samples_per_quarter` of the block being processed, for gate ends.
    block_samples_per_quarter: f64,
    /// Per node: a reset (periodic, fire-authored or `graph-reset!`) happened
    /// since the node last fired. Read into `NodeEmitContext::after_reset`
    /// and cleared by the fire, so a patch sees it exactly once.
    after_reset: Vec<bool>,
    /// Beat of a transport rewind no block has run past yet. A config
    /// applied on that beat (the first song row's) re-runs the rewind, so
    /// the beat's reset seeds come from the config that plays it.
    rewound_at: Option<f64>,
    /// `graph-reset!` requests collected while committing a boundary's (or a
    /// reset seed's) fires, applied once those commits are done: the
    /// requesting node and the group (`None` = whole graph).
    requested_resets: Vec<(usize, Option<u8>)>,
    /// The last boundary the block loop evaluated (for resets requested
    /// from outside the block, e.g. a track process).
    last_boundary_beats: f64,
    /// Which nodes won the most recent `max_poly` arbitration, indexed by node.
    /// The "previous state" that `markov` selection draws its transition
    /// weights from. Cleared on reset.
    last_accepted: Vec<bool>,
    /// `G` gain matrix over neural groups, dense row-major (spec §4.3).
    group_gain: Vec<f64>,
    /// `H` activity→threshold coupling matrix, dense row-major (spec §4.5).
    group_coupling: Vec<f64>,
    /// Per-beat decay factor of `group_activity` (spec §4.4).
    group_trace_decay: f64,
    /// Global multiplier on `group_coupling` (spec §4.5).
    group_coupling_scale: f64,
    /// Excitation floor as a fraction of the authored threshold (spec §4.5).
    group_excite_floor: f64,

    // ── ephemeral process regulation ──
    authored_nodes: Vec<GraphNode>,
    authored_edges: Vec<GraphEdge>,
    authored_node_params: Vec<HashMap<String, f64>>,
    node_param_ranges: HashMap<String, GraphDeltaRange>,
    edge_param_ranges: HashMap<String, GraphDeltaRange>,
    deltas: HashMap<GraphDeltaKey, f32>,
    delta_leak_per_beat: f32,

    // ── per-node runtime state ──
    node_params: Vec<HashMap<String, f64>>,
    energy: Vec<f64>,
    trigger_activity: Vec<f32>,
    trigger_visual_until_beats: Vec<f64>,
    node_events: Vec<Option<GraphVisualizationEvent>>,
    event_history: Vec<GraphVisualizationEvent>,
    /// Taken anew whenever `event_history`, and `node_events`, change (see
    /// [`GraphVisualizationSnapshot::history_stamp`]).
    history_stamp: u64,
    node_events_stamp: u64,
    input_accum: Vec<f64>,
    input_seen: Vec<bool>,
    /// The payload that last arrived at each node (Ext 1), consumed by its next fire.
    source_event: Vec<Option<GraphPayload>>,
    /// Per-node, valid for the current boundary only (gated by `input_seen`): whether the
    /// held `source_event` came from an external seed, and the `gather()` strength of the
    /// edge that delivered it. Used by `EventSelect::SeedPriority` / `Strongest`.
    source_event_seed: Vec<bool>,
    source_event_strength: Vec<f64>,
    tick_count: Vec<u64>,
    /// Round-robin position into each node's `resolution_cycle` / `quantize_cycle`,
    /// advanced one slot per *accepted fire* (not per evaluation, unlike `tick_count`)
    /// and zeroed on reset. The node's live `resolution`/`quantize` mirror the slot here.
    cycle_pos: Vec<usize>,
    pending: Vec<Vec<GraphPropagation>>,
    /// Edge indices that contributed positive current to each target since that target
    /// last evaluated. Cleared when the target's update/recovery path commits.
    incoming_triggers: Vec<Vec<usize>>,
    /// Per-group leaky firing-rate trace (spec §4.4), member-count normalized. Runtime
    /// state on the same lifecycle as `energy` — never persisted, cleared on reset.
    group_activity: Vec<f64>,
    /// Per-boundary snapshot of `Σ_c H[c][g] * activity[c]` (spec §4.5), refreshed
    /// before fire decisions so arbitration and `θ_eff` read the same values.
    group_suppression: Vec<f64>,

    /// Per-node persistent author state cells (`node-state` / `set-state!`).
    node_user_state: Vec<HashMap<String, f64>>,

    // ── clock bookkeeping ──
    last_eval_indices: Vec<u64>,
    last_decay_index: u64,
    next_reset_beat: f64,
    pending_reset_seed_emit_beat: Option<f64>,
}

impl GraphRuntime {
    /// Build a runtime from a fully materialized node field + edge set. `edges` are
    /// taken as-is (the topology generator has already expanded e.g. `all-to-all`).
    pub fn new(
        id: u64,
        name: String,
        nodes: Vec<GraphNode>,
        edges: Vec<GraphEdge>,
        energy_decay: f64,
        reset_interval_beats: f64,
    ) -> Self {
        let node_params = nodes
            .iter()
            .map(|node| {
                let mut params = HashMap::new();
                params.insert("threshold".to_string(), node.threshold);
                params.insert("transpose".to_string(), node.transpose as f64);
                params
            })
            .collect();
        Self::new_with_config(
            id,
            name,
            nodes,
            edges,
            energy_decay,
            reset_interval_beats,
            0,
            NeuralMaxPolySelection::Deterministic,
            GraphDurationSpec::default(),
            GraphSwingSpec::default(),
            node_params,
        )
    }

    pub fn new_with_config(
        id: u64,
        name: String,
        nodes: Vec<GraphNode>,
        edges: Vec<GraphEdge>,
        energy_decay: f64,
        reset_interval_beats: f64,
        max_poly: u32,
        max_poly_selection: NeuralMaxPolySelection,
        default_duration: GraphDurationSpec,
        default_swing: GraphSwingSpec,
        node_params: Vec<HashMap<String, f64>>,
    ) -> Self {
        Self::new_from_config(GraphRuntimeConfig::new(
            id,
            name,
            nodes,
            edges,
            energy_decay,
            reset_interval_beats,
            max_poly,
            max_poly_selection,
            default_duration,
            default_swing,
            node_params,
        ))
    }

    pub fn new_from_config(config: GraphRuntimeConfig) -> Self {
        let num_nodes = config.num_nodes();
        let authored_nodes = config.nodes.clone();
        let authored_edges = config.edges.clone();
        let authored_node_params = config.node_params.clone();
        let mut runtime = Self {
            id: config.id,
            name: config.name,
            active: true,
            num_nodes,
            nodes: config.nodes,
            edge_default_dampening: config.edge_default_dampening,
            edges: config.edges,
            out_edges: config.out_edges,
            in_edges: config.in_edges,
            energy_decay: config.energy_decay,
            reset_interval_beats: config.reset_interval_beats,
            max_poly: config.max_poly,
            max_poly_selection: config.max_poly_selection,
            default_duration: config.default_duration,
            default_swing: config.default_swing,
            random_state: config.id,
            last_accepted: vec![false; num_nodes],
            node_recent_notes: vec![Vec::new(); num_nodes],
            node_sounding: vec![Vec::new(); num_nodes],
            node_lock_values: vec![Vec::new(); num_nodes],
            block_samples_per_quarter: 0.0,
            after_reset: vec![false; num_nodes],
            rewound_at: None,
            requested_resets: Vec::new(),
            last_boundary_beats: 0.0,
            group_gain: dense_group_matrix(config.group_gain, GROUP_GAIN_DEFAULT),
            group_coupling: dense_group_matrix(config.group_coupling, GROUP_COUPLING_DEFAULT),
            group_trace_decay: config.group_trace_decay,
            group_coupling_scale: config.group_coupling_scale,
            group_excite_floor: config.group_excite_floor,
            authored_nodes,
            authored_edges,
            authored_node_params,
            node_param_ranges: config.node_param_ranges,
            edge_param_ranges: config.edge_param_ranges,
            deltas: HashMap::new(),
            delta_leak_per_beat: DEFAULT_GRAPH_DELTA_LEAK_PER_BEAT,
            node_params: config.node_params,
            energy: vec![0.0; num_nodes],
            trigger_activity: vec![0.0; num_nodes],
            trigger_visual_until_beats: vec![0.0; num_nodes],
            node_events: vec![None; num_nodes],
            event_history: Vec::new(),
            history_stamp: next_events_stamp(),
            node_events_stamp: next_events_stamp(),
            input_accum: vec![0.0; num_nodes],
            input_seen: vec![false; num_nodes],
            source_event: vec![None; num_nodes],
            source_event_seed: vec![false; num_nodes],
            source_event_strength: vec![0.0; num_nodes],
            tick_count: vec![0; num_nodes],
            cycle_pos: vec![0; num_nodes],
            pending: vec![Vec::new(); num_nodes],
            incoming_triggers: vec![Vec::new(); num_nodes],
            group_activity: vec![0.0; NEURAL_GROUP_MAX as usize],
            group_suppression: vec![0.0; NEURAL_GROUP_MAX as usize],
            node_user_state: vec![HashMap::new(); num_nodes],
            last_eval_indices: vec![0; num_nodes],
            last_decay_index: 0,
            next_reset_beat: 0.0,
            pending_reset_seed_emit_beat: None,
        };
        runtime.reset(0.0);
        runtime
    }

    /// Voice-steal cap applied per boundary. Resolved (override-or-manifest) into the
    /// config at reconcile time, so the scheduler reads it from the runtime rather than
    /// the static manifest.
    pub fn max_poly(&self) -> u32 {
        self.max_poly
    }

    pub fn visualization_snapshot(&self) -> GraphVisualizationSnapshot {
        let current_beat = self
            .event_history
            .last()
            .map(|event| event.beat)
            .unwrap_or(0.0);
        self.visualization_snapshot_at(current_beat)
    }

    pub fn visualization_snapshot_at(&self, current_beat: f64) -> GraphVisualizationSnapshot {
        GraphVisualizationSnapshot {
            id: self.id,
            name: self.name.clone(),
            active: self.active,
            current_beat,
            num_nodes: self.num_nodes,
            energy: self.energy.clone(),
            trigger_activity: self.trigger_activity.clone(),
            node_events: self.node_events.clone(),
            event_history: self.event_history.clone(),
            history_stamp: self.history_stamp,
            node_events_stamp: self.node_events_stamp,
            node_sounding: self.node_sounding.clone(),
            node_lock_values: self.node_lock_values.clone(),
            edges: self
                .edges
                .iter()
                .map(|edge| GraphVisualizationEdge {
                    from: edge.from,
                    to: edge.to,
                    weight: edge.weight,
                    dampening: edge.dampening,
                    delay_steps: edge.delay_steps,
                    distribution: edge.distribution,
                })
                .collect(),
            deltas: self.delta_entries(),
            delta_leak_per_beat: self.delta_leak_per_beat,
            group_activity: self.group_activity.clone(),
            group_suppression: self.group_suppression.clone(),
        }
    }

    pub fn config_compatible(&self, config: &GraphRuntimeConfig) -> bool {
        self.id == config.id
            && self.num_nodes == config.num_nodes()
            && self.edges.len() == config.edges.len()
            && self
                .edges
                .iter()
                .zip(&config.edges)
                .all(|(current, next)| current.from == next.from && current.to == next.to)
    }

    pub fn apply_config_preserving_state(
        &mut self,
        config: GraphRuntimeConfig,
        total_beats: f64,
    ) -> bool {
        if !self.config_compatible(&config) {
            return false;
        }

        let num_nodes = config.num_nodes();
        let previous_step_beats: Vec<f64> = (0..self.num_nodes)
            .map(|idx| self.node_step_beats(idx))
            .collect();
        let previous_reset_interval_beats = self.reset_interval_beats;
        let edge_default_dampening = config.edge_default_dampening;
        self.id = config.id;
        self.name = config.name;
        self.num_nodes = num_nodes;
        self.authored_nodes = config.nodes;
        self.authored_edges = config.edges.clone();
        self.authored_node_params = config.node_params;
        self.node_param_ranges = config.node_param_ranges;
        self.edge_param_ranges = config.edge_param_ranges;
        self.nodes = self.authored_nodes.clone();
        // Re-seat each node's live resolution/quantize at its held cycle position (the new
        // cycle may be a different length — `sync_cycle_slot` wraps), so the grid-change
        // detection below compares against the correct current spacing.
        for idx in 0..self.num_nodes {
            self.sync_cycle_slot(idx);
        }
        self.out_edges = config.out_edges;
        self.in_edges = config.in_edges;
        self.energy_decay = config.energy_decay;
        self.reset_interval_beats = config.reset_interval_beats;
        self.max_poly = config.max_poly;
        self.max_poly_selection = config.max_poly_selection;
        self.default_duration = config.default_duration;
        self.default_swing = config.default_swing;
        self.group_gain = dense_group_matrix(config.group_gain, GROUP_GAIN_DEFAULT);
        self.group_coupling = dense_group_matrix(config.group_coupling, GROUP_COUPLING_DEFAULT);
        self.group_trace_decay = config.group_trace_decay;
        self.group_coupling_scale = config.group_coupling_scale;
        self.group_excite_floor = config.group_excite_floor;
        // A live `H` edit changes what the held activity traces imply — refresh so the
        // next boundary doesn't read a suppression snapshot built from the old matrix.
        self.refresh_group_suppression();
        self.node_params = self.authored_node_params.clone();

        for (idx, next_edge) in config.edges.into_iter().enumerate() {
            let old_default = self.edge_default_dampening[idx];
            let old_current = self.edges[idx].dampening;
            let new_default = edge_default_dampening[idx];
            let dampening_delta = old_current - old_default;
            let mut updated_edge = next_edge;
            updated_edge.dampening = (new_default + dampening_delta).clamp(0.0, 1.0);
            self.edges[idx] = updated_edge;
            self.edge_default_dampening[idx] = new_default;
        }
        self.prune_invalid_deltas();
        self.reapply_all_deltas();

        let mut eval_grid_changed = false;
        for (idx, previous_step_beats) in previous_step_beats.into_iter().enumerate() {
            let next_step_beats = self.node_step_beats(idx);
            if (previous_step_beats - next_step_beats).abs() > 1e-9 {
                self.last_eval_indices[idx] = grid_index_at(total_beats, next_step_beats);
                eval_grid_changed = true;
            }
        }
        if eval_grid_changed {
            self.last_decay_index = self.finest_decay_index(total_beats);
        }
        if (previous_reset_interval_beats - self.reset_interval_beats).abs() > 1e-9 {
            self.next_reset_beat = next_reset_beat_after(total_beats, self.reset_interval_beats);
        }
        if self.rewound_at(total_beats) {
            self.rewind(total_beats);
        }
        true
    }

    pub fn is_empty(&self) -> bool {
        self.num_nodes == 0
    }

    pub fn num_nodes(&self) -> usize {
        self.num_nodes
    }

    pub fn set_active(&mut self, active: bool) {
        self.active = active;
    }

    /// Read a node's energy (telemetry / tests).
    pub fn energy(&self, node_index: usize) -> f64 {
        self.energy.get(node_index).copied().unwrap_or(0.0)
    }

    pub fn edge_dampening(&self, edge_index: usize) -> Option<f64> {
        self.edges.get(edge_index).map(|edge| edge.dampening)
    }

    /// The track a node emits to after resolution (`None` = off).
    pub fn node_route(&self, node_index: usize) -> Option<usize> {
        self.nodes.get(node_index).and_then(|node| node.route)
    }

    /// Whether some node of this graph plays on `track`.
    pub fn routes_to_track(&self, track: usize) -> bool {
        self.nodes.iter().any(|node| node.route == Some(track))
    }

    /// The generator node `node_index` gates, if it routes to one.
    pub fn node_gate_target(&self, node_index: usize) -> Option<GateTarget> {
        self.nodes.get(node_index).and_then(|node| node.gate_target)
    }

    /// Every generator some node of this graph gates or restarts.
    pub fn gate_targets(&self) -> impl Iterator<Item = u64> + '_ {
        self.nodes.iter().filter_map(|node| node.gate_target.map(|target| target.id))
    }

    pub fn matches_reference(&self, graph_id: u64, graph_name: &str) -> bool {
        self.id == graph_id || self.name == graph_name
    }

    pub fn delta_entries(&self) -> Vec<GraphDeltaEntry> {
        let mut entries = self
            .deltas
            .iter()
            .map(|(key, delta)| GraphDeltaEntry {
                key: key.clone(),
                delta: *delta,
            })
            .collect::<Vec<_>>();
        entries.sort_by(|left, right| {
            graph_delta_key_order(&left.key).cmp(&graph_delta_key_order(&right.key))
        });
        entries
    }

    pub fn delta(&self, key: &GraphDeltaKey) -> f32 {
        self.deltas.get(key).copied().unwrap_or(0.0)
    }

    pub fn delta_leak_per_beat(&self) -> f32 {
        self.delta_leak_per_beat
    }

    pub fn set_delta_leak_per_beat(&mut self, factor: f32) -> Result<(), String> {
        if !factor.is_finite() || !(0.0..=1.0).contains(&factor) {
            return Err("graph delta leak factor must be finite and between 0 and 1".to_string());
        }
        self.delta_leak_per_beat = factor;
        Ok(())
    }

    pub fn clear_deltas(&mut self) {
        if self.deltas.is_empty() {
            return;
        }
        self.deltas.clear();
        self.reapply_all_deltas();
    }

    pub fn nudge(&mut self, key: GraphDeltaKey, amount: f32) -> Result<f32, String> {
        if !amount.is_finite() {
            return Err("graph nudge amount must be finite".to_string());
        }
        let width = self.delta_range(&key)?.width();
        let next = (self.delta(&key) + amount).clamp(-width, width);
        if next.abs() < GRAPH_DELTA_EPSILON {
            self.deltas.remove(&key);
        } else {
            self.deltas.insert(key.clone(), next);
        }
        self.apply_delta_key(&key);
        Ok(self.delta(&key))
    }

    /// Clear the ephemeral overlay as part of a transport lifecycle reset.
    /// Periodic graph resets intentionally call `reset` directly and retain it.
    pub fn reset_transport(&mut self, total_beats: f64) {
        self.clear_deltas();
        self.rewind(total_beats);
    }

    /// Transport rewind (Stop, Play, song loop wrap): every queued
    /// propagation, external seeds included, belongs to the run being
    /// abandoned. Keeping a seed the lookahead queued before Stop would replay
    /// it on top of the next run's own seeds once the clock passes its old
    /// beat. Reset-seeded nodes still emit at `total_beats`.
    pub fn rewind(&mut self, total_beats: f64) {
        self.reset_internal(total_beats, false, true);
        self.rewound_at = Some(total_beats);
    }

    /// Whether a transport rewind at `total_beats` is still unplayed.
    fn rewound_at(&self, total_beats: f64) -> bool {
        self.rewound_at
            .is_some_and(|beat| (beat - total_beats).abs() <= 1e-9)
    }

    pub fn inherit_delta_state_from(&mut self, previous: &GraphRuntime) {
        self.delta_leak_per_beat = previous.delta_leak_per_beat;
        self.deltas = previous.deltas.clone();
        self.prune_invalid_deltas();
        self.reapply_all_deltas();
    }

    /// Read a node's resolved seed mask (telemetry / tests).
    pub fn seed_track_mask_for_node(&self, node_index: usize) -> Option<u128> {
        self.nodes.get(node_index).map(|node| node.seed_track_mask)
    }

    /// Number of delayed propagations currently queued for a node (telemetry / tests).
    pub fn pending_count_for_node(&self, node_index: usize) -> Option<usize> {
        self.pending.get(node_index).map(Vec::len)
    }

    /// Reset runtime state for periodic resets: clocks realigned to
    /// `total_beats`, energy zeroed then seeded from `seed_on_reset`, edge dampening
    /// restored, decay/reset indices recomputed. Future external seed propagations are
    /// preserved so a clock trigger at the reset boundary can still drive the graph.
    pub fn reset(&mut self, total_beats: f64) {
        self.reset_internal(total_beats, true, true);
    }

    /// Reset caused by an accepted graph firing. This clears pending propagations too:
    /// a node-authored reset means "clear the graph's state", not "resync transport".
    fn reset_clearing_pending(&mut self, total_beats: f64) {
        self.reset_internal(total_beats, false, false);
    }

    /// Reset only the nodes of one neural group: their energy, input,
    /// incoming triggers, cycle position and recent notes, as the whole-graph
    /// reset does per node, and every propagation in flight *into* the group
    /// (from any source, members included). Propagations from members into
    /// other groups are those groups' input and keep flying. Graph-wide state
    /// (edge dampening, group traces, event history) is left alone.
    pub fn reset_group(&mut self, group: u8, total_beats: f64) {
        let in_group =
            |runtime: &Self, node: usize| runtime.nodes.get(node).is_some_and(|n| n.neural_group == group);
        for src in 0..self.num_nodes {
            let pending = std::mem::take(&mut self.pending[src]);
            self.pending[src] = pending
                .into_iter()
                .filter(|prop| {
                    self.edges
                        .get(prop.edge_index)
                        .is_none_or(|edge| !in_group(self, edge.to))
                })
                .collect();
        }
        for idx in 0..self.num_nodes {
            if self.nodes[idx].neural_group != group {
                continue;
            }
            let kept = std::mem::take(&mut self.pending[idx]);
            self.reset_node_state(idx, total_beats, kept);
        }
    }

    /// Whole-graph reset authored by fires (the rule's reset flag or a patch's
    /// `graph-reset!`): clears everything, but each resetting fire keeps its
    /// trigger visuals. A `(node, true)` firer (the rule's reset flag) also
    /// keeps the scatter it pushed after `pending_lengths_before`, so it still
    /// scatters; a patch's `graph-reset!` clears its own scatter too.
    fn reset_preserving_firings(
        &mut self,
        firers: &[(usize, bool)],
        pending_lengths_before: &[usize],
        total_beats: f64,
    ) {
        let preserved = firers
            .iter()
            .map(|&(node_index, keep_scatter)| {
                let pending = match pending_lengths_before.get(node_index) {
                    Some(&start) if keep_scatter => {
                        let start = start.min(self.pending[node_index].len());
                        self.pending[node_index][start..].to_vec()
                    }
                    _ => Vec::new(),
                };
                (
                    node_index,
                    pending,
                    self.trigger_activity[node_index],
                    self.trigger_visual_until_beats[node_index],
                    self.node_events[node_index].clone(),
                )
            })
            .collect::<Vec<_>>();
        self.reset_clearing_pending(total_beats);
        for (node_index, pending, trigger_activity, trigger_visual_until_beats, node_event) in
            preserved
        {
            self.pending[node_index].extend(pending);
            self.trigger_activity[node_index] = trigger_activity;
            self.trigger_visual_until_beats[node_index] = trigger_visual_until_beats;
            self.node_events[node_index] = node_event;
        }
        self.node_events_stamp = next_events_stamp();
    }

    /// Reset from outside the block loop (a track process or the UI): lands
    /// at the last evaluated boundary.
    pub fn reset_now(&mut self, group: Option<u8>) {
        let beats = self.last_boundary_beats;
        match group {
            None => self.reset_clearing_pending(beats),
            Some(group) => self.reset_group(group, beats),
        }
    }

    fn reset_node_state(&mut self, idx: usize, total_beats: f64, pending: Vec<GraphPropagation>) {
        self.node_recent_notes[idx].clear();
        self.energy[idx] = self.nodes[idx].seed_on_reset;
        self.trigger_activity[idx] = 0.0;
        self.trigger_visual_until_beats[idx] = 0.0;
        if self.node_events[idx].take().is_some() {
            self.node_events_stamp = next_events_stamp();
        }
        self.input_accum[idx] = 0.0;
        self.input_seen[idx] = false;
        self.source_event[idx] = None;
        self.source_event_seed[idx] = false;
        self.source_event_strength[idx] = 0.0;
        self.tick_count[idx] = 0;
        self.cycle_pos[idx] = 0;
        self.sync_cycle_slot(idx);
        self.pending[idx] = pending;
        self.incoming_triggers[idx].clear();
        if let Some(state) = self.node_user_state.get_mut(idx) {
            state.clear();
        }
        let step_beats = self.node_step_beats(idx);
        self.last_eval_indices[idx] = grid_index_at(total_beats, step_beats);
        self.after_reset[idx] = true;
    }

    fn reset_internal(
        &mut self,
        total_beats: f64,
        preserve_external_seeds: bool,
        emit_reset_seeds: bool,
    ) {
        if !self.event_history.is_empty() {
            self.event_history.clear();
            self.history_stamp = next_events_stamp();
        }
        self.last_accepted.fill(false);
        for notes in &mut self.node_recent_notes {
            notes.clear();
        }
        for idx in 0..self.num_nodes {
            let preserved_external_seeds = if preserve_external_seeds {
                self.pending[idx]
                    .iter()
                    .copied()
                    .filter(|prop| {
                        prop.external_seed && prop.ready_after_beats + 1e-9 >= total_beats
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            self.reset_node_state(idx, total_beats, preserved_external_seeds);
        }
        for (edge, default_dampening) in self.edges.iter_mut().zip(&self.edge_default_dampening) {
            edge.dampening = *default_dampening;
        }
        // Group traces ride the same lifecycle as energy (spec §5): reset hard-resyncs
        // the group dynamics to the bar grid.
        self.group_activity.fill(0.0);
        self.group_suppression.fill(0.0);
        self.last_decay_index = self.finest_decay_index(total_beats);
        self.next_reset_beat = next_reset_beat_after(total_beats, self.reset_interval_beats);
        self.pending_reset_seed_emit_beat =
            (emit_reset_seeds && self.has_reset_seed_triggers()).then_some(total_beats);
    }

    /// Realign every node's clock to the current transport position without firing
    /// the boundaries in between (used on resync / pattern jump).
    pub fn realign(&mut self, total_beats: f64) {
        for idx in 0..self.num_nodes {
            let step_beats = self.node_step_beats(idx);
            self.last_eval_indices[idx] = grid_index_at(total_beats, step_beats);
        }
        self.last_decay_index = self.finest_decay_index(total_beats);
        self.next_reset_beat = next_reset_beat_after(total_beats, self.reset_interval_beats);
    }

    /// Inject a fire into every node whose resolved `seed-from` includes `track`,
    /// respecting that node's delay (spec §4). Mechanically identical to a firing's
    /// scatter: it pushes a delayed propagation onto the seeded node carrying the step
    /// event's `payload`, so the node scatters that payload along its out-edges after
    /// `delay_steps` (Ext 1 — the seed note then ripples through the net).
    pub fn seed(&mut self, track: usize, seed_beats: f64, payload: GraphPayload) -> usize {
        if !self.active {
            return 0;
        }
        let Some(bit) = seed_track_bit(track) else {
            return 0;
        };
        let mut seeded = 0;
        for idx in 0..self.num_nodes {
            if self.nodes[idx].seed_track_mask & bit != 0 {
                self.push_seed_propagation(idx, seed_beats, payload);
                seeded += 1;
            }
        }
        seeded
    }

    /// Drive the whole graph across `(start_beats, end_beats]`, appending firings to
    /// `out` resolved to absolute sample times and sorted by `(sample_time,
    /// node_index)`. `update_fn` is the per-node fire predicate; it sees the node's
    /// integrated energy and returns whether the node fires.
    pub fn process_block<F>(
        &mut self,
        start_beats: f64,
        end_beats: f64,
        block_start_sample: u64,
        samples_per_quarter: f64,
        max_poly: u32,
        update_fn: F,
        out: &mut Vec<GraphEmission>,
    ) where
        F: FnMut(&NodeEval) -> NodeFire,
    {
        self.process_block_with_driver(
            start_beats,
            end_beats,
            block_start_sample,
            samples_per_quarter,
            max_poly,
            FnDriver(update_fn),
            out,
        );
    }

    /// `process_block` with a full `GraphDriver`, whose `emit` hook runs each
    /// node's process patch (`docs/graph-node-processes-spec.md`).
    pub fn process_block_with_driver<D>(
        &mut self,
        start_beats: f64,
        end_beats: f64,
        block_start_sample: u64,
        samples_per_quarter: f64,
        max_poly: u32,
        mut update_fn: D,
        out: &mut Vec<GraphEmission>,
    ) where
        D: GraphDriver,
    {
        if !self.active || self.num_nodes == 0 || end_beats <= start_beats {
            return;
        }
        self.block_samples_per_quarter = samples_per_quarter;
        let appended_from = out.len();
        // A periodic reset on the previous block's end beat runs here instead,
        // after any config the caller applied at this block start (a song row
        // or scene launch), so it reseeds from the config that governs it.
        if self.next_reset_beat > 0.0 && self.next_reset_beat <= start_beats + 1e-9 {
            self.run_periodic_reset();
        }
        self.rewound_at = None;
        self.emit_pending_reset_seeded_nodes(
            start_beats,
            end_beats,
            block_start_sample,
            samples_per_quarter,
            max_poly,
            &mut update_fn,
            out,
        );
        while let Some(boundary_beats) = self.next_eval_boundary(start_beats, end_beats) {
            // Periodic reset lands on a boundary: decay up to it, then reset.
            if self.next_reset_beat > 0.0 && self.next_reset_beat <= boundary_beats + 1e-9 {
                if self.next_reset_beat >= end_beats - 1e-9 {
                    // On the block end: the next block runs it (see above);
                    // the reset realigns past this boundary either way.
                    break;
                }
                self.run_periodic_reset();
                self.emit_pending_reset_seeded_nodes(
                    start_beats,
                    end_beats,
                    block_start_sample,
                    samples_per_quarter,
                    max_poly,
                    &mut update_fn,
                    out,
                );
                continue;
            }

            let sample_time = sample_time_for_beat(
                start_beats,
                block_start_sample,
                samples_per_quarter,
                boundary_beats,
            );
            self.last_boundary_beats = boundary_beats;

            // Which nodes hit their own grid boundary here?
            let mut due = vec![false; self.num_nodes];
            for idx in 0..self.num_nodes {
                let step_beats = self.node_step_beats(idx);
                let next_index = self.last_eval_indices[idx].saturating_add(1);
                let node_boundary = next_index as f64 * step_beats;
                due[idx] = (node_boundary - boundary_beats).abs() <= 1e-9;
            }

            // ── Phase 1: deposit. Scatter every due node's ready propagations into
            // targets' input accumulators. Running this fully before any fire decision
            // makes the boundary order-independent (the double-buffer of spec §5).
            for idx in 0..self.num_nodes {
                if due[idx] {
                    self.last_eval_indices[idx] = self.last_eval_indices[idx].saturating_add(1);
                    self.deposit_ready_propagations(idx, boundary_beats);
                }
            }

            // ── Group modulation snapshot (spec §4.8 step 2): suppression for this
            // boundary from the previous boundary's activity traces. Read-only until
            // step 6, so no node's decision depends on another's within the boundary.
            self.refresh_group_suppression();

            // ── Phase 2: fire. Integrate gather into energy, run the rule, collect
            // candidates (read-only — energy reset is deferred to commit so max_poly
            // can reject without consuming the node).
            let mut candidates: Vec<GraphFiringCandidate> = Vec::new();
            let mut decisions = vec![NodeFire::default(); self.num_nodes];
            for idx in 0..self.num_nodes {
                if !due[idx] {
                    continue;
                }
                let input = if self.input_seen[idx] {
                    self.input_accum[idx]
                } else {
                    0.0
                };
                self.input_accum[idx] = 0.0;
                self.input_seen[idx] = false;
                self.energy[idx] += input;
                let eval = NodeEval {
                    node_index: idx,
                    input,
                    energy: self.energy[idx],
                    tick_index: self.tick_count[idx],
                    beat: boundary_beats,
                    resolution: self.nodes[idx].resolution,
                    delay_steps: self.nodes[idx].delay_steps,
                    input_event: self.source_event[idx],
                    params: self.node_params_with_group_threshold(idx),
                    state: self.node_user_state.get(idx).cloned().unwrap_or_default(),
                };
                self.tick_count[idx] = self.tick_count[idx].saturating_add(1);
                let decision = update_fn.update(&eval);
                if !decision.state_writes.is_empty() {
                    if let Some(cell) = self.node_user_state.get_mut(idx) {
                        for (k, v) in &decision.state_writes {
                            cell.insert(k.clone(), *v);
                        }
                    }
                }
                decisions[idx] = decision.clone();
                if decision.fired {
                    let (fire_sample, fire_beats) = self.quantized_fire_timing(
                        idx,
                        boundary_beats,
                        sample_time,
                        samples_per_quarter,
                    );
                    let swing = decision
                        .emit
                        .as_ref()
                        .and_then(|emit| emit.swing)
                        .unwrap_or(self.nodes[idx].swing);
                    let grid_beats = fire_beats;
                    let (fire_sample, fire_beats) =
                        swing.apply_to_timing(fire_sample, fire_beats, samples_per_quarter);
                    // Mirror commit_firing's payload resolution so max_poly selection
                    // ranks on the velocity/note this firing will actually emit.
                    let incoming = self.source_event[idx].unwrap_or_default();
                    let (note, velocity) = match &decision.emit {
                        Some(spec) => (
                            spec.note.unwrap_or(incoming.note),
                            spec.velocity.unwrap_or(incoming.velocity),
                        ),
                        None => (incoming.note + self.nodes[idx].transpose, incoming.velocity),
                    };
                    candidates.push(GraphFiringCandidate {
                        node_index: idx,
                        fire_sample,
                        fire_beats,
                        grid_beats,
                        emit: decision.emit,
                        reset_graph_state: decision.reset_graph_state,
                        dampen_incoming: decision.dampen_incoming,
                        velocity,
                        note,
                        from_seed: self.source_event_seed[idx],
                    });
                }
            }

            // ── max_poly selection (deterministic: earliest sample, then index). ──
            candidates.sort_by_key(|c| (c.fire_sample, c.node_index));
            let accepted = self.max_poly_accept(&candidates, max_poly);
            let fire_reset = candidates
                .iter()
                .enumerate()
                .any(|(cand_idx, candidate)| accepted[cand_idx] && candidate.reset_graph_state);
            let pending_lengths_before_commit = if fire_reset {
                self.pending.iter().map(Vec::len).collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            let mut rejected = vec![false; self.num_nodes];
            let mut accepted_node = vec![false; self.num_nodes];
            for (cand_idx, candidate) in candidates.iter().enumerate() {
                if accepted[cand_idx] {
                    accepted_node[candidate.node_index] = true;
                    self.commit_firing(candidate, &mut update_fn, out);
                    // Round-robin advances only on an accepted fire, after the firing has
                    // consumed this slot's resolution (duration) and quantize.
                    self.advance_cycle(candidate.node_index, boundary_beats);
                } else {
                    rejected[candidate.node_index] = true;
                }
            }
            // Patch-authored resets (`graph-reset!`) land after every fire of
            // this boundary has committed. A whole-graph request takes the
            // fire-authored reset path: the fire that asked for one still
            // emits (its own scatter is cleared with the rest), and the
            // drop / recover / trace pass below is skipped so the reset
            // state stays clean.
            let requested_resets = std::mem::take(&mut self.requested_resets);
            let patch_reset_nodes = requested_resets
                .iter()
                .filter(|(_, group)| group.is_none())
                .map(|(node_index, _)| *node_index)
                .collect::<Vec<_>>();
            let reset_graph_state = fire_reset || !patch_reset_nodes.is_empty();
            if reset_graph_state {
                let firers = candidates
                    .iter()
                    .enumerate()
                    .filter(|(cand_idx, candidate)| {
                        accepted[*cand_idx]
                            && (candidate.reset_graph_state
                                || patch_reset_nodes.contains(&candidate.node_index))
                    })
                    .map(|(_, candidate)| (candidate.node_index, candidate.reset_graph_state))
                    .collect::<Vec<_>>();
                self.reset_preserving_firings(&firers, &pending_lengths_before_commit, boundary_beats);
            }
            if !reset_graph_state {
                for idx in 0..self.num_nodes {
                    if !due[idx] {
                        continue;
                    }
                    if accepted_node[idx] {
                        continue;
                    }
                    if rejected[idx] {
                        self.drop_firing(idx);
                    } else {
                        if let Some(factor) = decisions[idx].recover_incoming {
                            self.recover_incoming(idx, factor);
                        }
                        self.clear_incoming_triggers(idx);
                    }
                }
                // ── Group state update (spec §4.8 step 6): accepted fires feed the
                // activity traces after all commit/drop decisions. A node-authored
                // graph reset deliberately cleared the traces above, so it skips this.
                for (cand_idx, candidate) in candidates.iter().enumerate() {
                    if accepted[cand_idx] {
                        self.bump_group_activity(candidate.node_index);
                    }
                }
                // Group requests land last, after the drop / recover pass,
                // so a rejected member keeps its `seed_on_reset` energy; they
                // clear what this boundary scattered into the group.
                for (_, group) in &requested_resets {
                    if let Some(group) = *group {
                        self.reset_group(group, boundary_beats);
                    }
                }
            }

            self.apply_energy_decay(boundary_beats);
        }

        // Resets and decay between the last boundary and the block end; one
        // on the end beat itself waits for the next block.
        while self.next_reset_beat > 0.0 && self.next_reset_beat < end_beats - 1e-9 {
            self.run_periodic_reset();
            self.emit_pending_reset_seeded_nodes(
                start_beats,
                end_beats,
                block_start_sample,
                samples_per_quarter,
                max_poly,
                &mut update_fn,
                out,
            );
        }
        self.apply_energy_decay(end_beats);
        self.refresh_trigger_activity(end_beats);

        out[appended_from..].sort_by_key(|e| (e.sample_time, e.node_index));
    }

    // ── internals ──

    fn node_step_beats(&self, node_index: usize) -> f64 {
        self.nodes[node_index]
            .resolution
            .step_beats(GRAPH_RESOLUTION_REF_STEPS)
            .max(1e-9)
    }

    /// Point a node's live `resolution`/`quantize` at the slot its `cycle_pos` selects.
    /// A length-1 (or empty) cycle is a deliberate no-op: the static `resolution` /
    /// `quantize` field stays authoritative. That keeps round-robin free for ordinary
    /// nodes and means partial `GraphNode { resolution, ..default() }` construction (a
    /// length-1 default cycle) never clobbers the chosen resolution.
    fn sync_cycle_slot(&mut self, node_index: usize) {
        let pos = self.cycle_pos[node_index];
        let node = &mut self.nodes[node_index];
        if node.resolution_cycle.len() > 1 {
            node.resolution = node.resolution_cycle[pos % node.resolution_cycle.len()];
        }
        if node.quantize_cycle.len() > 1 {
            node.quantize = node.quantize_cycle[pos % node.quantize_cycle.len()];
        }
    }

    /// Advance a node one slot through its resolution/quantize cycles after it fires.
    /// Because resolution sets the node's evaluation grid, the grid spacing can change
    /// here, so realign the node's clock to `at_beats` at the new spacing (the same
    /// absolute-grid realignment used on reset / hot-reload) to avoid double-triggers or
    /// gaps. Decay realignment self-heals in `apply_energy_decay`.
    fn advance_cycle(&mut self, node_index: usize, at_beats: f64) {
        let res_len = self.nodes[node_index].resolution_cycle.len().max(1);
        let quant_len = self.nodes[node_index].quantize_cycle.len().max(1);
        // Nothing cycles: leave the clock untouched so unrelated nodes aren't perturbed.
        if res_len <= 1 && quant_len <= 1 {
            return;
        }
        self.cycle_pos[node_index] = self.cycle_pos[node_index].wrapping_add(1);
        self.sync_cycle_slot(node_index);
        if res_len > 1 {
            let step_beats = self.node_step_beats(node_index);
            self.last_eval_indices[node_index] = grid_index_at(at_beats, step_beats);
        }
    }

    /// Next boundary across the union of all node grids in `(start, end]`, advancing
    /// per-node eval indices past already-passed boundaries (mirrors
    /// `neural::next_eval_boundary`).
    fn next_eval_boundary(&mut self, start_beats: f64, end_beats: f64) -> Option<f64> {
        let mut next: Option<f64> = None;
        for idx in 0..self.num_nodes {
            let step_beats = self.node_step_beats(idx);
            if let Some(boundary) = next_grid_boundary(
                &mut self.last_eval_indices[idx],
                step_beats,
                start_beats,
                end_beats,
            ) {
                next = Some(match next {
                    Some(cur) => cur.min(boundary),
                    None => boundary,
                });
            }
        }
        next
    }

    fn finest_decay_index(&self, total_beats: f64) -> u64 {
        let finest = (0..self.num_nodes)
            .map(|idx| self.node_step_beats(idx))
            .filter(|beats| *beats > 0.0)
            .fold(DEFAULT_DECAY_STEP_BEATS, f64::min);
        (total_beats / finest.max(1e-9)).floor() as u64
    }

    /// Decay up to the due periodic reset, then run it.
    fn run_periodic_reset(&mut self) {
        let reset_beat = self.next_reset_beat;
        self.apply_energy_decay(reset_beat);
        self.reset(reset_beat);
    }

    fn apply_energy_decay(&mut self, end_beats: f64) {
        let decay_index = self.finest_decay_index(end_beats);
        while self.last_decay_index < decay_index {
            for idx in 0..self.num_nodes {
                self.energy[idx] *= self.energy_decay;
            }
            self.leak_deltas(self.finest_step_beats());
            self.decay_group_activity(self.finest_step_beats());
            self.last_decay_index += 1;
        }
    }

    fn finest_step_beats(&self) -> f64 {
        (0..self.num_nodes)
            .map(|idx| self.node_step_beats(idx))
            .filter(|beats| *beats > 0.0)
            .fold(DEFAULT_DECAY_STEP_BEATS, f64::min)
    }

    fn leak_deltas(&mut self, step_beats: f64) {
        if self.deltas.is_empty() || self.delta_leak_per_beat == 1.0 {
            return;
        }
        let factor = self.delta_leak_per_beat.powf(step_beats as f32);
        let keys = self.deltas.keys().cloned().collect::<Vec<_>>();
        self.deltas.retain(|_, delta| {
            *delta *= factor;
            delta.abs() >= GRAPH_DELTA_EPSILON
        });
        for key in keys {
            self.apply_delta_key(&key);
        }
    }

    fn delta_range(&self, key: &GraphDeltaKey) -> Result<GraphDeltaRange, String> {
        match key {
            GraphDeltaKey::NodeDelay { node } => {
                if *node >= self.num_nodes {
                    return Err("graph nudge node index out of range".to_string());
                }
                Ok(GraphDeltaRange {
                    min: GRAPH_NODE_DELAY_MIN,
                    max: GRAPH_NODE_DELAY_MAX,
                    is_int: true,
                })
            }
            GraphDeltaKey::NodeParam { node, param } => {
                if *node >= self.num_nodes {
                    return Err("graph nudge node index out of range".to_string());
                }
                self.node_param_ranges
                    .get(param)
                    .copied()
                    .ok_or_else(|| format!("graph node param :{param} has no declared range"))
            }
            GraphDeltaKey::EdgeParam { from, to, param } => {
                if *from >= self.num_nodes || *to >= self.num_nodes {
                    return Err("graph nudge edge index out of range".to_string());
                }
                if param != "weight" && param != "dampening" {
                    return Err(format!("graph edge param :{param} is not delta-able"));
                }
                if !self
                    .authored_edges
                    .iter()
                    .any(|edge| edge.from == *from && edge.to == *to)
                {
                    return Err("graph nudge edge does not exist".to_string());
                }
                self.edge_param_ranges
                    .get(param)
                    .copied()
                    .ok_or_else(|| format!("graph edge param :{param} has no declared range"))
            }
        }
    }

    fn prune_invalid_deltas(&mut self) {
        let keys = self.deltas.keys().cloned().collect::<Vec<_>>();
        for key in keys {
            if self.delta_range(&key).is_err() {
                self.deltas.remove(&key);
            }
        }
    }

    fn reapply_all_deltas(&mut self) {
        let dampening_state = self
            .edges
            .iter()
            .zip(&self.edge_default_dampening)
            .map(|(edge, default)| edge.dampening - default)
            .collect::<Vec<_>>();
        self.nodes = self.authored_nodes.clone();
        for idx in 0..self.num_nodes {
            self.sync_cycle_slot(idx);
        }
        self.node_params = self.authored_node_params.clone();
        self.edges = self.authored_edges.clone();
        self.edge_default_dampening = self
            .authored_edges
            .iter()
            .map(|edge| edge.dampening)
            .collect();
        for (idx, dynamic_delta) in dampening_state.into_iter().enumerate() {
            if let Some(edge) = self.edges.get_mut(idx) {
                edge.dampening = (edge.dampening + dynamic_delta).clamp(0.0, 1.0);
            }
        }
        let keys = self.deltas.keys().cloned().collect::<Vec<_>>();
        for key in keys {
            self.apply_delta_key(&key);
        }
    }

    fn apply_delta_key(&mut self, key: &GraphDeltaKey) {
        let Ok(range) = self.delta_range(key) else {
            return;
        };
        let delta = self.delta(key) as f64;
        match key {
            GraphDeltaKey::NodeDelay { node } => {
                let authored = self.authored_nodes[*node].delay_steps as f64;
                self.nodes[*node].delay_steps =
                    effective_delta_value(authored, delta, range).max(0.0) as u32;
            }
            GraphDeltaKey::NodeParam { node, param } => {
                let authored = self.authored_node_params[*node]
                    .get(param)
                    .copied()
                    .unwrap_or(0.0);
                let effective = effective_delta_value(authored, delta, range);
                self.node_params[*node].insert(param.clone(), effective);
                match param.as_str() {
                    "transpose" => self.nodes[*node].transpose = effective as f32,
                    "threshold" => self.nodes[*node].threshold = effective,
                    _ => {}
                }
            }
            GraphDeltaKey::EdgeParam { from, to, param } => {
                let Some(edge_idx) = self
                    .authored_edges
                    .iter()
                    .position(|edge| edge.from == *from && edge.to == *to)
                else {
                    return;
                };
                let authored = match param.as_str() {
                    "weight" => self.authored_edges[edge_idx].weight,
                    "dampening" => self.authored_edges[edge_idx].dampening,
                    _ => return,
                };
                let effective = effective_delta_value(authored, delta, range);
                match param.as_str() {
                    "weight" => self.edges[edge_idx].weight = effective,
                    "dampening" => {
                        let dynamic_delta =
                            self.edges[edge_idx].dampening - self.edge_default_dampening[edge_idx];
                        self.edge_default_dampening[edge_idx] = effective;
                        self.edges[edge_idx].dampening =
                            (effective + dynamic_delta).clamp(range.min, range.max);
                    }
                    _ => {}
                }
            }
        }
    }

    /// Decrement this node's pending scatters, then for each that became ready deposit
    /// `gather()` along its already-selected edge into the target's input accumulator,
    /// carrying the scatter's payload into the target's `source_event` (Ext 1).
    fn deposit_ready_propagations(&mut self, node_index: usize, boundary_beats: f64) {
        let mut ready: Vec<(usize, GraphPayload, bool)> = Vec::new();
        let mut kept = Vec::with_capacity(self.pending[node_index].len());
        for mut prop in std::mem::take(&mut self.pending[node_index]) {
            if boundary_beats > prop.ready_after_beats + 1e-9 {
                prop.remaining_steps = prop.remaining_steps.saturating_sub(1);
            }
            if prop.remaining_steps == 0 {
                ready.push((prop.edge_index, prop.payload, prop.external_seed));
            } else {
                kept.push(prop);
            }
        }
        self.pending[node_index] = kept;
        for (edge_idx, payload, is_seed) in ready {
            let Some(edge) = self.edges.get(edge_idx).copied() else {
                continue;
            };
            if edge.from != node_index {
                continue;
            }
            // `G` scales the *gathered* contribution (spec §4.3), so authored weights
            // and the delta overlay stay meaningful; a zero cell blocks at deposit,
            // which also gates propagations already in flight when the cell was edited.
            let amount = edge.gather() * self.group_gain_between(edge.from, edge.to);
            if amount <= 0.0 {
                continue;
            }
            let target = edge.to;
            let reduce = self.nodes[target].reduce;
            let first = !self.input_seen[target];
            self.input_accum[target] = reduce.fold(self.input_accum[target], amount, first);
            self.input_seen[target] = true;
            // Energy always accumulates; the *payload* is chosen by the node's
            // EventSelect so a loud seed isn't clobbered by a quiet neural hit.
            let take = first
                || self.nodes[target].event_select.prefer(
                    self.source_event_seed[target],
                    self.source_event_strength[target],
                    self.source_event[target].map(|p| p.velocity).unwrap_or(0.0),
                    is_seed,
                    amount,
                    payload.velocity,
                );
            if take {
                self.source_event[target] = Some(payload);
                self.source_event_seed[target] = is_seed;
                self.source_event_strength[target] = amount;
            }
            if !self.incoming_triggers[target].contains(&edge_idx) {
                self.incoming_triggers[target].push(edge_idx);
            }
        }
    }

    /// Snap a fire to the node's `quantize` grid if set, else pass through (mirrors
    /// `neural::quantized_fire_timing`).
    fn quantized_fire_timing(
        &self,
        node_index: usize,
        boundary_beats: f64,
        sample_time: u64,
        samples_per_quarter: f64,
    ) -> (u64, f64) {
        let Some(timebase) = self.nodes[node_index].quantize else {
            return (sample_time, boundary_beats);
        };
        let grid_beats = timebase.step_beats(GRAPH_RESOLUTION_REF_STEPS).max(1e-9);
        let grid_position = boundary_beats / grid_beats;
        let nearest = grid_position.round();
        let quantized_grid = if (grid_position - nearest).abs() <= 1e-9 {
            nearest
        } else {
            grid_position.ceil()
        };
        let quantized_beats = (quantized_grid * grid_beats).max(boundary_beats);
        let offset_samples = ((quantized_beats - boundary_beats) * samples_per_quarter)
            .round()
            .max(0.0) as u64;
        (sample_time.saturating_add(offset_samples), quantized_beats)
    }

    fn has_reset_seed_triggers(&self) -> bool {
        self.nodes
            .iter()
            .any(|node| node.trigger_on_reset && node.seed_on_reset > 0.0)
    }

    fn emit_pending_reset_seeded_nodes<D>(
        &mut self,
        start_beats: f64,
        end_beats: f64,
        block_start_sample: u64,
        samples_per_quarter: f64,
        max_poly: u32,
        update_fn: &mut D,
        out: &mut Vec<GraphEmission>,
    ) where
        D: GraphDriver,
    {
        let Some(reset_beats) = self.pending_reset_seed_emit_beat else {
            return;
        };
        if reset_beats + 1e-9 < start_beats {
            self.pending_reset_seed_emit_beat = None;
            return;
        }
        if reset_beats > end_beats + 1e-9 {
            return;
        }
        self.pending_reset_seed_emit_beat = None;
        let reset_sample = sample_time_for_beat(
            start_beats,
            block_start_sample,
            samples_per_quarter,
            reset_beats,
        );
        self.emit_reset_seeded_nodes(
            reset_beats,
            reset_sample,
            samples_per_quarter,
            max_poly,
            update_fn,
            out,
        );
    }

    fn emit_reset_seeded_nodes<D>(
        &mut self,
        reset_beats: f64,
        reset_sample: u64,
        samples_per_quarter: f64,
        max_poly: u32,
        update_fn: &mut D,
        out: &mut Vec<GraphEmission>,
    ) where
        D: GraphDriver,
    {
        // A reset just cleared the activity traces; refresh so arbitration and the
        // rule both read the post-reset (zero) suppression.
        self.refresh_group_suppression();
        let mut candidates = Vec::new();
        for idx in 0..self.num_nodes {
            if !self.nodes[idx].trigger_on_reset || self.nodes[idx].seed_on_reset <= 0.0 {
                continue;
            }
            let eval = NodeEval {
                node_index: idx,
                input: 0.0,
                energy: self.energy[idx],
                tick_index: self.tick_count[idx],
                beat: reset_beats,
                resolution: self.nodes[idx].resolution,
                delay_steps: self.nodes[idx].delay_steps,
                input_event: None,
                params: self.node_params_with_group_threshold(idx),
                state: self.node_user_state.get(idx).cloned().unwrap_or_default(),
            };
            self.tick_count[idx] = self.tick_count[idx].saturating_add(1);
            let decision = update_fn.update(&eval);
            if !decision.state_writes.is_empty() {
                if let Some(cell) = self.node_user_state.get_mut(idx) {
                    for (k, v) in &decision.state_writes {
                        cell.insert(k.clone(), *v);
                    }
                }
            }
            if !decision.fired {
                continue;
            }
            let swing = decision
                .emit
                .as_ref()
                .and_then(|emit| emit.swing)
                .unwrap_or(self.nodes[idx].swing);
            let (fire_sample, fire_beats) =
                swing.apply_to_timing(reset_sample, reset_beats, samples_per_quarter);
            let payload = self.resolve_emission_payload(idx, decision.emit.as_ref());
            candidates.push(GraphFiringCandidate {
                node_index: idx,
                fire_sample,
                fire_beats,
                grid_beats: reset_beats,
                emit: decision.emit,
                reset_graph_state: false,
                dampen_incoming: None,
                velocity: payload.velocity,
                note: payload.note,
                from_seed: true,
            });
        }

        candidates.sort_by_key(|c| (c.fire_sample, c.node_index));
        let accepted = self.max_poly_accept(&candidates, max_poly);
        for (cand_idx, candidate) in candidates.iter().enumerate() {
            if accepted[cand_idx] {
                self.commit_reset_seed_emission(candidate, update_fn, out);
                self.advance_cycle(candidate.node_index, reset_beats);
                self.bump_group_activity(candidate.node_index);
            }
        }
        // `graph-reset!` from a reset-seed fire, applied as on a boundary.
        let requested_resets = std::mem::take(&mut self.requested_resets);
        let patch_reset_nodes = requested_resets
            .iter()
            .filter(|(_, group)| group.is_none())
            .map(|(node_index, _)| (*node_index, false))
            .collect::<Vec<_>>();
        if !patch_reset_nodes.is_empty() {
            self.reset_preserving_firings(&patch_reset_nodes, &[], reset_beats);
        } else {
            for (_, group) in requested_resets {
                if let Some(group) = group {
                    self.reset_group(group, reset_beats);
                }
            }
        }
    }

    /// Emit the firing, reset the node's energy, and schedule its delayed scatter.
    ///
    /// The emitted event *and* the payload that rides the outgoing scatter are one and
    /// the same `GraphPayload`, so whatever the firing emits is what downstream nodes
    /// receive as their `in-event` — that identity is what makes per-hop fields
    /// accumulate around feedback loops (Ext 1's melodic cascade).
    ///
    /// Ext B: if the rule supplied an `(emit …)` spec, each field it names overrides
    /// the payload and each field it omits relays the incoming value verbatim (no
    /// implicit transpose — the author writes `(+ (in-note) (param :transpose))` if they
    /// want it). With no spec (a bare truthy `:update`), fall back to the legacy relay +
    /// `transpose`, preserving the native-neuron drop-in.
    fn commit_firing<D: GraphDriver>(
        &mut self,
        candidate: &GraphFiringCandidate,
        driver: &mut D,
        out: &mut Vec<GraphEmission>,
    ) {
        let node_index = candidate.node_index;
        let mut payload = self.resolve_emission_payload(node_index, candidate.emit.as_ref());
        let audible = self.run_node_process_patch(driver, candidate, &mut payload);
        let delay_offset_steps = driver.take_delay_offset_steps();
        self.after_reset[node_index] = false;
        self.requested_resets
            .extend(driver.take_reset_requests().into_iter().map(|group| (node_index, group)));
        if audible {
            self.push_emission_event(
                node_index,
                candidate.fire_sample,
                candidate.fire_beats,
                candidate.grid_beats,
                payload,
                candidate.emit.as_ref(),
                out,
            );
        }
        self.energy[node_index] = 0.0;
        if let Some(amount) = candidate.dampen_incoming {
            self.dampen_incoming(node_index, amount);
        }
        self.clear_incoming_triggers(node_index);
        self.push_outgoing_propagations(node_index, candidate.fire_beats, payload, false, delay_offset_steps);
    }

    fn record_sounding_note(&mut self, node_index: usize, sample_time: u64, payload: GraphPayload) {
        if self.node_sounding.len() != self.num_nodes {
            self.node_sounding.resize(self.num_nodes, Vec::new());
        }
        let spq = self.block_samples_per_quarter;
        if !spq.is_finite() || spq <= 0.0 {
            return;
        }
        let gate_samples = (payload.duration_beats.max(0.0) as f64 * spq).round() as u64;
        // The scheduler runs ahead of the audio clock by its lookahead; keep
        // anything that could still be sounding there (two beats covers any
        // lookahead) and drop the rest.
        let stale_before = sample_time.saturating_sub((2.0 * spq) as u64);
        let sounding = &mut self.node_sounding[node_index];
        sounding.retain(|note| note.end_sample >= stale_before);
        if sounding.len() >= NODE_SOUNDING_CAP {
            sounding.remove(0);
        }
        sounding.push(GraphSoundingNote {
            note: payload.note,
            velocity: payload.velocity,
            start_sample: sample_time,
            end_sample: sample_time.saturating_add(gate_samples.max(1)),
        });
    }

    fn record_lock_values(
        &mut self,
        node_index: usize,
        sample_time: u64,
        payload: GraphPayload,
        named_params: &[(crate::process::ParamRef, f32)],
        lock_targets: &[(usize, crate::process::ParamRef, f32)],
    ) {
        if self.node_lock_values.len() != self.num_nodes {
            self.node_lock_values.resize(self.num_nodes, Vec::new());
        }
        let spq = self.block_samples_per_quarter;
        if !spq.is_finite() || spq <= 0.0 {
            return;
        }
        let hold_samples = (payload.duration_beats.max(0.0) as f64 * spq).round() as u64;
        let end_sample = sample_time.saturating_add(hold_samples.max(1));
        let stale_before = sample_time.saturating_sub((2.0 * spq) as u64);
        let level = payload.velocity.clamp(0.0, 1.0);
        let entries = &mut self.node_lock_values[node_index];
        // A newer lock fire from the same node supersedes its previous hold at
        // `sample_time`, while keeping earlier values visible until the audio
        // clock reaches `sample_time`.
        for entry in entries.iter_mut() {
            if entry.end_sample > sample_time {
                entry.end_sample = sample_time;
            }
        }
        entries.retain(|entry| entry.end_sample > entry.start_sample && entry.end_sample >= stale_before);
        for (_, _, value) in lock_targets {
            if value.is_finite() {
                entries.push(GraphActiveLockValue {
                    value: *value,
                    level,
                    start_sample: sample_time,
                    end_sample,
                });
            }
        }
        for (_, value) in named_params {
            if value.is_finite() {
                entries.push(GraphActiveLockValue {
                    value: *value,
                    level,
                    start_sample: sample_time,
                    end_sample,
                });
            }
        }
        let overflow = entries.len().saturating_sub(NODE_LOCK_VALUES_CAP);
        if overflow > 0 {
            entries.drain(0..overflow);
        }
    }

    fn resolve_emission_payload(&self, node_index: usize, emit: Option<&EmitSpec>) -> GraphPayload {
        let incoming = self.source_event[node_index].unwrap_or_default();
        match emit {
            Some(spec) => GraphPayload {
                note: spec.note.unwrap_or(incoming.note),
                velocity: spec.velocity.unwrap_or(incoming.velocity),
                duration_beats: spec
                    .duration
                    .as_ref()
                    .unwrap_or(&self.nodes[node_index].duration)
                    .resolve_beats(
                        self.nodes[node_index].resolution,
                        self.nodes[node_index].delay_steps,
                        incoming,
                    ),
                aux: [
                    spec.aux[0].unwrap_or(incoming.aux[0]),
                    spec.aux[1].unwrap_or(incoming.aux[1]),
                    spec.aux[2].unwrap_or(incoming.aux[2]),
                    spec.aux[3].unwrap_or(incoming.aux[3]),
                ],
            },
            None => GraphPayload {
                note: incoming.note + self.nodes[node_index].transpose,
                velocity: incoming.velocity,
                duration_beats: self.nodes[node_index].duration.resolve_beats(
                    self.nodes[node_index].resolution,
                    self.nodes[node_index].delay_steps,
                    incoming,
                ),
                aux: incoming.aux,
            },
        }
    }

    fn push_emission_event(
        &mut self,
        node_index: usize,
        sample_time: u64,
        beat: f64,
        grid_beats: f64,
        payload: GraphPayload,
        emit: Option<&EmitSpec>,
        out: &mut Vec<GraphEmission>,
    ) {
        let lock = emit.is_some_and(|spec| spec.lock);
        let mut event = EmittedAccumulatorEvent {
            origin_note: None,
            offset_beats: 0.0,
            track: self.nodes[node_index].route,
            resolved: default_resolved(),
            chord: Vec::new(),
            chord_durations: Vec::new(),
            chord_step_transpose: 0.0,
            effect_params: Vec::new(),
            instrument_params: Vec::new(),
            named_params: Vec::new(),
        };
        event.resolved.transpose = payload.note;
        event.resolved.velocity = payload.velocity;
        event.resolved.duration = payload.duration_beats;
        // A node routed to a pad variant names it on every hit, applied
        // after the landing step's params like a jaki plock.
        let route_variant = self.nodes[node_index].route_variant;
        if !lock && route_variant > 0 {
            event.named_params.push((
                crate::process::ParamRef::Step {
                    param: crate::sequencer::StepParam::Variant,
                },
                route_variant as f32,
            ));
        }
        if let Some(spec) = emit {
            if !spec.named_params.is_empty() {
                event.named_params.extend(spec.named_params.iter().cloned());
            }
        }
        let visualization_event = GraphVisualizationEvent {
            node_index,
            track: event.track,
            sample_time,
            beat,
            transpose: payload.note,
            velocity: payload.velocity,
        };
        self.node_events[node_index] = Some(visualization_event);
        let lock_targets = emit
            .map(|spec| spec.lock_targets.clone())
            .unwrap_or_default();
        if !lock {
            if self.node_recent_notes.len() != self.num_nodes {
                self.node_recent_notes.resize(self.num_nodes, Vec::new());
            }
            let recent = &mut self.node_recent_notes[node_index];
            recent.push(payload.note);
            if recent.len() > NEURON_RECENT_NOTES {
                recent.remove(0);
            }
            self.record_sounding_note(node_index, sample_time, payload);
        } else {
            self.record_lock_values(
                node_index,
                sample_time,
                payload,
                &event.named_params,
                &lock_targets,
            );
        }
        self.event_history.push(visualization_event);
        let overflow = self
            .event_history
            .len()
            .saturating_sub(GRAPH_EVENT_HISTORY_CAP);
        if overflow > 0 {
            self.event_history.drain(0..overflow);
        }
        self.history_stamp = next_events_stamp();
        self.node_events_stamp = next_events_stamp();
        out.push(GraphEmission {
            sample_time,
            grid_beats,
            node_index,
            lock,
            lock_targets,
            event,
        });
        self.trigger_activity[node_index] = 1.0;
        self.trigger_visual_until_beats[node_index] =
            self.trigger_visual_until_beats[node_index].max(beat + TRIGGER_VISUAL_HOLD_BEATS);
    }

    /// Run the node's process patch (spec §2) on the resolved payload. Returns
    /// whether the emission is audible. Nodes with an empty chain skip the host
    /// round-trip entirely, so a graph without patches is byte-identical to
    /// the pre-processes engine.
    fn run_node_process_patch<D: GraphDriver>(
        &self,
        driver: &mut D,
        candidate: &GraphFiringCandidate,
        payload: &mut GraphPayload,
    ) -> bool {
        let node = &self.nodes[candidate.node_index];
        if node.process_chain.slots.is_empty() {
            return true;
        }
        let ctx = NodeEmitContext {
            node_index: candidate.node_index,
            beat: candidate.fire_beats,
            sample_time: candidate.fire_sample,
            route: node.route,
            step_beats: node.resolution.step_beats(16) as f32,
            process_chain: node.process_chain.clone(),
            neuron_recent_notes: self.node_recent_notes.clone(),
            after_reset: self.after_reset[candidate.node_index],
        };
        driver.emit(&ctx, payload)
    }

    fn commit_reset_seed_emission<D: GraphDriver>(
        &mut self,
        candidate: &GraphFiringCandidate,
        driver: &mut D,
        out: &mut Vec<GraphEmission>,
    ) {
        let node_index = candidate.node_index;
        let mut payload = self.resolve_emission_payload(node_index, candidate.emit.as_ref());
        let audible = self.run_node_process_patch(driver, candidate, &mut payload);
        let delay_offset_steps = driver.take_delay_offset_steps();
        // Same bookkeeping as `commit_firing`: the seed fire consumed the
        // node's `(reset-fired?)`, and its `graph-reset!` requests are applied
        // once every reset-seed fire has committed.
        self.after_reset[node_index] = false;
        self.requested_resets
            .extend(driver.take_reset_requests().into_iter().map(|group| (node_index, group)));
        if !audible {
            // Muted reset seed: still counts as fired for the graph.
            self.energy[node_index] = 0.0;
            self.push_outgoing_propagations(node_index, candidate.fire_beats, payload, false, delay_offset_steps);
            return;
        }
        self.push_emission_event(
            node_index,
            candidate.fire_sample,
            candidate.fire_beats,
            candidate.grid_beats,
            payload,
            candidate.emit.as_ref(),
            out,
        );
        self.energy[node_index] = 0.0;
        self.clear_incoming_triggers(node_index);
        self.push_outgoing_propagations(node_index, candidate.fire_beats, payload, true, delay_offset_steps);
    }

    fn drop_firing(&mut self, node_index: usize) {
        self.energy[node_index] = 0.0;
        self.clear_incoming_triggers(node_index);
    }

    fn dampen_incoming(&mut self, node_index: usize, amount: f64) {
        let amount = amount.clamp(0.0, 1.0);
        for edge_idx in self.incoming_triggers[node_index].iter().copied() {
            if let Some(edge) = self.edges.get_mut(edge_idx) {
                edge.dampening = (edge.dampening + amount).min(1.0);
            }
        }
    }

    fn recover_incoming(&mut self, node_index: usize, factor: f64) {
        let factor = factor.clamp(0.0, 1.0);
        for edge_idx in self.in_edges[node_index].iter().copied() {
            if let Some(edge) = self.edges.get_mut(edge_idx) {
                edge.dampening *= factor;
            }
        }
    }

    fn clear_incoming_triggers(&mut self, node_index: usize) {
        self.incoming_triggers[node_index].clear();
    }

    fn refresh_trigger_activity(&mut self, total_beats: f64) {
        for idx in 0..self.num_nodes {
            self.trigger_activity[idx] = if total_beats <= self.trigger_visual_until_beats[idx] {
                1.0
            } else {
                if self.node_events[idx].take().is_some() {
                    self.node_events_stamp = next_events_stamp();
                }
                0.0
            };
        }
    }

    /// Per-group polyphony (neural-groups spec §4.2): partition candidates by the
    /// firing node's group — a stable filter over the already-sorted list — and run
    /// the unmodified selection over each partition with the same `max_poly` budget.
    /// Groups never compete for each other's slots, so a loop in group B can't have
    /// its fire stolen (and its energy zeroed) by an unrelated hot cluster in group A.
    /// With every candidate in one group this delegates untouched, byte-identical to
    /// the pre-groups behavior.
    fn max_poly_accept(&mut self, candidates: &[GraphFiringCandidate], max_poly: u32) -> Vec<bool> {
        let accepted = self.max_poly_accept_grouped(candidates, max_poly);
        // Remember this boundary's winners as the Markov "previous state". Recorded
        // even when nothing was cut, so an uncontested boundary still steers the
        // next contested one.
        if self.last_accepted.len() != self.num_nodes {
            self.last_accepted.resize(self.num_nodes, false);
        }
        self.last_accepted.fill(false);
        for (idx, candidate) in candidates.iter().enumerate() {
            if accepted[idx] && candidate.node_index < self.num_nodes {
                self.last_accepted[candidate.node_index] = true;
            }
        }
        accepted
    }

    fn max_poly_accept_grouped(
        &mut self,
        candidates: &[GraphFiringCandidate],
        max_poly: u32,
    ) -> Vec<bool> {
        let mut accepted = vec![true; candidates.len()];
        if max_poly == 0 || candidates.len() <= max_poly as usize {
            return accepted;
        }
        let group_ids: Vec<u8> = candidates
            .iter()
            .map(|candidate| self.nodes[candidate.node_index].neural_group)
            .collect();
        if group_ids.iter().any(|&group| group != group_ids[0]) {
            accepted.fill(false);
            for group in 0..NEURAL_GROUP_MAX {
                let members: Vec<usize> = (0..candidates.len())
                    .filter(|&idx| group_ids[idx] == group)
                    .collect();
                if members.is_empty() {
                    continue;
                }
                let subset: Vec<GraphFiringCandidate> =
                    members.iter().map(|&idx| candidates[idx].clone()).collect();
                let subset_accepted = self.max_poly_accept_within(&subset, max_poly);
                for (subset_idx, &candidate_idx) in members.iter().enumerate() {
                    accepted[candidate_idx] = subset_accepted[subset_idx];
                }
            }
            return accepted;
        }
        self.max_poly_accept_within(candidates, max_poly)
    }

    /// The selection-mode arbitration over one group's candidates.
    fn max_poly_accept_within(
        &mut self,
        candidates: &[GraphFiringCandidate],
        max_poly: u32,
    ) -> Vec<bool> {
        let mut accepted = vec![true; candidates.len()];
        if max_poly == 0 || candidates.len() <= max_poly as usize {
            return accepted;
        }
        accepted.fill(false);
        let accepted_count = max_poly as usize;
        match self.max_poly_selection {
            NeuralMaxPolySelection::Deterministic => {
                for slot in accepted.iter_mut().take(accepted_count) {
                    *slot = true;
                }
            }
            NeuralMaxPolySelection::Propagation => {
                let mut indices = (0..candidates.len()).collect::<Vec<_>>();
                indices.sort_by(|left, right| {
                    let left_candidate = &candidates[*left];
                    let right_candidate = &candidates[*right];
                    self.propagation_selection_score(right_candidate.node_index)
                        .total_cmp(&self.propagation_selection_score(left_candidate.node_index))
                        .then(left_candidate.fire_sample.cmp(&right_candidate.fire_sample))
                        .then(left_candidate.node_index.cmp(&right_candidate.node_index))
                });
                for candidate_idx in indices.into_iter().take(accepted_count) {
                    accepted[candidate_idx] = true;
                }
            }
            NeuralMaxPolySelection::Random => {
                let mut indices = (0..candidates.len()).collect::<Vec<_>>();
                for pos in 0..accepted_count {
                    let selected = pos + self.random_index(indices.len() - pos);
                    indices.swap(pos, selected);
                }
                for candidate_idx in indices.into_iter().take(accepted_count) {
                    accepted[candidate_idx] = true;
                }
            }
            NeuralMaxPolySelection::Loudest => {
                self.accept_top_n(candidates, accepted_count, &mut accepted, |l, r| {
                    r.velocity
                        .total_cmp(&l.velocity)
                        .then(l.fire_sample.cmp(&r.fire_sample))
                        .then(l.node_index.cmp(&r.node_index))
                });
            }
            NeuralMaxPolySelection::LowestTranspose => {
                self.accept_top_n(candidates, accepted_count, &mut accepted, |l, r| {
                    l.note
                        .total_cmp(&r.note)
                        .then(l.fire_sample.cmp(&r.fire_sample))
                        .then(l.node_index.cmp(&r.node_index))
                });
            }
            NeuralMaxPolySelection::HighestTranspose => {
                self.accept_top_n(candidates, accepted_count, &mut accepted, |l, r| {
                    r.note
                        .total_cmp(&l.note)
                        .then(l.fire_sample.cmp(&r.fire_sample))
                        .then(l.node_index.cmp(&r.node_index))
                });
            }
            NeuralMaxPolySelection::SeedFirst => {
                self.accept_top_n(candidates, accepted_count, &mut accepted, |l, r| {
                    r.from_seed
                        .cmp(&l.from_seed)
                        .then(l.fire_sample.cmp(&r.fire_sample))
                        .then(l.node_index.cmp(&r.node_index))
                });
            }
            NeuralMaxPolySelection::Markov => {
                let weights = self.markov_selection_weights(candidates);
                for candidate_idx in self.weighted_sample_without_replacement(&weights, accepted_count)
                {
                    accepted[candidate_idx] = true;
                }
            }
        }
        accepted
    }

    /// Per-candidate transition weight for `markov` selection: the summed effective
    /// weight (`gather` × group gain) of every edge from a node that won the previous
    /// boundary into the candidate. When no previous winner reaches any candidate
    /// (first boundary after a reset, or a disconnected step) every candidate's total
    /// incoming weight stands in, so the matrix still shapes the draw; with no
    /// incoming weight at all the draw is uniform.
    fn markov_selection_weights(&self, candidates: &[GraphFiringCandidate]) -> Vec<f64> {
        let incoming = |target: usize, only_last_winners: bool| -> f64 {
            let mut total = 0.0;
            for &edge_idx in &self.in_edges[target] {
                let edge = self.edges[edge_idx];
                if edge.from >= self.num_nodes {
                    continue;
                }
                if only_last_winners && !self.last_accepted.get(edge.from).copied().unwrap_or(false)
                {
                    continue;
                }
                total += edge.gather() * self.group_gain_between(edge.from, target);
            }
            total
        };
        let transition: Vec<f64> = candidates
            .iter()
            .map(|candidate| incoming(candidate.node_index, true).max(0.0))
            .collect();
        if transition.iter().any(|&w| w > 0.0) {
            return transition;
        }
        let total_in: Vec<f64> = candidates
            .iter()
            .map(|candidate| incoming(candidate.node_index, false).max(0.0))
            .collect();
        if total_in.iter().any(|&w| w > 0.0) {
            return total_in;
        }
        vec![1.0; candidates.len()]
    }

    /// Draw `count` distinct indices, each proportional to its weight among the
    /// indices not yet drawn. Zero-weight indices are only drawn once every positive
    /// weight is exhausted (then uniformly), so `count` slots are always filled.
    fn weighted_sample_without_replacement(&mut self, weights: &[f64], count: usize) -> Vec<usize> {
        let mut remaining: Vec<usize> = (0..weights.len()).collect();
        let mut chosen = Vec::with_capacity(count);
        while chosen.len() < count && !remaining.is_empty() {
            let total: f64 = remaining.iter().map(|&idx| weights[idx]).sum();
            let pick = if total > 0.0 {
                let mut target = self.next_random_unit() * total;
                let mut pick = remaining.len() - 1;
                for (pos, &idx) in remaining.iter().enumerate() {
                    target -= weights[idx];
                    if target < 0.0 {
                        pick = pos;
                        break;
                    }
                }
                pick
            } else {
                self.random_index(remaining.len())
            };
            chosen.push(remaining.swap_remove(pick));
        }
        chosen
    }

    /// Sort candidate indices by `cmp` (best first) and mark the first `accepted_count`.
    fn accept_top_n(
        &self,
        candidates: &[GraphFiringCandidate],
        accepted_count: usize,
        accepted: &mut [bool],
        cmp: impl Fn(&GraphFiringCandidate, &GraphFiringCandidate) -> std::cmp::Ordering,
    ) {
        let mut indices = (0..candidates.len()).collect::<Vec<_>>();
        indices.sort_by(|left, right| cmp(&candidates[*left], &candidates[*right]));
        for candidate_idx in indices.into_iter().take(accepted_count) {
            accepted[candidate_idx] = true;
        }
    }

    /// A node's neural group as a group-matrix index. Every authoring path already
    /// clamps to `NEURAL_GROUP_MAX - 1` (manifest resolution, `graph-node :group`),
    /// so this is insurance for a runtime built straight from a hand-made node
    /// field: the group matrices are a fixed `NEURAL_GROUP_MAX` wide and an
    /// out-of-range group must never index past them.
    fn node_group_index(&self, node_index: usize) -> usize {
        (self.nodes[node_index].neural_group as usize).min(NEURAL_GROUP_MAX as usize - 1)
    }

    /// `G[group(from)][group(to)]` — the gain every cross-group contribution is
    /// scaled by at deposit time (spec §4.3). All-ones is exactly inert (`x * 1.0`
    /// is bit-identical), so the default reproduces pre-groups behavior.
    fn group_gain_between(&self, from_node: usize, to_node: usize) -> f64 {
        let from_group = self.node_group_index(from_node);
        let to_group = self.node_group_index(to_node);
        self.group_gain[from_group * NEURAL_GROUP_MAX as usize + to_group]
    }

    /// A node's threshold with the group suppression offset applied (spec §4.5's
    /// `θ_eff`). Read-time and engine-owned: the authored param map, the cached
    /// `nodes[idx].threshold` mirror, and the delta store are never mutated, so
    /// nothing transient can be committed into the user's patch. Returns the
    /// authored value untouched when suppression is zero (bit-identical inert path).
    ///
    /// Excitation (negative suppression) bottoms out at `group_excite_floor` × the
    /// authored threshold rather than at 0: a zero `θ_eff` satisfies `(>= energy
    /// threshold)` with no energy at all, so a cross-excited group would fire every
    /// boundary forever with nothing driving it.
    fn effective_threshold(&self, node_index: usize) -> f64 {
        let authored = self.nodes[node_index].threshold;
        let suppression = self.group_suppression[self.node_group_index(node_index)];
        if suppression == 0.0 {
            return authored;
        }
        let theta_max = self
            .node_param_ranges
            .get("threshold")
            .map(|range| range.max as f64)
            .unwrap_or(f64::INFINITY);
        let floor = (authored * self.group_excite_floor.clamp(0.0, 1.0)).min(theta_max);
        (authored + suppression).clamp(floor, theta_max)
    }

    /// The params map a node rule sees this boundary: the resolved map, with the
    /// group-derived `θ_eff` swapped in for `threshold` (spec §4.5) so no node rule
    /// changes. When suppression is zero the map is cloned untouched — byte-identical
    /// to pre-groups behavior.
    fn node_params_with_group_threshold(&self, node_index: usize) -> HashMap<String, f64> {
        let mut params = self.node_params[node_index].clone();
        let suppression = self.group_suppression[self.node_group_index(node_index)];
        if suppression != 0.0 {
            params.insert("threshold".to_string(), self.effective_threshold(node_index));
        }
        params
    }

    /// Refresh the per-boundary suppression snapshot `Σ_c H[c][g] * activity[c]`
    /// (spec §4.8 step 2). Called once per boundary before fire decisions; traces
    /// only mutate after commit (step 6), so every read within a boundary agrees.
    fn refresh_group_suppression(&mut self) {
        let k = NEURAL_GROUP_MAX as usize;
        for g in 0..k {
            let mut suppression = 0.0;
            for c in 0..k {
                suppression += self.group_coupling[c * k + g] * self.group_activity[c];
            }
            self.group_suppression[g] = suppression * self.group_coupling_scale;
        }
    }

    /// Record an accepted fire into its group's activity trace, normalized by member
    /// count so `H` entries stay comparable across differently-sized groups (§4.4).
    fn bump_group_activity(&mut self, node_index: usize) {
        let group = self.node_group_index(node_index);
        let members = (0..self.nodes.len())
            .filter(|&idx| self.node_group_index(idx) == group)
            .count()
            .max(1);
        let slot = &mut self.group_activity[group];
        *slot = (*slot + 1.0 / members as f64).min(GROUP_ACTIVITY_MAX);
    }

    /// One finest-grid decay tick of the activity traces, `factor.powf(step_beats)`
    /// per-beat conversion like delta leak (§4.4).
    fn decay_group_activity(&mut self, step_beats: f64) {
        if self.group_activity.iter().all(|activity| *activity == 0.0) {
            return;
        }
        let factor = self.group_trace_decay.clamp(0.0, 1.0).powf(step_beats);
        for activity in &mut self.group_activity {
            *activity *= factor;
        }
    }

    /// Read a group's activity trace (telemetry / tests).
    pub fn group_activity(&self, group: u8) -> f64 {
        self.group_activity
            .get(group as usize)
            .copied()
            .unwrap_or(0.0)
    }

    fn propagation_selection_score(&self, source: usize) -> f64 {
        let mut score = 0.0;
        for &edge_idx in &self.out_edges[source] {
            let edge = self.edges[edge_idx];
            if edge.to >= self.num_nodes {
                continue;
            }
            let amount = edge.gather() * self.group_gain_between(source, edge.to);
            if amount <= 0.0 {
                continue;
            }
            let threshold = self.effective_threshold(edge.to).max(1e-6);
            let projected = self.energy[edge.to] + amount;
            if projected >= threshold {
                score += 1_000.0 + (projected - threshold);
            } else {
                score += amount / threshold;
            }
        }
        score
    }

    fn random_index(&mut self, upper: usize) -> usize {
        debug_assert!(upper > 0);
        (self.next_random_u64() % upper as u64) as usize
    }

    fn next_random_unit(&mut self) -> f64 {
        (self.next_random_u64() >> 11) as f64 / (1_u64 << 53) as f64
    }

    fn next_random_u64(&mut self) -> u64 {
        self.random_state = self.random_state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        splitmix64(self.random_state)
    }

    fn push_seed_propagation(
        &mut self,
        node_index: usize,
        ready_after_beats: f64,
        payload: GraphPayload,
    ) {
        self.push_outgoing_propagations(node_index, ready_after_beats, payload, true, 0.0);
    }

    fn push_propagation(
        &mut self,
        node_index: usize,
        ready_after_beats: f64,
        payload: GraphPayload,
    ) {
        self.push_outgoing_propagations(node_index, ready_after_beats, payload, false, 0.0);
    }

    /// `delay_offset_steps` is the fire's process-written delay change
    /// (`docs/graph-node-processes-spec.md`, `delay` payload field): added to
    /// the node / edge delay of every propagation this fire pushes.
    fn push_outgoing_propagations(
        &mut self,
        node_index: usize,
        ready_after_beats: f64,
        payload: GraphPayload,
        external_seed: bool,
        delay_offset_steps: f32,
    ) {
        let outgoing = self.out_edges.get(node_index).cloned().unwrap_or_default();
        for distribution in [
            EdgeDistribution::BroadcastWeighted,
            EdgeDistribution::WeightedChoice,
        ] {
            let edge_indices = outgoing
                .iter()
                .copied()
                .filter(|&edge_idx| {
                    self.edges
                        .get(edge_idx)
                        .map(|edge| {
                            // `G` gates candidacy too (spec §4.3): a zero-gain edge must
                            // not win a weighted-choice slot only to deposit nothing.
                            edge.distribution == distribution
                                && edge.gather() * self.group_gain_between(edge.from, edge.to) > 0.0
                        })
                        .unwrap_or(false)
                })
                .collect::<Vec<_>>();
            match distribution {
                EdgeDistribution::BroadcastWeighted => {
                    for edge_idx in edge_indices {
                        self.push_edge_propagation(
                            node_index,
                            edge_idx,
                            ready_after_beats,
                            payload,
                            external_seed,
                            delay_offset_steps,
                        );
                    }
                }
                EdgeDistribution::WeightedChoice => {
                    if let Some(edge_idx) = self.choose_weighted_edge(&edge_indices) {
                        self.push_edge_propagation(
                            node_index,
                            edge_idx,
                            ready_after_beats,
                            payload,
                            external_seed,
                            delay_offset_steps,
                        );
                    }
                }
            }
        }
    }

    fn choose_weighted_edge(&mut self, edge_indices: &[usize]) -> Option<usize> {
        // Weight by the *effective* contribution — gather scaled by `G` — so a
        // down-gained cross-group edge sheds selection probability to its siblings
        // instead of winning the slot and depositing a scaled-down amount. All-ones
        // `G` leaves every amount (and the RNG stream) bit-identical.
        let amounts: Vec<f64> = edge_indices
            .iter()
            .map(|&edge_idx| {
                self.edges
                    .get(edge_idx)
                    .map(|edge| edge.gather() * self.group_gain_between(edge.from, edge.to))
                    .unwrap_or(0.0)
            })
            .collect();
        let total: f64 = amounts.iter().sum();
        if total <= 0.0 || !total.is_finite() {
            return None;
        }
        let mut cursor = self.next_random_unit() * total;
        for (&edge_idx, &amount) in edge_indices.iter().zip(&amounts) {
            if amount <= 0.0 {
                continue;
            }
            if cursor < amount {
                return Some(edge_idx);
            }
            cursor -= amount;
        }
        edge_indices.last().copied()
    }

    fn push_edge_propagation(
        &mut self,
        node_index: usize,
        edge_index: usize,
        ready_after_beats: f64,
        payload: GraphPayload,
        external_seed: bool,
        delay_offset_steps: f32,
    ) {
        let Some(edge) = self.edges.get(edge_index).copied() else {
            return;
        };
        if edge.from != node_index {
            return;
        }
        let delay_steps = if edge.delay_steps > 0 {
            edge.delay_steps
        } else {
            self.nodes[node_index].delay_steps
        };
        let delay_steps = if delay_offset_steps.is_finite() && delay_offset_steps != 0.0 {
            (delay_steps as f32 + delay_offset_steps).round().max(0.0) as u32
        } else {
            delay_steps
        };
        let remaining = delay_steps.max(1);
        self.pending[node_index].push(GraphPropagation {
            remaining_steps: remaining,
            ready_after_beats,
            payload,
            external_seed,
            edge_index,
        });
    }
}

fn normalized_node_params(
    num_nodes: usize,
    mut node_params: Vec<HashMap<String, f64>>,
) -> Vec<HashMap<String, f64>> {
    node_params.resize_with(num_nodes, HashMap::new);
    node_params
}

fn graph_delta_key_order(key: &GraphDeltaKey) -> (u8, usize, usize, &str) {
    match key {
        GraphDeltaKey::NodeDelay { node } => (0, *node, 0, "delay"),
        GraphDeltaKey::NodeParam { node, param } => (1, *node, 0, param.as_str()),
        GraphDeltaKey::EdgeParam { from, to, param } => {
            (2, *from, *to, param.as_str())
        }
    }
}

pub fn effective_delta_value(authored: f64, delta: f64, range: GraphDeltaRange) -> f64 {
    let range = range.normalized();
    let effective = (authored + delta).clamp(range.min, range.max);
    if !range.is_int {
        return effective;
    }
    if effective >= authored {
        effective.floor()
    } else {
        effective.ceil()
    }
}

fn grid_index_at(total_beats: f64, step_beats: f64) -> u64 {
    (total_beats / step_beats.max(1e-9)).floor().max(0.0) as u64
}

fn next_reset_beat_after(total_beats: f64, reset_interval_beats: f64) -> f64 {
    if reset_interval_beats > 0.0 {
        ((total_beats / reset_interval_beats).floor() + 1.0) * reset_interval_beats
    } else {
        0.0
    }
}

fn splitmix64(mut value: u64) -> u64 {
    value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^ (value >> 31)
}

/// Bit for `track` in a `u128` seed mask, or `None` if out of range (mirrors
/// `neural::seed_track_bit`).
fn seed_track_bit(track: usize) -> Option<u128> {
    if track < 128 {
        Some(1u128 << track)
    } else {
        None
    }
}

/// Build a `seed-from` mask from a list of input track indices.
pub fn seed_track_mask(tracks: &[usize]) -> u128 {
    tracks
        .iter()
        .filter_map(|&t| seed_track_bit(t))
        .fold(0, |m, b| m | b)
}

// ───────────────────────────── Authored manifest ─────────────────────────────
//
// The *manifest* is the parsed, still-symbolic form of a graph-mode `def-sequencer`
// (shape + node prototype + edge sets + sequencer-level config). It is produced from
// the published lisp body (see `lisp_host::parse_graph_manifest`) and `materialize`d
// into the SoA node field + edge set that drives [`GraphRuntime`]. Keeping it a plain
// data type (no lisp dependency) lets it be built and tested directly.

/// The node field. Materializes the node count + addressing (spec §2.4).
#[derive(Clone, Debug, PartialEq)]
pub enum ShapeSpec {
    /// `R*C` nodes addressed `(r,c)`, flat index `r*C+c`.
    Grid { rows: usize, cols: usize },
    /// `N` nodes, index `0..N`.
    Line(usize),
    /// `default` active nodes by default, expandable up to `max` while retaining
    /// dormant per-pattern overrides for inactive nodes and edges.
    VariableLine {
        default: usize,
        min: usize,
        max: usize,
    },
    /// Like line, with wrap semantics for neighbor topologies.
    Ring(usize),
}

impl ShapeSpec {
    pub fn num_nodes(&self) -> usize {
        match *self {
            ShapeSpec::Grid { rows, cols } => rows * cols,
            ShapeSpec::Line(n) | ShapeSpec::Ring(n) => n,
            ShapeSpec::VariableLine { default, .. } => default,
        }
    }

    pub fn capacity_num_nodes(&self) -> usize {
        match *self {
            ShapeSpec::VariableLine { max, .. } => max,
            _ => self.num_nodes(),
        }
    }

    pub fn resolved_node_count(&self, overrides: Option<&ProjectGraphOverrides>) -> usize {
        match *self {
            ShapeSpec::VariableLine { default, min, max } => overrides
                .and_then(|overrides| overrides.node_count)
                .map(|count| count as usize)
                .unwrap_or(default)
                .clamp(min, max),
            _ => self.num_nodes(),
        }
    }

    pub fn variable_line_bounds(&self) -> Option<(usize, usize, usize)> {
        match *self {
            ShapeSpec::VariableLine { default, min, max } => Some((default, min, max)),
            _ => None,
        }
    }

    pub fn is_variable_line(&self) -> bool {
        matches!(self, ShapeSpec::VariableLine { .. })
    }
}

/// Which input track(s) seed a node (spec §4). Defaults to following `:route`.
#[derive(Clone, Debug, PartialEq)]
pub enum SeedFrom {
    /// Follow `:route` — "the track I write to is the track I listen to".
    Route,
    /// Explicit input track set (decouples input from output).
    Tracks(Vec<usize>),
}

impl Default for SeedFrom {
    fn default() -> Self {
        SeedFrom::Route
    }
}

/// A behavioral param descriptor (`:params` entry, spec §2.2/§2.3). The engine only
/// stores the default; the lisp `:update`/`:gather` reads it. v1a tracks the numeric
/// default and range; richer kinds (enum/string) are deferred.
#[derive(Clone, Debug, PartialEq)]
pub struct ParamSpec {
    pub name: String,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    /// True for `:int` params (clamped/rounded), false for `:float`.
    pub is_int: bool,
}

/// Elapsed-time decay applied to a leaky state cell (`:leak (per-step :energy-decay)`).
#[derive(Clone, Debug, PartialEq)]
pub enum LeakSpec {
    /// Decay by the sequencer-level `:energy-decay` once per finest grid step.
    PerStepEnergyDecay,
    /// Decay by an explicit factor once per finest grid step.
    PerStep(f64),
}

/// A runtime state cell (`:state` entry). v1a's only meaningful cell is `energy`.
#[derive(Clone, Debug, PartialEq)]
pub struct StateSpec {
    pub name: String,
    pub leak: Option<LeakSpec>,
}

/// A node prototype (`def-node`). Intrinsics are engine-read defaults; `params`/`state`
/// are author-defined; `update_source` is the serialized `:update` body the scheduler
/// compiles once and invokes per node-event.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeProto {
    pub name: String,
    pub resolution: Timebase,
    pub delay_steps: u32,
    pub quantize: Option<Timebase>,
    pub route: Option<usize>,
    pub seed_from: SeedFrom,
    pub duration: Option<GraphDurationSpec>,
    pub swing: Option<GraphSwingSpec>,
    pub reduce: Reduce,
    pub event_select: EventSelect,
    pub params: Vec<ParamSpec>,
    pub state: Vec<StateSpec>,
    pub update_source: Option<String>,
}

impl Default for NodeProto {
    fn default() -> Self {
        Self {
            name: String::new(),
            resolution: Timebase::Sixteenth,
            delay_steps: 0,
            quantize: None,
            route: None,
            seed_from: SeedFrom::Route,
            duration: None,
            swing: None,
            reduce: Reduce::Sum,
            event_select: EventSelect::Newest,
            params: Vec::new(),
            state: Vec::new(),
            update_source: None,
        }
    }
}

impl NodeProto {
    pub fn param_default(&self, name: &str) -> Option<f64> {
        self.params
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.default)
    }
}

/// The adjacency a topology generator expands at build time (spec §2.5). v1 ships only
/// `all-to-all`.
#[derive(Clone, Debug, PartialEq)]
pub enum Topology {
    AllToAll,
}

/// An edge set (`edges`): source/target prototype names, topology, the `:gather`
/// kernel source, distribution policy, and edge param defaults (`weight`,
/// `dampening`, `delay`).
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeSetSpec {
    pub from: String,
    pub to: String,
    pub topology: Topology,
    pub distribution: EdgeDistribution,
    pub gather_source: Option<String>,
    pub params: Vec<ParamSpec>,
}

impl EdgeSetSpec {
    fn param_default(&self, name: &str) -> f64 {
        self.params
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.default)
            .unwrap_or(0.0)
    }
}

/// A fully parsed graph-mode `def-sequencer`. v1: exactly one prototype applying to
/// every cell of the shape.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphManifest {
    pub id: u64,
    pub name: String,
    /// The drum rack this instance belongs to, if any. Rack-owned instances are
    /// namespaced: their `id` hashes `name@rack:<gid>` so two racks can run the
    /// same script side by side. See `ProjectGraphOverrides::owner_rack`.
    pub owner_rack: Option<u64>,
    pub shape: ShapeSpec,
    pub energy_decay: f64,
    pub reset_every_beats: f64,
    pub seed_on_reset: f64,
    pub max_poly: u32,
    pub max_poly_selection: NeuralMaxPolySelection,
    pub duration: GraphDurationSpec,
    pub swing: GraphSwingSpec,
    /// Optional modules the scheduler VM imports before compiling `:update`.
    pub requires: Vec<String>,
    /// When true, this graph runs in the pre-step stage so `:lock true` holds
    /// cover step triggers landing on the exact same boundary.
    pub before_steps: bool,
    pub node: NodeProto,
    pub edge_sets: Vec<EdgeSetSpec>,
}

impl GraphManifest {
    /// The one override record that belongs to this instance. Ids are exact;
    /// a name match only counts inside the same owner, so a rack-owned copy of
    /// a script never picks up the project-owned copy's overrides (or vice
    /// versa). Every match site goes through here.
    pub fn matches_overrides(&self, overrides: &ProjectGraphOverrides) -> bool {
        overrides.sequencer_id == self.id
            || (overrides.sequencer_name == self.name && overrides.owner_rack == self.owner_rack)
    }

    /// True if `other` materializes to the same runtime identity and edge topology.
    /// Live-editable config fields such as route, delay, threshold, weight, and
    /// default dampening are intentionally compatible because they can be applied to
    /// an existing runtime without replacing state.
    pub fn structurally_compatible(&self, other: &GraphManifest) -> bool {
        let current = self.runtime_config_with_overrides(None);
        let next = other.runtime_config_with_overrides(None);
        current.id == next.id
            && current.num_nodes() == next.num_nodes()
            && current.edges.len() == next.edges.len()
            && current
                .edges
                .iter()
                .zip(&next.edges)
                .all(|(current, next)| current.from == next.from && current.to == next.to)
    }

    /// Expand the manifest into the node field + edge set for [`GraphRuntime::new`],
    /// applying prototype defaults to every instance. Per-instance plocks (weights,
    /// per-node delay edits) are layered on later by the serialization store; this is
    /// the zero-override baseline.
    pub fn materialize(&self) -> GraphRuntime {
        self.materialize_with_overrides(None)
    }

    pub fn runtime_config_with_overrides(
        &self,
        overrides: Option<&ProjectGraphOverrides>,
    ) -> GraphRuntimeConfig {
        let num_nodes = self.shape.resolved_node_count(overrides);
        let proto_params = self
            .node
            .params
            .iter()
            .map(|param| (param.name.clone(), param.default))
            .collect::<HashMap<_, _>>();
        let mut nodes = Vec::with_capacity(num_nodes);
        let mut node_params = vec![proto_params; num_nodes];
        for idx in 0..num_nodes {
            let mut route = self.node.route;
            let mut route_variant = 0u32;
            let mut gate_target = None;
            let mut seed_from = self.node.seed_from.clone();
            let mut resolution_cycle = vec![self.node.resolution];
            let mut delay_steps = self.node.delay_steps;
            let mut quantize_cycle = vec![self.node.quantize];
            let mut seed_on_reset = self.seed_on_reset;
            let mut trigger_on_reset = false;
            let mut duration = self
                .node
                .duration
                .clone()
                .unwrap_or_else(|| self.duration.clone());
            let mut swing = self.node.swing.unwrap_or(self.swing);
            let mut neural_group = 0u8;
            let mut process_chain = crate::process::TrackProcessChain::default();
            if let Some(overrides) = overrides {
                for intrinsic in overrides.node_intrinsics.iter().filter(|intrinsic| {
                    intrinsic.group == self.node.name && intrinsic.instance == idx
                }) {
                    if let Some(values) = &intrinsic.resolution {
                        if !values.is_empty() {
                            resolution_cycle = values
                                .iter()
                                .map(|index| Timebase::from_index(*index as u32))
                                .collect();
                        }
                    }
                    if let Some(value) = intrinsic.delay_steps {
                        delay_steps = value;
                    }
                    if let Some(value) = &intrinsic.quantize {
                        quantize_cycle = value.to_quantize_cycle();
                    }
                    if let Some(value) = &intrinsic.route {
                        route = value.to_route();
                        gate_target = value.to_gate_target();
                    }
                    if let Some(value) = intrinsic.route_variant {
                        route_variant = value;
                    }
                    if let Some(value) = &intrinsic.seed_from {
                        seed_from = SeedFrom::from(value);
                    }
                    if let Some(value) = intrinsic.seed_on_reset {
                        if value.is_finite() {
                            seed_on_reset = value.max(0.0);
                            trigger_on_reset = seed_on_reset > 0.0;
                        }
                    }
                    if let Some(value) = &intrinsic.duration {
                        duration = value.clone();
                    }
                    if let Some(value) = intrinsic.swing {
                        swing = value;
                    }
                    if let Some(value) = intrinsic.neural_group {
                        neural_group = value.min(NEURAL_GROUP_MAX - 1);
                    }
                    if let Some(value) = &intrinsic.process_chain {
                        process_chain = value.clone();
                    }
                }
                for param in overrides
                    .node_params
                    .iter()
                    .filter(|param| param.group == self.node.name && param.instance == idx)
                {
                    node_params[idx].insert(param.param.clone(), param.value);
                }
            }
            let seed_track_mask = match &seed_from {
                SeedFrom::Route => route.map(|t| seed_track_mask(&[t])).unwrap_or(0),
                SeedFrom::Tracks(tracks) => seed_track_mask(tracks),
            };
            nodes.push(GraphNode {
                resolution: resolution_cycle[0],
                resolution_cycle,
                delay_steps,
                quantize: quantize_cycle[0],
                quantize_cycle,
                route,
                route_variant: if route.is_some() { route_variant } else { 0 },
                gate_target,
                seed_track_mask,
                reduce: self.node.reduce,
                event_select: self.node.event_select,
                seed_on_reset,
                trigger_on_reset,
                transpose: node_params[idx].get("transpose").copied().unwrap_or(0.0) as f32,
                threshold: node_params[idx].get("threshold").copied().unwrap_or(1.0),
                duration,
                swing,
                neural_group,
                process_chain,
            });
        }

        let mut edges = Vec::new();
        for set in &self.edge_sets {
            let edge_group = edge_set_group_id(set);
            let weight = set.param_default("weight");
            let dampening = set.param_default("dampening");
            let delay_steps = set.param_default("delay").max(0.0).round() as u32;
            match set.topology {
                Topology::AllToAll => {
                    for from in 0..num_nodes {
                        for to in 0..num_nodes {
                            let mut edge = GraphEdge {
                                from,
                                to,
                                weight,
                                dampening,
                                delay_steps,
                                distribution: set.distribution,
                            };
                            if let Some(overrides) = overrides {
                                for param in overrides.edge_params.iter().filter(|param| {
                                    param.group == edge_group
                                        && param.from == from
                                        && param.to == to
                                }) {
                                    match param.param.as_str() {
                                        "weight" => edge.weight = param.value,
                                        "dampening" => edge.dampening = param.value.clamp(0.0, 1.0),
                                        "delay" | "delay-steps" => {
                                            edge.delay_steps = param.value.max(0.0).round() as u32
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            edges.push(edge);
                        }
                    }
                }
            }
        }

        let reset_every_beats = overrides
            .and_then(|o| o.reset_every_beats)
            .unwrap_or(self.reset_every_beats);
        let max_poly = overrides.and_then(|o| o.max_poly).unwrap_or(self.max_poly);
        let max_poly_selection = overrides
            .and_then(|o| o.max_poly_selection)
            .unwrap_or(self.max_poly_selection);

        let mut config = GraphRuntimeConfig::new(
            self.id,
            self.name.clone(),
            nodes,
            edges,
            self.energy_decay,
            reset_every_beats,
            max_poly,
            max_poly_selection,
            self.duration.clone(),
            self.swing,
            node_params,
        );
        config.group_gain = normalized_group_matrix(
            overrides.and_then(|o| o.group_gain.as_ref()),
            GROUP_GAIN_DEFAULT,
            GROUP_GAIN_MIN,
            GROUP_GAIN_MAX,
        );
        config.group_coupling = normalized_group_matrix(
            overrides.and_then(|o| o.group_coupling.as_ref()),
            GROUP_COUPLING_DEFAULT,
            GROUP_COUPLING_MIN,
            GROUP_COUPLING_MAX,
        );
        config.group_trace_decay = overrides
            .and_then(|o| o.group_trace_decay)
            .filter(|value| value.is_finite())
            .map(|value| value.clamp(0.0, 1.0))
            .unwrap_or(GROUP_TRACE_DECAY_DEFAULT);
        config.group_coupling_scale = overrides
            .and_then(|o| o.group_coupling_scale)
            .filter(|value| value.is_finite())
            .map(|value| value.clamp(0.0, GROUP_COUPLING_SCALE_MAX))
            .unwrap_or(GROUP_COUPLING_SCALE_DEFAULT);
        config.group_excite_floor = overrides
            .and_then(|o| o.group_excite_floor)
            .filter(|value| value.is_finite())
            .map(|value| value.clamp(0.0, 1.0))
            .unwrap_or(GROUP_EXCITE_FLOOR_DEFAULT);
        config.node_param_ranges = self
            .node
            .params
            .iter()
            .map(|param| {
                (
                    param.name.clone(),
                    GraphDeltaRange {
                        min: param.min,
                        max: param.max,
                        is_int: param.is_int,
                    },
                )
            })
            .collect();
        for edge_set in &self.edge_sets {
            for param in &edge_set.params {
                config
                    .edge_param_ranges
                    .entry(param.name.clone())
                    .or_insert(GraphDeltaRange {
                        min: param.min,
                        max: param.max,
                        is_int: param.is_int,
                    });
            }
        }
        config
    }

    pub fn materialize_with_overrides(
        &self,
        overrides: Option<&ProjectGraphOverrides>,
    ) -> GraphRuntime {
        GraphRuntime::new_from_config(self.runtime_config_with_overrides(overrides))
    }
}

pub fn edge_set_group_id(set: &EdgeSetSpec) -> String {
    format!("{}->{}", set.from, set.to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rack_owned_config_resolves_member_routes_and_seed_masks_to_tracks() {
        let members = vec![RackMembership { group_id: 7, members: vec![4, 9, 2] }];
        let mut nodes: Vec<GraphNode> = (0..4).map(|_| GraphNode::default()).collect();
        nodes[0].route = Some(0);
        nodes[1].route = Some(2);
        nodes[2].route = Some(3); // member the rack does not have
        nodes[3].route = None;
        nodes[0].seed_track_mask = seed_track_mask(&[0, 1]);
        nodes[2].seed_track_mask = seed_track_mask(&[5]);
        let mut config = runtime_config(1, nodes.clone(), Vec::new());

        let mut untouched = runtime_config(1, nodes, Vec::new());
        resolve_rack_member_routes(&mut untouched, None, &members);
        assert_eq!(untouched.nodes[1].route, Some(2), "project-owned configs pass through");

        resolve_rack_member_routes(&mut config, Some(7), &members);
        assert_eq!(config.nodes[0].route, Some(4));
        assert_eq!(config.nodes[1].route, Some(2));
        assert_eq!(config.nodes[2].route, None, "a missing member routes nowhere");
        assert_eq!(config.nodes[3].route, None);
        assert_eq!(config.nodes[0].seed_track_mask, seed_track_mask(&[4, 9]));
        assert_eq!(config.nodes[2].seed_track_mask, 0);

        let mut unknown_rack = runtime_config(1, config.nodes.clone(), Vec::new());
        resolve_rack_member_routes(&mut unknown_rack, Some(99), &members);
        assert!(unknown_rack.nodes.iter().all(|node| node.route.is_none()));
    }

    #[test]
    fn rack_member_leave_silences_its_nodes_and_shifts_later_members() {
        let intrinsic = |instance: usize, route: Option<ProjectGraphRouteOverride>, seed: Option<ProjectGraphSeedFrom>| {
            ProjectGraphNodeIntrinsicOverride {
                group: "n".into(),
                instance,
                resolution: None,
                delay_steps: None,
                quantize: None,
                route,
                route_variant: None,
                seed_from: seed,
                seed_on_reset: None,
                duration: None,
                swing: None,
                neural_group: None,
                process_chain: None,
            }
        };
        let mut owned = ProjectGraphOverrides {
            sequencer_id: 1,
            sequencer_name: "g".into(),
            owner_rack: Some(3),
            node_intrinsics: vec![
                intrinsic(0, Some(ProjectGraphRouteOverride::Track(0)), None),
                intrinsic(1, Some(ProjectGraphRouteOverride::Track(1)), Some(ProjectGraphSeedFrom::Tracks(vec![0, 1, 2]))),
                intrinsic(2, Some(ProjectGraphRouteOverride::Track(2)), Some(ProjectGraphSeedFrom::Route)),
            ],
            ..ProjectGraphOverrides::default()
        };
        assert!(!owned.remap_after_rack_member_removed(4, 1), "another rack's leave is ignored");
        assert!(owned.remap_after_rack_member_removed(3, 1));
        assert_eq!(owned.node_intrinsics[0].route, Some(ProjectGraphRouteOverride::Track(0)));
        assert_eq!(owned.node_intrinsics[1].route, Some(ProjectGraphRouteOverride::None));
        assert_eq!(owned.node_intrinsics[2].route, Some(ProjectGraphRouteOverride::Track(1)));
        assert_eq!(
            owned.node_intrinsics[1].seed_from,
            Some(ProjectGraphSeedFrom::Tracks(vec![0, 1]))
        );
        assert_eq!(owned.node_intrinsics[2].seed_from, Some(ProjectGraphSeedFrom::Route));

        let mut project = ProjectGraphOverrides {
            sequencer_id: 2,
            sequencer_name: "g".into(),
            node_intrinsics: vec![intrinsic(0, Some(ProjectGraphRouteOverride::Track(1)), None)],
            ..ProjectGraphOverrides::default()
        };
        assert!(!project.remap_after_rack_member_removed(3, 1), "project-owned is untouched");
        assert_eq!(project.node_intrinsics[0].route, Some(ProjectGraphRouteOverride::Track(1)));
    }

    #[test]
    fn override_matching_is_exact_by_id_and_name_only_within_the_same_owner() {
        let project = GraphManifest {
            id: 10,
            name: "shared".into(),
            owner_rack: None,
            shape: ShapeSpec::Line(1),
            energy_decay: 1.0,
            reset_every_beats: 0.0,
            seed_on_reset: 0.0,
            max_poly: 0,
            max_poly_selection: NeuralMaxPolySelection::Deterministic,
            duration: GraphDurationSpec::default(),
            swing: GraphSwingSpec::default(),
            requires: Vec::new(),
            before_steps: false,
            node: NodeProto::default(),
            edge_sets: Vec::new(),
        };
        let mut rack = project.clone();
        rack.id = 11;
        rack.owner_rack = Some(5);
        let by_name_project = ProjectGraphOverrides {
            sequencer_id: 999,
            sequencer_name: "shared".into(),
            ..ProjectGraphOverrides::default()
        };
        let by_name_rack = ProjectGraphOverrides { owner_rack: Some(5), ..by_name_project.clone() };
        let by_id_rack = ProjectGraphOverrides { sequencer_id: 11, sequencer_name: "x".into(), ..ProjectGraphOverrides::default() };
        assert!(project.matches_overrides(&by_name_project));
        assert!(!project.matches_overrides(&by_name_rack));
        assert!(!project.matches_overrides(&by_id_rack));
        assert!(rack.matches_overrides(&by_name_rack));
        assert!(!rack.matches_overrides(&by_name_project));
        assert!(rack.matches_overrides(&by_id_rack));
    }

    /// A node that fires when its integrated energy reaches `threshold`.
    fn threshold_update(thresholds: Vec<f64>) -> impl FnMut(&NodeEval) -> NodeFire {
        move |eval: &NodeEval| NodeFire {
            fired: eval.energy >= thresholds[eval.node_index],
            ..NodeFire::default()
        }
    }

    fn node(resolution: Timebase) -> GraphNode {
        GraphNode {
            resolution,
            resolution_cycle: vec![resolution],
            ..GraphNode::default()
        }
    }

    fn run(
        runtime: &mut GraphRuntime,
        end_beats: f64,
        max_poly: u32,
        thresholds: Vec<f64>,
    ) -> Vec<GraphEmission> {
        let mut out = Vec::new();
        let mut update = threshold_update(thresholds);
        runtime.process_block(0.0, end_beats, 0, 48_000.0, max_poly, &mut update, &mut out);
        out
    }

    fn run_on_input(runtime: &mut GraphRuntime, end_beats: f64) -> Vec<GraphEmission> {
        let mut out = Vec::new();
        runtime.process_block(
            0.0,
            end_beats,
            0,
            48_000.0,
            0,
            |eval| NodeFire {
                fired: eval.input > 0.0,
                ..NodeFire::default()
            },
            &mut out,
        );
        out
    }

    fn runtime_config(id: u64, nodes: Vec<GraphNode>, edges: Vec<GraphEdge>) -> GraphRuntimeConfig {
        GraphRuntimeConfig::new(
            id,
            "g".into(),
            nodes,
            edges,
            1.0,
            0.0,
            0,
            NeuralMaxPolySelection::Deterministic,
            GraphDurationSpec::default(),
            GraphSwingSpec::default(),
            Vec::new(),
        )
    }

    fn delta_runtime() -> GraphRuntime {
        let mut graph_node = node(Timebase::Sixteenth);
        graph_node.delay_steps = 4;
        graph_node.transpose = 0.0;
        graph_node.threshold = 1.0;
        let mut config = runtime_config(
            77,
            vec![graph_node],
            vec![GraphEdge::new(0, 0, 0.2)],
        );
        config.node_params = vec![HashMap::from([
            ("transpose".to_string(), 0.0),
            ("threshold".to_string(), 1.0),
        ])];
        config.node_param_ranges = HashMap::from([
            (
                "transpose".to_string(),
                GraphDeltaRange {
                    min: -48.0,
                    max: 48.0,
                    is_int: true,
                },
            ),
            (
                "threshold".to_string(),
                GraphDeltaRange {
                    min: 0.0,
                    max: 4.0,
                    is_int: false,
                },
            ),
        ]);
        config.edge_param_ranges = HashMap::from([(
            "weight".to_string(),
            GraphDeltaRange {
                min: -1.0,
                max: 1.0,
                is_int: false,
            },
        )]);
        GraphRuntime::new_from_config(config)
    }

    #[test]
    fn graph_deltas_compose_quantize_clamp_leak_and_clear_without_touching_authored_values() {
        let mut runtime = delta_runtime();
        let transpose = GraphDeltaKey::NodeParam {
            node: 0,
            param: "transpose".to_string(),
        };
        runtime.nudge(transpose.clone(), 0.75).unwrap();
        runtime.nudge(transpose.clone(), 0.75).unwrap();
        assert_eq!(runtime.delta(&transpose), 1.5);
        assert_eq!(runtime.nodes[0].transpose, 1.0);

        runtime.nudge(transpose.clone(), 1_000.0).unwrap();
        assert_eq!(runtime.delta(&transpose), 96.0);
        assert_eq!(runtime.nodes[0].transpose, 48.0);

        let edge = GraphDeltaKey::EdgeParam {
            from: 0,
            to: 0,
            param: "weight".to_string(),
        };
        runtime.nudge(edge.clone(), 0.3).unwrap();
        assert!((runtime.edges[0].weight - 0.5).abs() < 1e-6);

        runtime.clear_deltas();
        assert_eq!(runtime.delta(&transpose), 0.0);
        assert_eq!(runtime.nodes[0].transpose, 0.0);
        assert!((runtime.edges[0].weight - 0.2).abs() < 1e-6);

        runtime.nudge(transpose.clone(), 2.0).unwrap();
        runtime.set_delta_leak_per_beat(0.5).unwrap();
        let mut out = Vec::new();
        runtime.process_block(0.0, 1.0, 0, 48_000.0, 0, |_| NodeFire::default(), &mut out);
        assert!((runtime.delta(&transpose) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn periodic_reset_keeps_graph_deltas_but_transport_reset_clears_them() {
        let mut runtime = delta_runtime();
        runtime.reset_interval_beats = 0.5;
        let delay = GraphDeltaKey::NodeDelay { node: 0 };
        runtime.nudge(delay.clone(), -1.5).unwrap();
        let mut out = Vec::new();
        runtime.process_block(0.0, 0.75, 0, 48_000.0, 0, |_| NodeFire::default(), &mut out);
        assert!(runtime.delta(&delay).abs() > 1.0);
        assert_eq!(runtime.nodes[0].delay_steps, 3);

        runtime.reset_transport(0.0);
        assert_eq!(runtime.delta(&delay), 0.0);
        assert_eq!(runtime.nodes[0].delay_steps, 4);
    }

    #[test]
    fn graph_duration_default_is_one_node_step() {
        let mut source = node(Timebase::Sixteenth);
        source.seed_track_mask = seed_track_mask(&[0]);
        let target = node(Timebase::Sixteenth);
        let mut runtime = GraphRuntime::new(
            1,
            "g".into(),
            vec![source, target],
            vec![GraphEdge::new(0, 1, 1.0)],
            1.0,
            0.0,
        );
        runtime.seed(0, 0.0, GraphPayload::default());

        let out = run_on_input(&mut runtime, 1.0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(out[0].event.resolved.duration, 0.25);
    }

    #[test]
    fn graph_duration_delay_uses_node_delay_steps() {
        let mut source = node(Timebase::Sixteenth);
        source.seed_track_mask = seed_track_mask(&[0]);
        let mut target = node(Timebase::Sixteenth);
        target.delay_steps = 2;
        target.duration = GraphDurationSpec::Delay;
        let mut runtime = GraphRuntime::new(
            1,
            "g".into(),
            vec![source, target],
            vec![GraphEdge::new(0, 1, 1.0)],
            1.0,
            0.0,
        );
        runtime.seed(0, 0.0, GraphPayload::default());

        let out = run_on_input(&mut runtime, 1.0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(out[0].event.resolved.duration, 0.5);
    }

    #[test]
    fn graph_duration_seed_inherits_incoming_payload_duration() {
        let mut source = node(Timebase::Sixteenth);
        source.seed_track_mask = seed_track_mask(&[0]);
        let mut target = node(Timebase::Sixteenth);
        target.duration = GraphDurationSpec::Seed;
        let mut runtime = GraphRuntime::new(
            1,
            "g".into(),
            vec![source, target],
            vec![GraphEdge::new(0, 1, 1.0)],
            1.0,
            0.0,
        );
        runtime.seed(
            0,
            0.0,
            GraphPayload {
                note: 0.0,
                velocity: 1.0,
                duration_beats: 0.75,
                ..GraphPayload::default()
            },
        );

        let out = run_on_input(&mut runtime, 1.0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(out[0].event.resolved.duration, 0.75);
    }

    #[test]
    fn emit_duration_overrides_node_default_and_propagates_downstream() {
        let mut seed = node(Timebase::Quarter);
        seed.seed_track_mask = seed_track_mask(&[0]);
        let n0 = node(Timebase::Quarter);
        let mut n1 = node(Timebase::Quarter);
        n1.duration = GraphDurationSpec::Seed;
        let mut runtime = GraphRuntime::new(
            1,
            "g".into(),
            vec![seed, n0, n1],
            vec![GraphEdge::new(0, 1, 1.0), GraphEdge::new(1, 2, 1.0)],
            1.0,
            0.0,
        );
        runtime.seed(0, 0.0, GraphPayload::default());

        let mut out = Vec::new();
        runtime.process_block(
            0.0,
            3.0,
            0,
            48_000.0,
            0,
            |eval| NodeFire {
                fired: eval.input > 0.0,
                emit: (eval.node_index == 1).then(|| EmitSpec {
                    duration: Some(GraphDurationSpec::Beats { value: 0.5 }),
                    swing: None,
                    ..EmitSpec::default()
                }),
                ..NodeFire::default()
            },
            &mut out,
        );

        let node0 = out
            .iter()
            .find(|emission| emission.node_index == 1)
            .expect("node 0 emission");
        let node1 = out
            .iter()
            .find(|emission| emission.node_index == 2)
            .expect("node 1 emission");
        assert_eq!(node0.event.resolved.duration, 0.5);
        assert_eq!(node1.event.resolved.duration, 0.5);
    }

    #[test]
    fn graph_swing_delays_odd_resolution_bucket() {
        let mut source = node(Timebase::Sixteenth);
        source.seed_track_mask = seed_track_mask(&[0]);
        let mut target = node(Timebase::Sixteenth);
        target.swing = GraphSwingSpec::new(75.0, 0);
        let mut runtime = GraphRuntime::new(
            1,
            "g".into(),
            vec![source, target],
            vec![GraphEdge::new(0, 1, 1.0)],
            1.0,
            0.0,
        );
        runtime.seed(0, 0.0, GraphPayload::default());

        let out = run_on_input(&mut runtime, 1.0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(out[0].sample_time, 18_000);
        assert_eq!(out[0].event.offset_beats, 0.0);
    }

    #[test]
    fn emit_swing_overrides_node_straight_timing() {
        let mut source = node(Timebase::Sixteenth);
        source.seed_track_mask = seed_track_mask(&[0]);
        let target = node(Timebase::Sixteenth);
        let mut runtime = GraphRuntime::new(
            1,
            "g".into(),
            vec![source, target],
            vec![GraphEdge::new(0, 1, 1.0)],
            1.0,
            0.0,
        );
        runtime.seed(0, 0.0, GraphPayload::default());

        let mut out = Vec::new();
        runtime.process_block(
            0.0,
            1.0,
            0,
            48_000.0,
            0,
            |eval| NodeFire {
                fired: eval.input > 0.0,
                emit: Some(EmitSpec {
                    swing: Some(GraphSwingSpec::new(75.0, 0)),
                    ..EmitSpec::default()
                }),
                ..NodeFire::default()
            },
            &mut out,
        );

        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(out[0].sample_time, 18_000);
    }

    fn always_fire_with_dampen(amount: f64) -> impl FnMut(&NodeEval) -> NodeFire {
        move |eval| NodeFire {
            fired: eval.input > 0.0,
            dampen_incoming: Some(amount),
            ..NodeFire::default()
        }
    }

    #[test]
    fn empty_graph_emits_nothing() {
        let mut runtime = GraphRuntime::new(1, "g".into(), Vec::new(), Vec::new(), 0.9, 0.0);
        assert!(runtime.is_empty());
        let out = run(&mut runtime, 4.0, 0, Vec::new());
        assert!(out.is_empty());
    }

    #[test]
    fn seeded_node_fires_after_propagation_delay() {
        // Two nodes, 1/4 grid. A propagation onto node0 (delay floored to 1 step)
        // becomes ready at the first boundary (beat 1), scatters weight 1 along
        // edge 0->1, and node1 fires at beat 1 (sample 48000). node0 has no energy of
        // its own, so it never fires.
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 0.5, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());

        let out = run(&mut runtime, 4.0, 0, vec![1.0, 1.0]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(out[0].sample_time, 48_000);
    }

    #[test]
    fn weighted_choice_distribution_selects_one_positive_outgoing_edge() {
        let nodes = vec![
            node(Timebase::Quarter),
            node(Timebase::Quarter),
            node(Timebase::Quarter),
        ];
        let mut edges = vec![GraphEdge::new(0, 1, 1.0), GraphEdge::new(0, 2, 1.0)];
        for edge in &mut edges {
            edge.distribution = EdgeDistribution::WeightedChoice;
        }
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());

        let out = run(&mut runtime, 1.0, 0, vec![1.0, 1.0, 1.0]);

        assert_eq!(out.len(), 1, "weighted choice must not broadcast");
        assert!(
            out[0].node_index == 1 || out[0].node_index == 2,
            "chosen target should be one of the weighted outgoing edges: {out:?}"
        );
    }

    #[test]
    fn broadcast_distribution_deposits_to_every_positive_outgoing_edge() {
        let nodes = vec![
            node(Timebase::Quarter),
            node(Timebase::Quarter),
            node(Timebase::Quarter),
        ];
        let edges = vec![GraphEdge::new(0, 1, 1.0), GraphEdge::new(0, 2, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());

        let out = run(&mut runtime, 1.0, 0, vec![1.0, 1.0, 1.0]);
        let nodes = out
            .iter()
            .map(|emission| emission.node_index)
            .collect::<Vec<_>>();

        assert_eq!(nodes, vec![1, 2]);
    }

    #[test]
    fn weighted_choice_uses_effective_edge_weights_deterministically() {
        let nodes = vec![
            node(Timebase::Quarter),
            node(Timebase::Quarter),
            node(Timebase::Quarter),
        ];
        let mut edges = vec![GraphEdge::new(0, 1, 0.2), GraphEdge::new(0, 2, 0.8)];
        for edge in &mut edges {
            edge.distribution = EdgeDistribution::WeightedChoice;
        }

        let mut chooses_first =
            GraphRuntime::new(3, "g".into(), nodes.clone(), edges.clone(), 1.0, 0.0);
        chooses_first.random_state = 3;
        chooses_first.push_propagation(0, 0.0, GraphPayload::default());
        let first_out = run(&mut chooses_first, 1.0, 0, vec![1.0, 0.1, 0.1]);
        assert_eq!(first_out.len(), 1);
        assert_eq!(first_out[0].node_index, 1);

        let mut chooses_second = GraphRuntime::new(0, "g".into(), nodes, edges, 1.0, 0.0);
        chooses_second.random_state = 0;
        chooses_second.push_propagation(0, 0.0, GraphPayload::default());
        let second_out = run(&mut chooses_second, 1.0, 0, vec![1.0, 0.1, 0.1]);
        assert_eq!(second_out.len(), 1);
        assert_eq!(second_out[0].node_index, 2);
    }

    #[test]
    fn weighted_choice_schedules_nothing_when_row_has_no_positive_weight() {
        let nodes = vec![
            node(Timebase::Quarter),
            node(Timebase::Quarter),
            node(Timebase::Quarter),
        ];
        let mut edges = vec![GraphEdge::new(0, 1, 0.0), GraphEdge::new(0, 2, -1.0)];
        for edge in &mut edges {
            edge.distribution = EdgeDistribution::WeightedChoice;
        }
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());

        assert_eq!(runtime.pending_count_for_node(0), Some(0));
        let out = run(&mut runtime, 1.0, 0, vec![1.0, 1.0, 1.0]);
        assert!(out.is_empty());
    }

    #[test]
    fn zero_edge_delay_inherits_source_node_delay() {
        let mut source = node(Timebase::Quarter);
        source.delay_steps = 2;
        let nodes = vec![source, node(Timebase::Quarter)];
        let edge = GraphEdge::new(0, 1, 1.0);
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, vec![edge], 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());

        let out = run(&mut runtime, 2.0, 0, vec![1.0, 1.0]);

        assert_eq!(out.len(), 1);
        assert_eq!(out[0].sample_time, 96_000);
    }

    #[test]
    fn edge_delay_overrides_source_node_delay_for_scheduled_transition() {
        let mut source = node(Timebase::Quarter);
        source.delay_steps = 1;
        let nodes = vec![source, node(Timebase::Quarter)];
        let mut edge = GraphEdge::new(0, 1, 1.0);
        edge.delay_steps = 3;
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, vec![edge], 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());

        let out = run(&mut runtime, 3.0, 0, vec![1.0, 1.0]);

        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(out[0].sample_time, 144_000);
    }

    #[test]
    fn materialized_edge_delay_defaults_and_overrides_reach_runtime_edges() {
        let manifest = GraphManifest {
            id: 1,
            name: "markov".into(),
            owner_rack: None,
            shape: ShapeSpec::Line(2),
            energy_decay: 1.0,
            reset_every_beats: 0.0,
            seed_on_reset: 0.0,
            max_poly: 0,
            max_poly_selection: NeuralMaxPolySelection::Deterministic,
            duration: GraphDurationSpec::default(),
            swing: GraphSwingSpec::default(),
            requires: Vec::new(),
            before_steps: false,
            node: NodeProto {
                name: "state".into(),
                ..NodeProto::default()
            },
            edge_sets: vec![EdgeSetSpec {
                from: "state".into(),
                to: "state".into(),
                topology: Topology::AllToAll,
                distribution: EdgeDistribution::WeightedChoice,
                gather_source: None,
                params: vec![
                    ParamSpec {
                        name: "weight".into(),
                        min: 0.0,
                        max: 1.0,
                        default: 0.5,
                        is_int: false,
                    },
                    ParamSpec {
                        name: "delay".into(),
                        min: 0.0,
                        max: 16.0,
                        default: 2.0,
                        is_int: true,
                    },
                ],
            }],
        };
        let group = edge_set_group_id(&manifest.edge_sets[0]);
        let overrides = ProjectGraphOverrides {
            sequencer_id: manifest.id,
            sequencer_name: manifest.name.clone(),
            edge_params: vec![ProjectGraphEdgeParamOverride {
                group,
                from: 0,
                to: 1,
                param: "delay".into(),
                value: 5.0,
            }],
            ..ProjectGraphOverrides::default()
        };

        let runtime = manifest.materialize_with_overrides(Some(&overrides));
        let snapshot = runtime.visualization_snapshot();
        let default_edge = snapshot
            .edges
            .iter()
            .find(|edge| edge.from == 0 && edge.to == 0)
            .expect("default edge");
        let overridden_edge = snapshot
            .edges
            .iter()
            .find(|edge| edge.from == 0 && edge.to == 1)
            .expect("overridden edge");
        assert_eq!(default_edge.delay_steps, 2);
        assert_eq!(overridden_edge.delay_steps, 5);
        assert_eq!(
            overridden_edge.distribution,
            EdgeDistribution::WeightedChoice
        );
    }

    #[test]
    fn process_block_evaluates_due_boundaries_across_audio_sized_chunks() {
        let nodes = vec![node(Timebase::Sixteenth)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, Vec::new(), 1.0, 0.0);
        let mut eval_beats = Vec::new();
        let mut out = Vec::new();
        let mut start_beats = 0.0_f64;

        while start_beats < 1.0 {
            let end_beats = (start_beats + 0.021_f64).min(1.0_f64);
            runtime.process_block(
                start_beats,
                end_beats,
                0,
                48_000.0,
                0,
                |eval| {
                    eval_beats.push(eval.beat);
                    NodeFire::default()
                },
                &mut out,
            );
            start_beats = end_beats;
        }

        assert_eq!(eval_beats, vec![0.25, 0.5, 0.75, 1.0]);
    }

    #[test]
    fn compatible_config_refresh_preserves_eval_cursor_across_audio_sized_chunks() {
        let nodes = vec![node(Timebase::Sixteenth)];
        let mut runtime =
            GraphRuntime::new_from_config(runtime_config(1, nodes.clone(), Vec::new()));
        let mut eval_beats = Vec::new();
        let mut out = Vec::new();
        let mut start_beats = 0.0_f64;

        while start_beats < 1.0 {
            let end_beats = (start_beats + 0.021_f64).min(1.0_f64);
            assert!(runtime.apply_config_preserving_state(
                runtime_config(1, nodes.clone(), Vec::new()),
                end_beats,
            ));
            runtime.process_block(
                start_beats,
                end_beats,
                0,
                48_000.0,
                0,
                |eval| {
                    eval_beats.push(eval.beat);
                    NodeFire::default()
                },
                &mut out,
            );
            start_beats = end_beats;
        }

        assert_eq!(eval_beats, vec![0.25, 0.5, 0.75, 1.0]);
    }

    #[test]
    fn self_loop_produces_stable_spiking() {
        // One node with a self-edge weight 1, threshold 1, no decay: each fire scatters
        // to itself after the 1-step delay floor, so it spikes on every quarter boundary.
        let nodes = vec![node(Timebase::Quarter)];
        let edges = vec![GraphEdge::new(0, 0, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());

        let out = run(&mut runtime, 8.0, 0, vec![1.0]);
        let samples: Vec<u64> = out.iter().map(|e| e.sample_time).collect();
        assert_eq!(
            samples,
            vec![48_000, 96_000, 144_000, 192_000, 240_000, 288_000, 336_000, 384_000]
        ); // beats 1..8
    }

    #[test]
    fn coincident_firings_order_by_node_index() {
        // Two independent self-looping nodes seeded together fire on the same boundary;
        // emissions order by node index.
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let edges = vec![GraphEdge::new(0, 0, 1.0), GraphEdge::new(1, 1, 1.0)];
        let mut runtime = GraphRuntime::new(7, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());
        runtime.push_propagation(1, 0.0, GraphPayload::default());

        let out = run(&mut runtime, 1.0, 0, vec![1.0, 1.0]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].sample_time, out[1].sample_time);
        assert_eq!(out[0].node_index, 0);
        assert_eq!(out[1].node_index, 1);
    }

    #[test]
    fn max_poly_caps_coincident_firings() {
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let edges = vec![GraphEdge::new(0, 0, 1.0), GraphEdge::new(1, 1, 1.0)];
        let mut runtime = GraphRuntime::new(7, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());
        runtime.push_propagation(1, 0.0, GraphPayload::default());

        // max_poly 1: only the lowest-index coincident firing survives this boundary.
        let out = run(&mut runtime, 1.0, 1, vec![1.0, 1.0]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 0);
    }

    #[test]
    fn max_poly_arbitrates_per_neural_group() {
        // Groups get their own max_poly budget (neural-groups spec §4.2): a group-B
        // loop can't have its slot stolen — and its energy zeroed — by group A.
        let mut n2 = node(Timebase::Quarter);
        n2.neural_group = 1;
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter), n2];
        let edges = vec![
            GraphEdge::new(0, 0, 1.0),
            GraphEdge::new(1, 1, 1.0),
            GraphEdge::new(2, 2, 1.0),
        ];
        let mut runtime = GraphRuntime::new(7, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());
        runtime.push_propagation(1, 0.0, GraphPayload::default());
        runtime.push_propagation(2, 0.0, GraphPayload::default());

        // max_poly 1: group A keeps its lowest-index firing, group B fires untouched.
        let out = run(&mut runtime, 1.0, 1, vec![1.0, 1.0, 1.0]);
        let mut fired: Vec<usize> = out.iter().map(|e| e.node_index).collect();
        fired.sort_unstable();
        assert_eq!(fired, vec![0, 2]);
    }

    /// A rule that reads its threshold from the params map like the lisp `:update`
    /// does — the seam `θ_eff` is injected through (spec §4.5).
    fn param_threshold_update() -> impl FnMut(&NodeEval) -> NodeFire {
        |eval: &NodeEval| NodeFire {
            fired: eval.energy >= eval.params.get("threshold").copied().unwrap_or(1.0),
            ..NodeFire::default()
        }
    }

    fn run_on_params(runtime: &mut GraphRuntime, end_beats: f64) -> Vec<GraphEmission> {
        let mut out = Vec::new();
        let mut update = param_threshold_update();
        runtime.process_block(0.0, end_beats, 0, 48_000.0, 0, &mut update, &mut out);
        out
    }

    fn group_cell(from: u8, to: u8) -> usize {
        from as usize * NEURAL_GROUP_MAX as usize + to as usize
    }

    #[test]
    fn group_gain_zero_unplugs_cross_group_drive_without_touching_same_group() {
        // Node 0 (group A) fires from a pushed propagation and drives node 1 (group B)
        // and node 2 (group A) over identical weight-1 edges.
        let mut n1 = node(Timebase::Quarter);
        n1.neural_group = 1;
        let nodes = vec![node(Timebase::Quarter), n1, node(Timebase::Quarter)];
        let edges = vec![GraphEdge::new(0, 1, 1.0), GraphEdge::new(0, 2, 1.0)];
        let build = |gain_a_to_b: f64| {
            let mut config = runtime_config(11, nodes.clone(), edges.clone());
            config.group_gain[group_cell(0, 1)] = gain_a_to_b;
            GraphRuntime::new_from_config(config)
        };

        // Default gain 1.0: both targets receive the full contribution and fire.
        let mut baseline = build(GROUP_GAIN_DEFAULT);
        baseline.push_propagation(0, 0.0, GraphPayload::default());
        let fired: Vec<usize> = run(&mut baseline, 3.0, 0, vec![9.0, 1.0, 1.0])
            .iter()
            .map(|e| e.node_index)
            .collect();
        assert_eq!(fired, vec![1, 2]);

        // G[A][B] = 0 unplugs the cross-group edge at deposit time; the same-group
        // edge (and the authored weights) are untouched.
        let mut unplugged = build(0.0);
        unplugged.push_propagation(0, 0.0, GraphPayload::default());
        let fired: Vec<usize> = run(&mut unplugged, 3.0, 0, vec![9.0, 1.0, 1.0])
            .iter()
            .map(|e| e.node_index)
            .collect();
        assert_eq!(fired, vec![2]);
        assert_eq!(unplugged.edges[0].weight, 1.0);
        // The blocked group-B node kept zero energy: nothing deposited, nothing fired.
        assert_eq!(unplugged.energy(1), 0.0);
    }

    #[test]
    fn group_gain_zero_redistributes_weighted_choice_to_live_edges() {
        // Under :weighted-choice, a zero-gain cross-group edge must shed its selection
        // probability instead of winning the single slot and depositing nothing: with
        // G[A][B] = 0 the choice must land on the group-A edge every time, for every
        // RNG stream.
        for seed in 0..8 {
            let mut n1 = node(Timebase::Quarter);
            n1.neural_group = 1;
            let nodes = vec![node(Timebase::Quarter), n1, node(Timebase::Quarter)];
            let mut edges = vec![GraphEdge::new(0, 1, 0.9), GraphEdge::new(0, 2, 0.1)];
            for edge in &mut edges {
                edge.distribution = EdgeDistribution::WeightedChoice;
            }
            let mut config = runtime_config(14, nodes, edges);
            config.group_gain[group_cell(0, 1)] = 0.0;
            let mut runtime = GraphRuntime::new_from_config(config);
            runtime.random_state = seed;
            runtime.push_propagation(0, 0.0, GraphPayload::default());
            let fired: Vec<usize> = run(&mut runtime, 3.0, 0, vec![9.0, 0.05, 0.05])
                .iter()
                .map(|e| e.node_index)
                .collect();
            assert_eq!(fired, vec![2], "seed {seed}: choice must skip the G=0 edge");
        }
    }

    #[test]
    fn group_gain_scales_partial_contributions() {
        // Weight 1.0 scaled by G = 0.4 deposits 0.4 — below threshold 0.5 — so the
        // cross-group hit charges the target without firing it (spec §4.6 route 1).
        let mut n1 = node(Timebase::Quarter);
        n1.neural_group = 1;
        let mut config = runtime_config(
            12,
            vec![node(Timebase::Quarter), n1],
            vec![GraphEdge::new(0, 1, 1.0)],
        );
        config.group_gain[group_cell(0, 1)] = 0.4;
        let mut runtime = GraphRuntime::new_from_config(config);
        runtime.push_propagation(0, 0.0, GraphPayload::default());
        let out = run(&mut runtime, 3.0, 0, vec![9.0, 0.5]);
        assert!(out.is_empty());
        assert!((runtime.energy(1) - 0.4).abs() < 1e-9);
    }

    #[test]
    fn group_coupling_suppression_raises_effective_threshold() {
        // Node 0 (group A) fires every beat off its self-loop; node 1 (group B) gets a
        // 0.3 cross-drive per hit that accumulates past its authored threshold of 0.5
        // by the second arrival — after A's activity trace is nonzero. H[A][B] > 0
        // turns that activity into a threshold raise on B that blocks the fire;
        // H = 0 is inert.
        let build = |coupling_a_to_b: f64| {
            let mut n0 = node(Timebase::Quarter);
            n0.threshold = 0.5;
            let mut n1 = node(Timebase::Quarter);
            n1.threshold = 0.5;
            n1.neural_group = 1;
            let mut config = runtime_config(
                13,
                vec![n0, n1],
                vec![GraphEdge::new(0, 0, 1.0), GraphEdge::new(0, 1, 0.3)],
            );
            config.node_params = vec![
                HashMap::from([("threshold".to_string(), 0.5)]),
                HashMap::from([("threshold".to_string(), 0.5)]),
            ];
            config.group_coupling[group_cell(0, 1)] = coupling_a_to_b;
            config.group_trace_decay = 1.0; // hold the trace steady for determinism
            let mut runtime = GraphRuntime::new_from_config(config);
            runtime.push_propagation(0, 0.0, GraphPayload::default());
            runtime
        };

        let mut inert = build(0.0);
        let fired: Vec<usize> = run_on_params(&mut inert, 4.0)
            .iter()
            .map(|e| e.node_index)
            .collect();
        assert!(fired.contains(&1), "H = 0 must not block group B: {fired:?}");

        let mut suppressed = build(2.0);
        let fired: Vec<usize> = run_on_params(&mut suppressed, 4.0)
            .iter()
            .map(|e| e.node_index)
            .collect();
        assert!(
            fired.iter().all(|&idx| idx == 0),
            "suppressed group B must not fire: {fired:?}"
        );
        // The suppressed node kept integrating its cross-drive sub-threshold
        // (route-1 rebound charge), rather than being erased.
        assert!(suppressed.energy(1) > 0.0);
    }

    #[test]
    fn group_coupling_scale_zero_neutralizes_the_h_matrix() {
        // Same patch as the suppression test with H[A][B] = 2 (blocks B), but
        // the global scale at 0 must make the layer inert again, while the
        // default scale of 1 keeps the block.
        let build = |scale: f64| {
            let mut n0 = node(Timebase::Quarter);
            n0.threshold = 0.5;
            let mut n1 = node(Timebase::Quarter);
            n1.threshold = 0.5;
            n1.neural_group = 1;
            let mut config = runtime_config(
                14,
                vec![n0, n1],
                vec![GraphEdge::new(0, 0, 1.0), GraphEdge::new(0, 1, 0.3)],
            );
            config.node_params = vec![
                HashMap::from([("threshold".to_string(), 0.5)]),
                HashMap::from([("threshold".to_string(), 0.5)]),
            ];
            config.group_coupling[group_cell(0, 1)] = 2.0;
            config.group_trace_decay = 1.0;
            config.group_coupling_scale = scale;
            let mut runtime = GraphRuntime::new_from_config(config);
            runtime.push_propagation(0, 0.0, GraphPayload::default());
            runtime
        };

        let mut off = build(0.0);
        let fired: Vec<usize> = run_on_params(&mut off, 4.0)
            .iter()
            .map(|e| e.node_index)
            .collect();
        assert!(fired.contains(&1), "scale 0 must neutralize H: {fired:?}");

        let mut full = build(GROUP_COUPLING_SCALE_DEFAULT);
        let fired: Vec<usize> = run_on_params(&mut full, 4.0)
            .iter()
            .map(|e| e.node_index)
            .collect();
        assert!(
            fired.iter().all(|&idx| idx == 0),
            "scale 1 keeps the suppression: {fired:?}"
        );
    }

    #[test]
    fn group_excite_floor_keeps_excited_nodes_from_firing_on_zero_energy() {
        // Node 0 (group A) fires every beat off its self-loop and is the only
        // source of group activity. Node 1 (group B) has NO incoming edge, so its
        // energy stays at zero; H[A][B] = -2 excites B hard. With the floor at 0
        // (spec's original lever) B fires on nothing; with the default floor it
        // cannot, because θ_eff never drops below a quarter of its authored 0.5.
        let build = |floor: f64| {
            let mut n0 = node(Timebase::Quarter);
            n0.threshold = 0.5;
            let mut n1 = node(Timebase::Quarter);
            n1.threshold = 0.5;
            n1.neural_group = 1;
            let mut config =
                runtime_config(15, vec![n0, n1], vec![GraphEdge::new(0, 0, 1.0)]);
            config.node_params = vec![
                HashMap::from([("threshold".to_string(), 0.5)]),
                HashMap::from([("threshold".to_string(), 0.5)]),
            ];
            config.group_coupling[group_cell(0, 1)] = -2.0;
            config.group_trace_decay = 1.0;
            config.group_excite_floor = floor;
            let mut runtime = GraphRuntime::new_from_config(config);
            runtime.push_propagation(0, 0.0, GraphPayload::default());
            runtime
        };

        let mut lever = build(0.0);
        let fired: Vec<usize> = run_on_params(&mut lever, 4.0)
            .iter()
            .map(|e| e.node_index)
            .collect();
        assert!(fired.contains(&1), "floor 0 keeps the wake-up lever: {fired:?}");

        let mut floored = build(GROUP_EXCITE_FLOOR_DEFAULT);
        let fired: Vec<usize> = run_on_params(&mut floored, 4.0)
            .iter()
            .map(|e| e.node_index)
            .collect();
        assert!(
            fired.iter().all(|&idx| idx == 0),
            "an undriven excited node must not fire: {fired:?}"
        );
        assert!(floored.effective_threshold(1) >= 0.5 * GROUP_EXCITE_FLOOR_DEFAULT - 1e-9);
    }

    #[test]
    fn group_activity_trace_normalizes_by_member_count_and_decays() {
        // Two group-B members firing once each in the same boundary add 0.5 apiece
        // (member-count normalization, spec §4.4), driven through reset seeding.
        let mut n0 = node(Timebase::Quarter);
        n0.neural_group = 1;
        n0.seed_on_reset = 2.0;
        n0.trigger_on_reset = true;
        let mut n1 = node(Timebase::Quarter);
        n1.neural_group = 1;
        n1.seed_on_reset = 2.0;
        n1.trigger_on_reset = true;
        let mut config = runtime_config(15, vec![n0, n1], Vec::new());
        config.group_trace_decay = 0.5;
        let mut runtime = GraphRuntime::new_from_config(config);
        let out = run(&mut runtime, 1.0, 0, vec![1.0, 1.0]);
        assert_eq!(out.len(), 2);
        // Two accepted fires in a 2-member group: 2 × (1/2) = 1.0, then one decay
        // tick per elapsed quarter-note beat at 0.5/beat.
        assert!((runtime.group_activity(1) - 0.5).abs() < 1e-9);
        assert_eq!(runtime.group_activity(0), 0.0);

        // Reset clears the trace with the rest of the runtime state (spec §5).
        runtime.reset(4.0);
        assert_eq!(runtime.group_activity(1), 0.0);
    }

    #[test]
    fn out_of_range_group_and_short_matrices_clamp_instead_of_panicking() {
        // Every authoring path clamps `:group` to NEURAL_GROUP_MAX - 1, but a runtime
        // built straight from a hand-made node field (or a config carrying a short
        // matrix vec) must still index the fixed-width group matrices safely.
        let mut n0 = node(Timebase::Quarter);
        n0.neural_group = 200;
        let mut n1 = node(Timebase::Quarter);
        n1.neural_group = NEURAL_GROUP_MAX - 1;
        let mut config = runtime_config(
            18,
            vec![n0, n1],
            vec![GraphEdge::new(0, 1, 1.0), GraphEdge::new(1, 0, 1.0)],
        );
        // Truncated matrices (e.g. an older config shape) refill to the dense width.
        config.group_gain.truncate(3);
        config.group_coupling.clear();
        let mut runtime = GraphRuntime::new_from_config(config);
        assert_eq!(runtime.group_gain.len(), NEURAL_GROUP_CELLS);
        assert_eq!(runtime.group_coupling.len(), NEURAL_GROUP_CELLS);

        // The out-of-range group folds onto the last slot, so both nodes read the same
        // group and the whole boundary path runs without an out-of-bounds index.
        let last = NEURAL_GROUP_MAX - 1;
        runtime.push_propagation(0, 0.0, GraphPayload::default());
        let out = run(&mut runtime, 3.0, 0, vec![1.0, 1.0]);
        assert!(!out.is_empty());
        assert!(runtime.group_activity(last) > 0.0);
        assert!(runtime.group_activity(last) <= GROUP_ACTIVITY_MAX);
        // Nothing lands in group A: the out-of-range node folded onto `last` rather
        // than wrapping to some other slot.
        assert_eq!(runtime.group_activity(0), 0.0);
    }

    #[test]
    fn visualization_snapshot_carries_group_activity_and_suppression() {
        // A firing group-B pair with H[B][A] > 0 leaves nonzero activity and a
        // nonzero suppression on group A; the viz snapshot must expose both.
        let mut n0 = node(Timebase::Quarter);
        n0.neural_group = 1;
        n0.seed_on_reset = 2.0;
        n0.trigger_on_reset = true;
        let mut n1 = node(Timebase::Quarter);
        n1.neural_group = 1;
        n1.seed_on_reset = 2.0;
        n1.trigger_on_reset = true;
        let mut config = runtime_config(17, vec![n0, n1], Vec::new());
        config.group_trace_decay = 1.0;
        config.group_coupling[group_cell(1, 0)] = 0.8;
        let mut runtime = GraphRuntime::new_from_config(config);
        let out = run(&mut runtime, 2.0, 0, vec![1.0, 1.0]);
        assert_eq!(out.len(), 2);

        let snapshot = runtime.visualization_snapshot();
        assert_eq!(snapshot.group_activity.len(), NEURAL_GROUP_MAX as usize);
        assert_eq!(snapshot.group_suppression.len(), NEURAL_GROUP_MAX as usize);
        assert!((snapshot.group_activity[1] - 1.0).abs() < 1e-9);
        // Suppression snapshot refreshed at the boundary after the fires:
        // H[B][A] * activity[B] = 0.8 * 1.0.
        assert!((snapshot.group_suppression[0] - 0.8).abs() < 1e-9);
        assert_eq!(snapshot.group_suppression[1], 0.0);
    }

    #[test]
    fn group_matrix_overrides_resolve_clamp_and_serialize() {
        let manifest = GraphManifest {
            id: 22,
            name: "matrices".into(),
            owner_rack: None,
            shape: ShapeSpec::Line(2),
            energy_decay: 1.0,
            reset_every_beats: 0.0,
            seed_on_reset: 0.0,
            max_poly: 0,
            max_poly_selection: NeuralMaxPolySelection::Deterministic,
            duration: GraphDurationSpec::default(),
            swing: GraphSwingSpec::default(),
            requires: Vec::new(),
            before_steps: false,
            node: NodeProto {
                name: "nrn".into(),
                ..NodeProto::default()
            },
            edge_sets: vec![],
        };
        let mut gain = vec![GROUP_GAIN_DEFAULT; NEURAL_GROUP_CELLS];
        gain[group_cell(0, 1)] = 0.25;
        gain[group_cell(1, 0)] = 99.0; // out of range: clamps to GROUP_GAIN_MAX
        let mut coupling = vec![GROUP_COUPLING_DEFAULT; NEURAL_GROUP_CELLS];
        coupling[group_cell(0, 1)] = 1.5;
        coupling[group_cell(1, 1)] = -99.0; // clamps to GROUP_COUPLING_MIN
        let overrides = ProjectGraphOverrides {
            sequencer_id: manifest.id,
            sequencer_name: manifest.name.clone(),
            group_gain: Some(gain),
            group_coupling: Some(coupling),
            group_trace_decay: Some(0.75),
            ..ProjectGraphOverrides::default()
        };

        // Serde round-trip: matrices survive, and legacy payloads (no fields) load inert.
        let json = serde_json::to_string(&overrides).expect("serialize overrides");
        let restored: ProjectGraphOverrides =
            serde_json::from_str(&json).expect("deserialize overrides");
        assert_eq!(restored, overrides);
        let legacy: ProjectGraphOverrides =
            serde_json::from_str(r#"{"sequencer_id":22,"sequencer_name":"matrices"}"#)
                .expect("legacy payload");
        assert_eq!(legacy.group_gain, None);
        assert_eq!(legacy.group_coupling, None);
        assert_eq!(legacy.group_trace_decay, None);

        let config = manifest.runtime_config_with_overrides(Some(&overrides));
        assert_eq!(config.group_gain[group_cell(0, 1)], 0.25);
        assert_eq!(config.group_gain[group_cell(1, 0)], GROUP_GAIN_MAX);
        assert_eq!(config.group_gain[group_cell(0, 0)], GROUP_GAIN_DEFAULT);
        assert_eq!(config.group_coupling[group_cell(0, 1)], 1.5);
        assert_eq!(config.group_coupling[group_cell(1, 1)], GROUP_COUPLING_MIN);
        assert_eq!(config.group_trace_decay, 0.75);

        // No-override resolution stays inert.
        let inert = manifest.runtime_config_with_overrides(None);
        assert!(inert.group_gain.iter().all(|&g| g == GROUP_GAIN_DEFAULT));
        assert!(inert
            .group_coupling
            .iter()
            .all(|&h| h == GROUP_COUPLING_DEFAULT));
        assert_eq!(inert.group_trace_decay, GROUP_TRACE_DECAY_DEFAULT);
    }

    #[test]
    fn group_matrices_apply_live_without_resetting_energy() {
        // The matrices ride apply_config_preserving_state so a live matrix edit does
        // not rebuild the runtime or drop energy (spec §5 live update).
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime =
            GraphRuntime::new_from_config(runtime_config(16, nodes.clone(), edges.clone()));
        runtime.energy[1] = 0.5;
        let mut next = runtime_config(16, nodes, edges);
        next.group_gain[group_cell(0, 1)] = 0.0;
        next.group_coupling[group_cell(0, 1)] = 1.0;
        assert!(runtime.apply_config_preserving_state(next, 0.0));
        assert_eq!(runtime.energy(1), 0.5);
        assert_eq!(runtime.group_gain[group_cell(0, 1)], 0.0);
        assert_eq!(runtime.group_coupling[group_cell(0, 1)], 1.0);
    }

    #[test]
    fn seed_mask_routes_seed_to_subscribed_node() {
        let mut n0 = node(Timebase::Quarter);
        n0.seed_track_mask = seed_track_mask(&[3]);
        let nodes = vec![n0, node(Timebase::Quarter)];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 0.5, 0.0);

        runtime.seed(3, 0.0, GraphPayload::default()); // node0 subscribes to track 3
        runtime.seed(5, 0.0, GraphPayload::default()); // nobody subscribes to track 5

        let out = run(&mut runtime, 4.0, 0, vec![1.0, 1.0]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(out[0].sample_time, 48_000);
    }

    /// docs/rack-pad-variants-spec.md §7: a node routed to a pad variant
    /// names it on every hit (a `step-param:variant` per-hit param, applied
    /// after the landing step's params); a plain route names none.
    #[test]
    fn a_node_routed_to_a_pad_variant_names_it_on_every_hit() {
        let mut n0 = node(Timebase::Quarter);
        n0.route = Some(2);
        n0.route_variant = 3;
        n0.seed_on_reset = 2.0;
        let mut n1 = node(Timebase::Quarter);
        n1.route = Some(2);
        let nodes = vec![n0, n1];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 4.0);
        let out = run(&mut runtime, 4.0, 0, vec![1.0, 1.0]);
        let variant_of = |index: usize| {
            out.iter()
                .find(|emission| emission.node_index == index)
                .map(|emission| emission.event.named_params.clone())
                .expect("the node fired")
        };
        assert_eq!(
            variant_of(0),
            vec![(
                crate::process::ParamRef::Step {
                    param: crate::sequencer::StepParam::Variant
                },
                3.0
            )]
        );
        assert!(variant_of(1).is_empty(), "a plain route names no variant");
    }

    #[test]
    fn reset_every_reseeds_energy() {
        // node seeded with energy 2 (>= threshold 1) fires at the first eval after each
        // re-seed, then has no input until the next reset. reset_interval = 4 beats.
        let mut n0 = node(Timebase::Quarter);
        n0.seed_on_reset = 2.0;
        let nodes = vec![n0];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, Vec::new(), 1.0, 4.0);
        let out = run(&mut runtime, 8.0, 0, vec![1.0]);
        // Construction-seed fires at beat 1; reset at beat 4 re-seeds, fires at beat 5.
        let samples: Vec<u64> = out.iter().map(|e| e.sample_time).collect();
        assert_eq!(samples, vec![48_000, 240_000]);
        assert!(out.iter().all(|e| e.node_index == 0));
    }

    #[test]
    fn per_node_reset_seed_emits_track_hit_consumes_energy_and_propagates() {
        let mut n0 = node(Timebase::Quarter);
        n0.route = Some(2);
        n0.seed_on_reset = 1.0;
        n0.trigger_on_reset = true;
        let mut n1 = node(Timebase::Quarter);
        n1.route = Some(3);
        let nodes = vec![n0, n1];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 4.0);

        let out = run(&mut runtime, 5.0, 0, vec![1.0, 1.0]);
        let observed = out
            .iter()
            .map(|emission| {
                (
                    emission.sample_time,
                    emission.node_index,
                    emission.event.track,
                    emission.event.resolved.velocity,
                )
            })
            .collect::<Vec<_>>();

        assert_eq!(
            observed,
            vec![
                (0, 0, Some(2), 1.0),
                (48_000, 1, Some(3), 1.0),
                (192_000, 0, Some(2), 1.0),
                (240_000, 1, Some(3), 1.0),
            ]
        );
    }

    #[test]
    fn reset_every_preserves_external_seed_at_reset_boundary() {
        let mut n0 = node(Timebase::Sixteenth);
        n0.seed_track_mask = seed_track_mask(&[0]);
        let mut n1 = node(Timebase::Sixteenth);
        n1.route = Some(1);
        let nodes = vec![n0, n1];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 1.0);

        runtime.seed(0, 1.0, GraphPayload::default());

        let out = run(&mut runtime, 1.25, 0, vec![1.0, 1.0]);
        let observed = out
            .iter()
            .map(|emission| {
                (
                    emission.sample_time,
                    emission.node_index,
                    emission.event.track,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(observed, vec![(60_000, 1, Some(1))]);
    }

    #[test]
    fn config_applied_at_a_block_start_governs_a_reset_on_that_beat() {
        // A song row or scene launch reconciles the graph at its chunk start.
        // A periodic reset landing on that same beat must reseed from the new
        // config, as starting the transport on it would, not the old one.
        let config = |hot: bool| {
            let mut n0 = node(Timebase::Quarter);
            n0.route = Some(2);
            n0.seed_on_reset = if hot { 1.0 } else { 0.0 };
            n0.trigger_on_reset = hot;
            GraphRuntimeConfig::new(
                1,
                "g".into(),
                vec![n0],
                Vec::new(),
                1.0,
                4.0,
                0,
                NeuralMaxPolySelection::Deterministic,
                GraphDurationSpec::default(),
                GraphSwingSpec::default(),
                Vec::new(),
            )
        };
        let mut runtime = GraphRuntime::new_from_config(config(false));
        let mut update = threshold_update(vec![1.0]);
        let mut out = Vec::new();
        runtime.process_block(0.0, 4.0, 0, 48_000.0, 0, &mut update, &mut out);
        assert!(out.is_empty());

        assert!(runtime.apply_config_preserving_state(config(true), 4.0));
        runtime.process_block(4.0, 5.0, 192_000, 48_000.0, 0, &mut update, &mut out);
        let observed = out
            .iter()
            .map(|emission| (emission.sample_time, emission.node_index))
            .collect::<Vec<_>>();
        assert_eq!(observed, vec![(192_000, 0)]);
    }

    #[test]
    fn transport_stop_drops_seeds_still_in_flight() {
        // A seed the lookahead queued just before Stop (delay still counting
        // down) belongs to the abandoned run: the next Play must not replay it
        // on top of its own seeds when it passes the old beat.
        let mut n0 = node(Timebase::Quarter);
        n0.seed_track_mask = seed_track_mask(&[0]);
        n0.delay_steps = 2;
        let mut n1 = node(Timebase::Quarter);
        n1.route = Some(1);
        let nodes = vec![n0, n1];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);

        runtime.seed(0, 3.0, GraphPayload::default());
        assert!(run(&mut runtime, 3.0, 0, vec![1.0, 1.0]).is_empty());

        // The scheduler's stopped branch: one transport reset on the
        // playing->stopped edge, then a plain rewind on every parked poll.
        runtime.reset_transport(0.0);
        runtime.rewind(0.0);

        let replay = run(&mut runtime, 8.0, 0, vec![1.0, 1.0]);
        assert!(replay.is_empty(), "stale seed replayed after stop: {replay:?}");
    }

    #[test]
    fn manifest_materializes_all_to_all_and_spikes() {
        // A 1-node line, self all-to-all weight 1: materialized graph self-loops and
        // spikes every quarter once seeded — proving manifest -> runtime -> emit.
        let manifest = GraphManifest {
            id: 42,
            name: "neural".into(),
            owner_rack: None,
            shape: ShapeSpec::Line(1),
            energy_decay: 1.0,
            reset_every_beats: 0.0,
            seed_on_reset: 0.0,
            max_poly: 0,
            max_poly_selection: NeuralMaxPolySelection::Deterministic,
            duration: GraphDurationSpec::default(),
            swing: GraphSwingSpec::default(),
            requires: Vec::new(),
            before_steps: false,
            node: NodeProto {
                name: "n".into(),
                resolution: Timebase::Quarter,
                ..NodeProto::default()
            },
            edge_sets: vec![EdgeSetSpec {
                from: "n".into(),
                to: "n".into(),
                topology: Topology::AllToAll,
                distribution: EdgeDistribution::BroadcastWeighted,
                gather_source: None,
                params: vec![ParamSpec {
                    name: "weight".into(),
                    min: -1.0,
                    max: 1.0,
                    default: 1.0,
                    is_int: false,
                }],
            }],
        };
        let mut runtime = manifest.materialize();
        assert_eq!(runtime.num_nodes(), 1);
        runtime.push_propagation(0, 0.0, GraphPayload::default());
        let out = run(&mut runtime, 4.0, 0, vec![1.0]);
        let samples: Vec<u64> = out.iter().map(|e| e.sample_time).collect();
        assert_eq!(samples, vec![48_000, 96_000, 144_000, 192_000]);
    }

    #[test]
    fn seed_payload_repitches_on_each_hop() {
        // Chain 0->1->2 (weight 1), each node transposes +5. A payload (note 10) seeded
        // into node0 scatters down the chain; each firing re-emits the incoming note
        // plus its own transpose, so notes accumulate: node1 -> 15, node2 -> 20.
        let mut n = node(Timebase::Quarter);
        n.transpose = 5.0;
        let nodes = vec![n.clone(), n.clone(), n];
        let edges = vec![GraphEdge::new(0, 1, 1.0), GraphEdge::new(1, 2, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.push_propagation(
            0,
            0.0,
            GraphPayload {
                note: 10.0,
                velocity: 1.0,
                duration_beats: 0.25,
                ..GraphPayload::default()
            },
        );

        let out = run(&mut runtime, 4.0, 0, vec![1.0, 1.0, 1.0]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(out[0].sample_time, 48_000);
        assert_eq!(out[0].event.resolved.transpose, 15.0);
        assert_eq!(out[1].node_index, 2);
        assert_eq!(out[1].sample_time, 96_000);
        assert_eq!(out[1].event.resolved.transpose, 20.0);
    }

    #[test]
    fn seed_via_mask_carries_payload_downstream() {
        // node0 subscribes to track 2; edge 0->1 (weight 1); node1 transposes +7.
        // A seed on track 2 (note 3, vel 0.5) scatters from node0 to node1, which fires
        // emitting note 3+7=10 carrying the seed velocity.
        let mut n0 = node(Timebase::Quarter);
        n0.seed_track_mask = seed_track_mask(&[2]);
        let mut n1 = node(Timebase::Quarter);
        n1.transpose = 7.0;
        let nodes = vec![n0, n1];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.seed(
            2,
            0.0,
            GraphPayload {
                note: 3.0,
                velocity: 0.5,
                duration_beats: 0.25,
                ..GraphPayload::default()
            },
        );

        let out = run(&mut runtime, 4.0, 0, vec![1.0, 1.0]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(out[0].event.resolved.transpose, 10.0);
        assert_eq!(out[0].event.resolved.velocity, 0.5);
    }

    #[test]
    fn accepted_reset_state_firing_clears_graph_state_after_boundary_emission() {
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let mut runtime = GraphRuntime::new(
            1,
            "g".into(),
            nodes,
            vec![GraphEdge::new(0, 1, 1.0), GraphEdge::new(1, 0, 1.0)],
            1.0,
            0.0,
        );
        runtime.energy[0] = 3.0;
        runtime.edges[0].dampening = 0.75;
        runtime.nodes[0].seed_track_mask = seed_track_mask(&[9]);
        assert_eq!(runtime.seed(9, 2.0, GraphPayload::default()), 1);
        runtime.push_propagation(
            0,
            0.0,
            GraphPayload {
                note: 5.0,
                velocity: 0.5,
                duration_beats: 0.25,
                ..GraphPayload::default()
            },
        );

        let mut out = Vec::new();
        runtime.process_block(
            0.0,
            1.0,
            0,
            48_000.0,
            0,
            |eval| NodeFire {
                fired: eval.node_index == 1 && eval.input > 0.0,
                reset_graph_state: eval.node_index == 1,
                ..NodeFire::default()
            },
            &mut out,
        );

        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(out[0].event.resolved.transpose, 5.0);
        assert_eq!(out[0].event.resolved.velocity, 0.5);
        assert_eq!(runtime.energy, vec![0.0, 0.0]);
        assert_eq!(
            runtime.pending_count_for_node(0),
            Some(0),
            "unrelated pending state should be cleared"
        );
        assert_eq!(
            runtime.pending_count_for_node(1),
            Some(1),
            "the reset firing's outgoing propagation should survive the reset"
        );
        assert_eq!(runtime.edge_dampening(0), Some(0.0));
        assert_eq!(runtime.trigger_activity, vec![0.0, 1.0]);

        let mut propagated_after_reset = Vec::new();
        runtime.process_block(
            1.0,
            2.0,
            48_000,
            48_000.0,
            0,
            |eval| NodeFire {
                fired: eval.node_index == 0 && eval.input > 0.0,
                ..NodeFire::default()
            },
            &mut propagated_after_reset,
        );
        assert_eq!(propagated_after_reset.len(), 1);
        assert_eq!(propagated_after_reset[0].node_index, 0);
        assert_eq!(propagated_after_reset[0].event.resolved.transpose, 5.0);
        assert_eq!(propagated_after_reset[0].event.resolved.velocity, 0.5);
    }

    #[test]
    fn accepted_firing_sets_trigger_activity_and_event_payload() {
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(7, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.push_propagation(
            0,
            0.0,
            GraphPayload {
                note: 5.0,
                velocity: 0.7,
                duration_beats: 0.25,
                ..GraphPayload::default()
            },
        );

        let mut out = Vec::new();
        runtime.process_block(
            0.0,
            1.0,
            0,
            48_000.0,
            0,
            |eval| NodeFire {
                fired: eval.node_index == 1 && eval.input > 0.0,
                emit: Some(EmitSpec {
                    note: Some(12.0),
                    velocity: Some(0.42),
                    duration: None,
                    swing: None,
                    ..EmitSpec::default()
                }),
                ..NodeFire::default()
            },
            &mut out,
        );

        let snapshot = runtime.visualization_snapshot();
        assert_eq!(snapshot.trigger_activity, vec![0.0, 1.0]);
        let event = snapshot.node_events[1].expect("node 1 event telemetry");
        assert_eq!(event.node_index, 1);
        assert_eq!(event.track, None);
        assert_eq!(event.sample_time, 48_000);
        assert_eq!(event.beat, 1.0);
        assert_eq!(event.transpose, 12.0);
        assert_eq!(event.velocity, 0.42);
        assert_eq!(snapshot.event_history, vec![event]);
    }

    #[test]
    fn trigger_activity_and_event_payload_expire_and_reset() {
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());
        let mut out = Vec::new();
        runtime.process_block(
            0.0,
            1.0,
            0,
            48_000.0,
            0,
            always_fire_with_dampen(0.0),
            &mut out,
        );
        let fired = runtime.visualization_snapshot();
        assert_eq!(fired.trigger_activity[1], 1.0);
        // The stamps move with their streams only, and are never another
        // runtime's.
        let fresh = GraphRuntime::new(
            1,
            "g".into(),
            vec![node(Timebase::Quarter)],
            vec![],
            1.0,
            0.0,
        );
        assert_ne!(
            fresh.visualization_snapshot().history_stamp,
            fired.history_stamp
        );
        assert_eq!(
            runtime.visualization_snapshot().history_stamp,
            fired.history_stamp
        );

        runtime.process_block(
            1.0,
            1.26,
            48_000,
            48_000.0,
            0,
            |_eval| NodeFire::default(),
            &mut out,
        );
        let expired = runtime.visualization_snapshot();
        assert_eq!(expired.trigger_activity[1], 0.0);
        assert!(expired.node_events[1].is_none());
        assert_eq!(expired.event_history.len(), 1);
        assert_ne!(
            expired.node_events_stamp, fired.node_events_stamp,
            "a node event expired"
        );
        assert_eq!(expired.history_stamp, fired.history_stamp, "no event fired");
        runtime.process_block(
            1.26,
            1.26,
            60_480,
            48_000.0,
            0,
            |_eval| NodeFire::default(),
            &mut out,
        );
        let idle = runtime.visualization_snapshot();
        assert_eq!(
            (idle.history_stamp, idle.node_events_stamp),
            (expired.history_stamp, expired.node_events_stamp),
            "nothing fired or expired"
        );

        runtime.push_propagation(0, 1.26, GraphPayload::default());
        runtime.process_block(
            1.26,
            2.0,
            60_480,
            48_000.0,
            0,
            always_fire_with_dampen(0.0),
            &mut out,
        );
        assert_eq!(runtime.visualization_snapshot().trigger_activity[1], 1.0);
        let refired = runtime.visualization_snapshot().history_stamp;
        assert_ne!(refired, expired.history_stamp);
        runtime.reset(2.0);
        let reset = runtime.visualization_snapshot();
        assert_eq!(reset.trigger_activity[1], 0.0);
        assert!(reset.node_events[1].is_none());
        assert!(reset.event_history.is_empty());
        assert_ne!(reset.history_stamp, refired);
    }

    #[test]
    fn node_sounding_records_gate_windows_that_survive_resets() {
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        let mut out = Vec::new();
        let payload = GraphPayload { note: -3.0, velocity: 1.0, duration_beats: 0.5, ..GraphPayload::default() };
        runtime.push_propagation(0, 0.0, payload);
        runtime.process_block(0.0, 1.0, 0, 48_000.0, 0, always_fire_with_dampen(0.0), &mut out);
        let emission = out.iter().find(|e| e.node_index == 1).expect("node 1 fires");
        let fired = emission.sample_time;
        let gate = (emission.event.resolved.duration as f64 * 48_000.0).round() as u64;

        runtime.reset(1.0);
        let snapshot = runtime.visualization_snapshot();
        let sounding = &snapshot.node_sounding[1];
        assert_eq!(sounding.len(), 1, "a reset must not cut notes already scheduled");
        assert_eq!(sounding[0].note, emission.event.resolved.transpose);
        assert_eq!(sounding[0].velocity, emission.event.resolved.velocity);
        assert_eq!((sounding[0].start_sample, sounding[0].end_sample), (fired, fired + gate));
        assert!(sounding[0].is_sounding_at(fired));
        assert!(!sounding[0].is_sounding_at(fired + gate));
    }

    #[test]
    fn node_sounding_is_bounded_per_node() {
        let mut long = node(Timebase::Quarter);
        long.duration = GraphDurationSpec::Beats { value: 1_000.0 };
        let nodes = vec![node(Timebase::Quarter), long];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        let mut out = Vec::new();
        // Long gates so nothing ages out: only the cap bounds the list.
        let payload = GraphPayload::default();
        for idx in 0..(NODE_SOUNDING_CAP + 4) {
            let start = idx as f64;
            runtime.push_propagation(0, start, payload);
            runtime.process_block(start, start + 1.0, idx as u64 * 48_000, 48_000.0, 0,
                always_fire_with_dampen(0.0), &mut out);
        }
        let snapshot = runtime.visualization_snapshot();
        assert_eq!(snapshot.node_sounding[1].len(), NODE_SOUNDING_CAP);
    }

    #[test]
    fn node_lock_values_records_multi_target_holds_and_supersedes_at_next_fire() {
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        let mut out = Vec::new();
        let param_a = crate::process::ParamRef::Instrument {
            param: "a_ratio".to_string(),
        };
        let param_b = crate::process::ParamRef::Instrument {
            param: "harmonics".to_string(),
        };

        // Fire 1: propagation from node 0 at beat 0 arrives at node 1 at beat 1
        // (sample 48,000) with hold = 2 beats (96,000 samples -> [48k, 144k)).
        let payload = GraphPayload { velocity: 0.8, ..GraphPayload::default() };
        runtime.push_propagation(0, 0.0, payload);
        runtime.process_block(
            0.0,
            1.5,
            0,
            48_000.0,
            0,
            |eval: &NodeEval| {
                if eval.node_index == 1 && eval.input > 0.0 {
                    NodeFire {
                        fired: true,
                        emit: Some(EmitSpec {
                            lock: true,
                            duration: Some(GraphDurationSpec::Beats { value: 2.0 }),
                            velocity: Some(0.8),
                            lock_targets: vec![
                                (0, param_a.clone(), 2.5),
                                (1, param_b.clone(), -1.25),
                            ],
                            ..EmitSpec::default()
                        }),
                        ..NodeFire::default()
                    }
                } else {
                    NodeFire::default()
                }
            },
            &mut out,
        );

        // Fire 2: propagation from node 0 at beat 1 arrives at node 1 at beat 2
        // (sample 96,000), overlapping Fire 1's hold ([96k, 192k)).
        runtime.push_propagation(0, 1.0, payload);
        runtime.process_block(
            1.5,
            2.5,
            72_000,
            48_000.0,
            0,
            |eval: &NodeEval| {
                if eval.node_index == 1 && eval.input > 0.0 {
                    NodeFire {
                        fired: true,
                        emit: Some(EmitSpec {
                            lock: true,
                            duration: Some(GraphDurationSpec::Beats { value: 2.0 }),
                            velocity: Some(0.5),
                            lock_targets: vec![
                                (0, param_a.clone(), 8.0),
                                (1, param_b.clone(), 3.75),
                            ],
                            ..EmitSpec::default()
                        }),
                        ..NodeFire::default()
                    }
                } else {
                    NodeFire::default()
                }
            },
            &mut out,
        );

        runtime.reset(3.0);
        let snapshot = runtime.visualization_snapshot();
        assert!(
            snapshot.node_sounding[1].is_empty(),
            "lock-only emissions must not pollute node_sounding"
        );
        let at_72k: Vec<(f32, f32)> = snapshot.node_lock_values[1]
            .iter()
            .filter(|e| e.is_active_at(72_000))
            .map(|e| (e.value, e.level))
            .collect();
        assert_eq!(at_72k, vec![(2.5, 0.8), (-1.25, 0.8)]);

        let at_108k: Vec<(f32, f32)> = snapshot.node_lock_values[1]
            .iter()
            .filter(|e| e.is_active_at(108_000))
            .map(|e| (e.value, e.level))
            .collect();
        assert_eq!(
            at_108k,
            vec![(8.0, 0.5), (3.75, 0.5)],
            "second fire must supersede first hold cleanly at sample 96,000"
        );

        let after_end: Vec<_> = snapshot.node_lock_values[1]
            .iter()
            .filter(|e| e.is_active_at(192_000))
            .collect();
        assert!(after_end.is_empty());
    }

    #[test]
    fn event_history_is_bounded() {
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        let mut out = Vec::new();

        for idx in 0..(GRAPH_EVENT_HISTORY_CAP + 3) {
            let start = idx as f64;
            let end = start + 1.0;
            runtime.push_propagation(0, start, GraphPayload::default());
            runtime.process_block(
                start,
                end,
                (idx as u64) * 48_000,
                48_000.0,
                0,
                always_fire_with_dampen(0.0),
                &mut out,
            );
        }

        let snapshot = runtime.visualization_snapshot();
        assert_eq!(snapshot.event_history.len(), GRAPH_EVENT_HISTORY_CAP);
        assert_eq!(snapshot.event_history[0].beat, 4.0);

        let fresh = GraphRuntime::new(
            1,
            "g".into(),
            vec![node(Timebase::Quarter), node(Timebase::Quarter)],
            vec![GraphEdge::new(0, 1, 1.0)],
            1.0,
            0.0,
        );
        assert!(fresh.visualization_snapshot().event_history.is_empty());
    }

    #[test]
    fn dampen_incoming_mutates_only_triggered_edges() {
        let nodes = vec![
            node(Timebase::Quarter),
            node(Timebase::Quarter),
            node(Timebase::Quarter),
        ];
        let edges = vec![GraphEdge::new(0, 2, 1.0), GraphEdge::new(1, 2, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());

        let mut out = Vec::new();
        let mut update = always_fire_with_dampen(0.5);
        runtime.process_block(0.0, 1.0, 0, 48_000.0, 0, &mut update, &mut out);

        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 2);
        assert_eq!(runtime.edges[0].dampening, 0.5);
        assert_eq!(runtime.visualization_snapshot().edges[0].dampening, 0.5);
        assert_eq!(
            runtime.edges[1].dampening, 0.0,
            "untriggered incoming edge must not be dampened"
        );
    }

    #[test]
    fn dampening_subtracts_from_weight_on_next_gather() {
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let edges = vec![GraphEdge::new(0, 1, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());

        let mut out = Vec::new();
        let mut update = always_fire_with_dampen(0.5);
        runtime.process_block(0.0, 1.0, 0, 48_000.0, 0, &mut update, &mut out);
        assert_eq!(runtime.edges[0].dampening, 0.5);

        runtime.push_propagation(0, 1.0, GraphPayload::default());
        let mut observed_inputs = Vec::new();
        runtime.process_block(
            1.0,
            2.0,
            48_000,
            48_000.0,
            0,
            |eval| {
                if eval.node_index == 1 {
                    observed_inputs.push(eval.input);
                }
                NodeFire::default()
            },
            &mut out,
        );
        assert_eq!(observed_inputs, vec![0.5]);
    }

    #[test]
    fn recover_incoming_applies_to_non_firing_due_node() {
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let mut edge = GraphEdge::new(0, 1, 1.0);
        edge.dampening = 0.8;
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, vec![edge], 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());

        let mut out = Vec::new();
        runtime.process_block(
            0.0,
            1.0,
            0,
            48_000.0,
            0,
            |_eval| NodeFire {
                fired: false,
                recover_incoming: Some(0.5),
                ..NodeFire::default()
            },
            &mut out,
        );
        assert!(out.is_empty());
        assert!((runtime.edges[0].dampening - 0.4).abs() < f64::EPSILON);
        assert!((runtime.visualization_snapshot().edges[0].dampening - 0.4).abs() < f64::EPSILON);
    }

    #[test]
    fn reset_restores_runtime_edge_dampening_to_default() {
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let mut edge = GraphEdge::new(0, 1, 1.0);
        edge.dampening = 0.2;
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, vec![edge], 1.0, 0.0);
        runtime.edges[0].dampening = 0.9;

        runtime.reset(0.0);

        assert_eq!(runtime.edges[0].dampening, 0.2);
    }

    #[test]
    fn rejected_max_poly_candidate_does_not_dampen() {
        let nodes = vec![
            node(Timebase::Quarter),
            node(Timebase::Quarter),
            node(Timebase::Quarter),
        ];
        let edges = vec![GraphEdge::new(0, 1, 1.0), GraphEdge::new(0, 2, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);
        runtime.push_propagation(0, 0.0, GraphPayload::default());

        let mut out = Vec::new();
        let mut update = always_fire_with_dampen(0.5);
        runtime.process_block(0.0, 1.0, 0, 48_000.0, 1, &mut update, &mut out);

        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(runtime.edges[0].dampening, 0.5);
        assert_eq!(runtime.edges[1].dampening, 0.0);
        let snapshot = runtime.visualization_snapshot();
        assert_eq!(snapshot.trigger_activity[1], 1.0);
        assert_eq!(snapshot.trigger_activity[2], 0.0);
        assert!(snapshot.node_events[1].is_some());
        assert!(snapshot.node_events[2].is_none());
    }

    #[test]
    fn max_poly_propagation_selection_uses_effective_downstream_score() {
        let mut n0 = node(Timebase::Quarter);
        n0.seed_on_reset = 1.0;
        let mut n1 = node(Timebase::Quarter);
        n1.seed_on_reset = 1.0;
        let n2 = node(Timebase::Quarter);
        let mut runtime = GraphRuntime::new_with_config(
            1,
            "g".into(),
            vec![n0, n1, n2],
            vec![GraphEdge::new(0, 2, 0.1), GraphEdge::new(1, 2, 1.0)],
            1.0,
            0.0,
            0,
            NeuralMaxPolySelection::Propagation,
            GraphDurationSpec::default(),
            GraphSwingSpec::default(),
            Vec::new(),
        );
        let out = run(&mut runtime, 1.0, 1, vec![1.0, 1.0, 99.0]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
    }

    // Two sources scatter into one target in the same boundary, carrying different
    // velocities. Source 0 (loud, vel 1.0) deposits before source 1 (quiet, vel 0.2)
    // because deposit runs in node-index order, so `Newest` keeps the quiet payload and
    // `Loudest` keeps the loud one. This is the seed-vs-neural velocity clobber.
    fn two_source_velocity_runtime(event_select: EventSelect) -> GraphRuntime {
        let n0 = node(Timebase::Quarter);
        let n1 = node(Timebase::Quarter);
        let mut target = node(Timebase::Quarter);
        target.event_select = event_select;
        let mut runtime = GraphRuntime::new(
            1,
            "g".into(),
            vec![n0, n1, target],
            vec![GraphEdge::new(0, 2, 1.0), GraphEdge::new(1, 2, 1.0)],
            1.0,
            0.0,
        );
        runtime.push_propagation(
            0,
            0.0,
            GraphPayload {
                note: 0.0,
                velocity: 1.0,
                duration_beats: 0.25,
                ..GraphPayload::default()
            },
        );
        runtime.push_propagation(
            1,
            0.0,
            GraphPayload {
                note: 0.0,
                velocity: 0.2,
                duration_beats: 0.25,
                ..GraphPayload::default()
            },
        );
        runtime
    }

    #[test]
    fn event_select_newest_keeps_last_deposited_velocity() {
        let mut runtime = two_source_velocity_runtime(EventSelect::Newest);
        let out = run(&mut runtime, 1.0, 0, vec![1.0, 1.0, 1.0]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 2);
        assert_eq!(out[0].event.resolved.velocity, 0.2);
    }

    #[test]
    fn event_select_loudest_keeps_highest_velocity() {
        let mut runtime = two_source_velocity_runtime(EventSelect::Loudest);
        let out = run(&mut runtime, 1.0, 0, vec![1.0, 1.0, 1.0]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 2);
        assert_eq!(out[0].event.resolved.velocity, 1.0);
    }

    #[test]
    fn event_select_seed_priority_prefers_seed_payload() {
        let n0 = node(Timebase::Quarter);
        let n1 = node(Timebase::Quarter);
        let mut target = node(Timebase::Quarter);
        target.event_select = EventSelect::SeedPriority;
        let mut runtime = GraphRuntime::new(
            1,
            "g".into(),
            vec![n0, n1, target],
            vec![GraphEdge::new(0, 2, 1.0), GraphEdge::new(1, 2, 1.0)],
            1.0,
            0.0,
        );
        // Source 0 carries the loud seed; source 1 is a louder *non-seed* that deposits
        // afterward. Seed-priority keeps the seed's payload regardless of velocity order.
        runtime.push_seed_propagation(
            0,
            0.0,
            GraphPayload {
                note: 7.0,
                velocity: 0.5,
                duration_beats: 0.25,
                ..GraphPayload::default()
            },
        );
        runtime.push_propagation(
            1,
            0.0,
            GraphPayload {
                note: 0.0,
                velocity: 1.0,
                duration_beats: 0.25,
                ..GraphPayload::default()
            },
        );
        let out = run(&mut runtime, 1.0, 0, vec![1.0, 1.0, 1.0]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].event.resolved.velocity, 0.5);
        assert_eq!(out[0].event.resolved.transpose, 7.0);
    }

    #[test]
    fn max_poly_loudest_selection_keeps_highest_velocity_fire() {
        // Two nodes fire in the same boundary off seeded energy; node 1's incoming payload
        // is louder, so `loudest` keeps it over the earlier-indexed node 0.
        let mut n0 = node(Timebase::Quarter);
        n0.seed_track_mask = seed_track_mask(&[0]);
        let mut n1 = node(Timebase::Quarter);
        n1.seed_track_mask = seed_track_mask(&[1]);
        let mut runtime = GraphRuntime::new_with_config(
            1,
            "g".into(),
            vec![n0, n1],
            vec![GraphEdge::new(0, 0, 1.0), GraphEdge::new(1, 1, 1.0)],
            1.0,
            0.0,
            1,
            NeuralMaxPolySelection::Loudest,
            GraphDurationSpec::default(),
            GraphSwingSpec::default(),
            Vec::new(),
        );
        runtime.seed(
            0,
            0.0,
            GraphPayload {
                note: 0.0,
                velocity: 0.3,
                duration_beats: 0.25,
                ..GraphPayload::default()
            },
        );
        runtime.seed(
            1,
            0.0,
            GraphPayload {
                note: 0.0,
                velocity: 0.9,
                duration_beats: 0.25,
                ..GraphPayload::default()
            },
        );
        let out = run(&mut runtime, 1.0, 1, vec![1.0, 1.0]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(out[0].event.resolved.velocity, 0.9);
    }

    #[test]
    fn max_poly_random_selection_can_accept_non_first_candidate() {
        let mut nodes = Vec::new();
        for _ in 0..4 {
            let mut n = node(Timebase::Quarter);
            n.seed_on_reset = 1.0;
            nodes.push(n);
        }
        let mut runtime = GraphRuntime::new_with_config(
            0,
            "g".into(),
            nodes,
            Vec::new(),
            1.0,
            0.0,
            0,
            NeuralMaxPolySelection::Random,
            GraphDurationSpec::default(),
            GraphSwingSpec::default(),
            Vec::new(),
        );
        let out = run(&mut runtime, 1.0, 1, vec![1.0; 4]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 3);
    }

    #[test]
    fn max_poly_markov_selection_follows_the_previous_winner_edge() {
        // Boundary 1: node 0 fires alone. Boundary 2: nodes 1 and 2 both want to
        // fire with max-poly 1. Only 0→2 carries weight, so markov must pick 2 for
        // every random stream (`weighted_sample_never_repeats_and_prefers_heavy_weights`
        // covers the sampler itself).
        let build = |id: u64, mode: NeuralMaxPolySelection| {
            let nodes = (0..3).map(|_| node(Timebase::Quarter)).collect();
            let mut runtime = GraphRuntime::new_with_config(
                id,
                "g".into(),
                nodes,
                vec![GraphEdge::new(0, 2, 0.6), GraphEdge::new(0, 1, 0.0)],
                1.0,
                0.0,
                0,
                mode,
                GraphDurationSpec::default(),
                GraphSwingSpec::default(),
                Vec::new(),
            );
            runtime.push_propagation(0, 0.0, GraphPayload::default());
            runtime.push_propagation(1, 1.0, GraphPayload::default());
            runtime.push_propagation(2, 1.0, GraphPayload::default());
            runtime
        };
        let winners = |mode: NeuralMaxPolySelection| -> Vec<usize> {
            (1..=12)
                .map(|id| {
                    let mut runtime = build(id, mode);
                    let out = run(&mut runtime, 2.0, 1, vec![0.5; 3]);
                    let second: Vec<usize> = out
                        .iter()
                        .filter(|e| e.node_index != 0)
                        .map(|e| e.node_index)
                        .collect();
                    assert_eq!(second.len(), 1, "one survivor at the second boundary: {out:?}");
                    second[0]
                })
                .collect()
        };
        assert!(winners(NeuralMaxPolySelection::Markov).iter().all(|&n| n == 2));
    }

    #[test]
    fn weighted_sample_never_repeats_and_prefers_heavy_weights() {
        let nodes = (0..1).map(|_| node(Timebase::Quarter)).collect();
        let mut runtime = GraphRuntime::new(7, "g".into(), nodes, Vec::new(), 1.0, 0.0);
        let weights = [0.0, 100.0, 1.0];
        let picks = runtime.weighted_sample_without_replacement(&weights, 3);
        let mut sorted = picks.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, vec![0, 1, 2], "every index drawn exactly once");
        assert_eq!(picks[0], 1, "the dominant weight is drawn first");
        assert_eq!(picks[2], 0, "zero weight is drawn last");
    }

    /// Driver whose emit hook shifts node 0 up a fifth and mutes node 1, standing
    /// in for a scheduler-run process patch.
    struct ShiftAndMuteDriver;
    impl GraphDriver for ShiftAndMuteDriver {
        fn update(&mut self, eval: &NodeEval) -> NodeFire {
            NodeFire {
                fired: eval.energy >= 0.5,
                ..NodeFire::default()
            }
        }
        fn emit(&mut self, ctx: &NodeEmitContext, payload: &mut GraphPayload) -> bool {
            match ctx.node_index {
                1 => {
                    payload.note += 7.0;
                    true
                }
                2 => false,
                _ => true,
            }
        }
    }

    fn node_with_patch() -> GraphNode {
        let mut node = node(Timebase::Quarter);
        node.process_chain.slots.push(crate::process::TrackProcessSlot {
            instance_id: crate::process::ProcessInstanceId(77),
            instance_name: None,
            class_name: "stand-in".to_string(),
            enabled: true,
            project_layer: false,
            inlets: Default::default(),
            lanes: Default::default(),
            fanout: Default::default(),
            unbound_ports: Default::default(),
            expr_source: None,
            owner_instance: None,
            bindings: Default::default(),
        });
        node
    }

    #[test]
    fn node_process_patch_edits_ride_the_scatter_and_veto_only_mutes() {
        // 0 → 1 → 2 → 3 chain; a seed deposits along node 0's out-edge, so node 0
        // is only the source. Node 1's patch adds +7 to the note: the emission AND
        // what node 2 receives carry it. Node 2's patch vetoes: no emission, but
        // node 2 still fires (energy zeroed) and scatters to node 3, which emits
        // the shifted note. Nodes without a patch never call the hook.
        let mut n0 = node(Timebase::Quarter);
        n0.seed_track_mask = seed_track_mask(&[0]);
        let nodes = vec![n0, node_with_patch(), node_with_patch(), node(Timebase::Quarter)];
        let mut runtime = GraphRuntime::new(
            3,
            "g".into(),
            nodes,
            vec![
                GraphEdge::new(0, 1, 1.0),
                GraphEdge::new(1, 2, 1.0),
                GraphEdge::new(2, 3, 1.0),
            ],
            1.0,
            0.0,
        );
        runtime.seed(0, 0.0, GraphPayload { note: 2.0, ..GraphPayload::default() });
        let mut out = Vec::new();
        runtime.process_block_with_driver(0.0, 4.0, 0, 48_000.0, 0, ShiftAndMuteDriver, &mut out);
        let fired: Vec<(usize, f32)> = out
            .iter()
            .map(|e| (e.node_index, e.event.resolved.transpose))
            .collect();
        assert_eq!(fired, vec![(1, 9.0), (3, 9.0)], "muted node 2 emits nothing: {fired:?}");
        assert!((runtime.energy(2)).abs() < 1e-9, "the vetoed fire still zeroed node 2");
    }

    #[test]
    fn node_process_chain_override_round_trips_and_stays_absent_when_empty() {
        let mut with_chain = ProjectGraphNodeIntrinsicOverride {
            group: "nrn".to_string(),
            instance: 2,
            resolution: None,
            delay_steps: None,
            quantize: None,
            route: None,
            route_variant: None,
            seed_from: None,
            seed_on_reset: None,
            duration: None,
            swing: None,
            neural_group: None,
            process_chain: None,
        };
        let json = serde_json::to_string(&with_chain).unwrap();
        assert!(!json.contains("process_chain"), "empty chain is not serialized: {json}");
        with_chain.process_chain = Some(node_with_patch().process_chain.clone());
        let json = serde_json::to_string(&with_chain).unwrap();
        let back: ProjectGraphNodeIntrinsicOverride = serde_json::from_str(&json).unwrap();
        assert_eq!(back, with_chain);
        assert_eq!(
            back.process_chain.as_ref().unwrap().slots[0].class_name,
            "stand-in"
        );
    }

    #[test]
    fn emit_context_carries_each_nodes_recent_emitted_notes() {
        // Node 0 fires every beat off its self-loop with note 3; node 1 (patched)
        // fires from 0's scatter. On node 1's fires the emit context must show
        // node 0's notes so far, capped at NEURON_RECENT_NOTES, and a reset
        // clears them.
        struct Capture(Vec<Vec<Vec<f32>>>);
        impl GraphDriver for Capture {
            fn update(&mut self, eval: &NodeEval) -> NodeFire {
                NodeFire { fired: eval.energy >= 0.5, ..NodeFire::default() }
            }
            fn emit(&mut self, ctx: &NodeEmitContext, _payload: &mut GraphPayload) -> bool {
                self.0.push(ctx.neuron_recent_notes.clone());
                true
            }
        }
        let mut n0 = node(Timebase::Quarter);
        n0.seed_track_mask = seed_track_mask(&[0]);
        let mut runtime = GraphRuntime::new(
            5,
            "g".into(),
            vec![n0, node_with_patch()],
            vec![GraphEdge::new(0, 0, 1.0), GraphEdge::new(0, 1, 1.0)],
            1.0,
            0.0,
        );
        runtime.seed(0, 0.0, GraphPayload { note: 3.0, ..GraphPayload::default() });
        let mut driver = Capture(Vec::new());
        let mut out = Vec::new();
        runtime.process_block_with_driver(0.0, 12.0, 0, 48_000.0, 0, &mut driver, &mut out);
        assert!(driver.0.len() >= 10, "node 1 fired repeatedly: {}", driver.0.len());
        let first = &driver.0[0][0];
        assert_eq!(first, &vec![3.0], "node 0 had emitted once when node 1 first fired");
        let last = &driver.0[driver.0.len() - 1][0];
        assert_eq!(last.len(), NEURON_RECENT_NOTES, "capped: {last:?}");
        assert!(last.iter().all(|n| *n == 3.0));
        runtime.reset(12.0);
        assert!(runtime.node_recent_notes.iter().all(|n| n.is_empty()));
    }

    #[test]
    fn empty_process_chain_never_calls_the_emit_hook() {
        struct PanicOnEmit;
        impl GraphDriver for PanicOnEmit {
            fn update(&mut self, eval: &NodeEval) -> NodeFire {
                NodeFire { fired: eval.energy >= 0.5, ..NodeFire::default() }
            }
            fn emit(&mut self, _ctx: &NodeEmitContext, _payload: &mut GraphPayload) -> bool {
                panic!("emit hook must not run for a node without a patch");
            }
        }
        let mut runtime = GraphRuntime::new(
            4,
            "g".into(),
            vec![node(Timebase::Quarter)],
            vec![GraphEdge::new(0, 0, 1.0)],
            1.0,
            0.0,
        );
        runtime.push_propagation(0, 0.0, GraphPayload::default());
        let mut out = Vec::new();
        runtime.process_block_with_driver(0.0, 2.0, 0, 48_000.0, 0, PanicOnEmit, &mut out);
        assert!(!out.is_empty());
    }

    /// Stand-in for a scheduler-run patch: logs each emit's `(beat, node,
    /// after_reset)` and asks for `graph-reset!` (`reset`) when node
    /// `reset_node` fires at `reset_beat`.
    struct ResetLogDriver {
        log: Vec<(f64, usize, bool)>,
        reset_node: Option<usize>,
        reset_beat: f64,
        reset: Option<u8>,
        pending: Vec<Option<u8>>,
    }
    impl ResetLogDriver {
        fn new(reset_node: Option<usize>, reset_beat: f64, reset: Option<u8>) -> Self {
            Self { log: Vec::new(), reset_node, reset_beat, reset, pending: Vec::new() }
        }
    }
    impl GraphDriver for ResetLogDriver {
        fn update(&mut self, eval: &NodeEval) -> NodeFire {
            NodeFire { fired: eval.energy >= 0.5, ..NodeFire::default() }
        }
        fn emit(&mut self, ctx: &NodeEmitContext, _payload: &mut GraphPayload) -> bool {
            self.log.push((ctx.beat, ctx.node_index, ctx.after_reset));
            if self.reset_node == Some(ctx.node_index) && (ctx.beat - self.reset_beat).abs() < 1e-9 {
                self.pending.push(self.reset);
            }
            true
        }
        fn take_reset_requests(&mut self) -> Vec<Option<u8>> {
            std::mem::take(&mut self.pending)
        }
    }

    fn reset_seeded_self_loop() -> GraphRuntime {
        let mut n0 = node_with_patch();
        n0.seed_on_reset = 1.0;
        n0.trigger_on_reset = true;
        GraphRuntime::new(8, "g".into(), vec![n0], vec![GraphEdge::new(0, 0, 1.0)], 1.0, 4.0)
    }

    /// A reset-seed fire consumes `(reset-fired?)`: the periodic reset's seed
    /// fire sees it, the node's next ordinary fire does not.
    #[test]
    fn reset_seed_fire_consumes_reset_fired() {
        let mut runtime = reset_seeded_self_loop();
        let mut driver = ResetLogDriver::new(None, 0.0, None);
        let mut out = Vec::new();
        runtime.process_block_with_driver(0.0, 6.0, 0, 48_000.0, 0, &mut driver, &mut out);
        let at = |beat: f64| {
            driver
                .log
                .iter()
                .find(|(b, _, _)| (b - beat).abs() < 1e-9)
                .map(|(_, _, after_reset)| *after_reset)
        };
        assert_eq!(at(4.0), Some(true), "the reset seed fire sees the reset: {:?}", driver.log);
        assert_eq!(at(5.0), Some(false), "the next ordinary fire does not: {:?}", driver.log);
    }

    /// `graph-reset!` from a reset-seed fire is applied, not dropped: the whole
    /// reset clears the fire's own self-loop scatter.
    #[test]
    fn reset_seed_fire_graph_reset_is_applied() {
        let mut runtime = reset_seeded_self_loop();
        let mut driver = ResetLogDriver::new(Some(0), 4.0, None);
        let mut out = Vec::new();
        // Past beat 4: a reset on a block's end beat runs in the next block.
        runtime.process_block_with_driver(0.0, 4.5, 0, 48_000.0, 0, &mut driver, &mut out);
        assert!(driver.log.iter().any(|(b, _, _)| (b - 4.0).abs() < 1e-9), "{:?}", driver.log);
        assert!(driver.pending.is_empty(), "the request was taken");
        assert!(runtime.requested_resets.is_empty(), "and applied");
        assert_eq!(runtime.pending_count_for_node(0), Some(0), "the reset cleared the self-loop");
        assert_eq!(runtime.energy[0], 1.0, "and re-seeded the node's reset energy");
    }

    /// A patch's whole-graph `graph-reset!` takes the fire-authored reset
    /// path: a max-poly-rejected node keeps its `seed_on_reset` energy and the
    /// group traces stay cleared.
    #[test]
    fn patch_whole_graph_reset_skips_the_drop_and_trace_pass() {
        let mut n1 = node(Timebase::Quarter);
        n1.seed_on_reset = 1.0;
        let mut runtime =
            GraphRuntime::new(9, "g".into(), vec![node_with_patch(), n1], Vec::new(), 1.0, 0.0);
        runtime.energy = vec![1.0, 1.0];
        let mut driver = ResetLogDriver::new(Some(0), 1.0, None);
        let mut out = Vec::new();
        runtime.process_block_with_driver(0.0, 1.0, 0, 48_000.0, 1, &mut driver, &mut out);
        assert_eq!(out.len(), 1, "max_poly 1 accepts node 0 only");
        assert_eq!(out[0].node_index, 0);
        assert_eq!(runtime.energy[1], 1.0, "the rejected node keeps its reset seed");
        assert!(runtime.group_activity.iter().all(|a| *a == 0.0), "{:?}", runtime.group_activity);
    }

    /// A group reset cancels every propagation in flight into the group and
    /// leaves propagations into other groups alone.
    #[test]
    fn group_reset_cancels_propagations_into_the_group() {
        let n0 = node(Timebase::Quarter);
        let mut n1 = node(Timebase::Quarter);
        n1.neural_group = 1;
        let mut runtime = GraphRuntime::new(
            10,
            "g".into(),
            vec![n0, n1],
            vec![GraphEdge::new(0, 1, 1.0), GraphEdge::new(1, 0, 1.0)],
            1.0,
            0.0,
        );
        runtime.push_propagation(0, 0.0, GraphPayload::default());
        runtime.push_propagation(1, 0.0, GraphPayload::default());
        runtime.reset_group(1, 0.0);
        assert_eq!(runtime.pending_count_for_node(0), Some(0), "0 -> 1 lands in group 1");
        assert_eq!(runtime.pending_count_for_node(1), Some(1), "1 -> 0 lands in group 0");
    }

    #[test]
    fn seed_from_can_differ_from_route() {
        let mut n0 = node(Timebase::Quarter);
        n0.seed_track_mask = seed_track_mask(&[0]);
        n0.route = Some(2);
        let mut runtime = GraphRuntime::new(
            1,
            "g".into(),
            vec![n0],
            vec![GraphEdge::new(0, 0, 1.0)],
            1.0,
            0.0,
        );
        runtime.seed(0, 0.0, GraphPayload::default());
        runtime.seed(2, 0.0, GraphPayload::default());

        let out = run(&mut runtime, 1.0, 0, vec![1.0]);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].event.track, Some(2));
    }

    #[test]
    fn live_config_update_preserves_runtime_state() {
        let mut n0 = node(Timebase::Quarter);
        n0.seed_track_mask = seed_track_mask(&[0]);
        let mut n1 = node(Timebase::Quarter);
        n1.route = Some(1);
        let mut runtime = GraphRuntime::new_with_config(
            11,
            "g".into(),
            vec![n0, n1],
            vec![GraphEdge::new(0, 1, 1.0)],
            1.0,
            8.0,
            0,
            NeuralMaxPolySelection::Deterministic,
            GraphDurationSpec::default(),
            GraphSwingSpec::default(),
            Vec::new(),
        );
        runtime.energy[1] = 0.75;
        runtime.input_accum[1] = 0.25;
        runtime.input_seen[1] = true;
        runtime.source_event[1] = Some(GraphPayload {
            note: 7.0,
            velocity: 0.8,
            duration_beats: 0.25,
            ..GraphPayload::default()
        });
        runtime.tick_count[1] = 9;
        runtime.pending[0].push(GraphPropagation {
            remaining_steps: 3,
            ready_after_beats: 2.0,
            payload: GraphPayload::default(),
            external_seed: false,
            edge_index: 0,
        });
        runtime.incoming_triggers[1].push(0);
        runtime.random_state = 123;

        let mut next0 = node(Timebase::Eighth);
        next0.delay_steps = 4;
        next0.seed_track_mask = seed_track_mask(&[3]);
        let mut next1 = node(Timebase::Quarter);
        next1.route = Some(2);
        next1.threshold = 0.4;
        next1.transpose = 5.0;
        let mut params = vec![HashMap::new(), HashMap::new()];
        params[1].insert("threshold".into(), 0.4);
        params[1].insert("transpose".into(), 5.0);
        let config = GraphRuntimeConfig::new(
            11,
            "g".into(),
            vec![next0, next1],
            vec![GraphEdge::new(0, 1, 0.2)],
            0.5,
            4.0,
            0,
            NeuralMaxPolySelection::Propagation,
            GraphDurationSpec::default(),
            GraphSwingSpec::default(),
            params,
        );

        assert!(runtime.apply_config_preserving_state(config, 2.0));

        assert_eq!(runtime.energy[1], 0.75);
        assert_eq!(runtime.input_accum[1], 0.25);
        assert!(runtime.input_seen[1]);
        assert_eq!(
            runtime.source_event[1],
            Some(GraphPayload {
                note: 7.0,
                velocity: 0.8,
                duration_beats: 0.25,
                ..GraphPayload::default()
            })
        );
        assert_eq!(runtime.tick_count[1], 9);
        assert_eq!(runtime.pending[0][0].remaining_steps, 3);
        assert_eq!(runtime.incoming_triggers[1], vec![0]);
        assert_eq!(runtime.random_state, 123);
        assert_eq!(runtime.nodes[0].delay_steps, 4);
        assert_eq!(runtime.nodes[0].seed_track_mask, seed_track_mask(&[3]));
        assert_eq!(runtime.nodes[1].route, Some(2));
        assert_eq!(runtime.nodes[1].threshold, 0.4);
        assert_eq!(runtime.nodes[1].transpose, 5.0);
        assert_eq!(runtime.edges[0].weight, 0.2);
        assert_eq!(runtime.energy_decay, 0.5);
        assert_eq!(runtime.reset_interval_beats, 4.0);
        assert_eq!(
            runtime.max_poly_selection,
            NeuralMaxPolySelection::Propagation
        );
    }

    #[test]
    fn live_weight_zero_affects_pending_propagation() {
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let mut runtime = GraphRuntime::new(
            1,
            "g".into(),
            nodes.clone(),
            vec![GraphEdge::new(0, 1, 1.0)],
            1.0,
            0.0,
        );
        runtime.push_propagation(0, 0.0, GraphPayload::default());

        let config = runtime_config(1, nodes, vec![GraphEdge::new(0, 1, 0.0)]);
        assert!(runtime.apply_config_preserving_state(config, 0.0));

        let out = run(&mut runtime, 1.0, 0, vec![1.0, 1.0]);
        assert!(
            out.is_empty(),
            "pending scatter should read the live-edited zero weight"
        );
    }

    #[test]
    fn live_delay_edit_preserves_existing_pending_and_affects_future_seeds() {
        let mut n0 = node(Timebase::Quarter);
        n0.delay_steps = 3;
        n0.seed_track_mask = seed_track_mask(&[0]);
        let edges = vec![GraphEdge::new(0, 0, 1.0)];
        let mut runtime =
            GraphRuntime::new(1, "g".into(), vec![n0.clone()], edges.clone(), 1.0, 0.0);
        runtime.seed(0, 0.0, GraphPayload::default());
        assert_eq!(runtime.pending[0][0].remaining_steps, 3);

        n0.delay_steps = 6;
        let config = runtime_config(1, vec![n0], edges);
        assert!(runtime.apply_config_preserving_state(config, 0.0));
        assert_eq!(runtime.pending[0][0].remaining_steps, 3);

        runtime.seed(0, 0.0, GraphPayload::default());
        assert_eq!(runtime.pending[0][1].remaining_steps, 6);
    }

    #[test]
    fn live_node_param_update_changes_threshold_and_preserves_payload() {
        let mut n0 = node(Timebase::Quarter);
        n0.threshold = 1.0;
        let mut runtime = GraphRuntime::new(1, "g".into(), vec![n0.clone()], Vec::new(), 1.0, 0.0);
        runtime.energy[0] = 0.5;
        runtime.source_event[0] = Some(GraphPayload {
            note: 12.0,
            velocity: 0.6,
            duration_beats: 0.25,
            ..GraphPayload::default()
        });

        n0.threshold = 0.25;
        n0.transpose = 7.0;
        let mut params = HashMap::new();
        params.insert("threshold".into(), 0.25);
        params.insert("transpose".into(), 7.0);
        let config = GraphRuntimeConfig::new(
            1,
            "g".into(),
            vec![n0],
            Vec::new(),
            1.0,
            0.0,
            0,
            NeuralMaxPolySelection::Deterministic,
            GraphDurationSpec::default(),
            GraphSwingSpec::default(),
            vec![params],
        );
        assert!(runtime.apply_config_preserving_state(config, 0.0));

        assert_eq!(runtime.energy[0], 0.5);
        assert_eq!(
            runtime.source_event[0],
            Some(GraphPayload {
                note: 12.0,
                velocity: 0.6,
                duration_beats: 0.25,
                ..GraphPayload::default()
            })
        );
        assert_eq!(runtime.nodes[0].threshold, 0.25);
        assert_eq!(runtime.node_params[0].get("threshold"), Some(&0.25));
    }

    #[test]
    fn live_default_dampening_edit_preserves_delta_from_default() {
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let mut edge = GraphEdge::new(0, 1, 1.0);
        edge.dampening = 0.2;
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes.clone(), vec![edge], 1.0, 0.0);
        runtime.edges[0].dampening = 0.5;

        let mut next_edge = GraphEdge::new(0, 1, 0.8);
        next_edge.dampening = 0.1;
        let config = runtime_config(1, nodes, vec![next_edge]);
        assert!(runtime.apply_config_preserving_state(config, 0.0));

        assert_eq!(runtime.edge_default_dampening[0], 0.1);
        assert!((runtime.edges[0].dampening - 0.4).abs() < f64::EPSILON);
        assert_eq!(runtime.edges[0].weight, 0.8);
    }

    #[test]
    fn incompatible_config_is_rejected_without_clearing_state() {
        let nodes = vec![node(Timebase::Quarter), node(Timebase::Quarter)];
        let mut runtime = GraphRuntime::new(
            1,
            "g".into(),
            nodes.clone(),
            vec![GraphEdge::new(0, 1, 1.0)],
            1.0,
            0.0,
        );
        runtime.energy[1] = 0.5;
        let config = runtime_config(1, nodes, vec![GraphEdge::new(1, 0, 1.0)]);

        assert!(!runtime.apply_config_preserving_state(config, 0.0));
        assert_eq!(runtime.energy[1], 0.5);
        assert_eq!((runtime.edges[0].from, runtime.edges[0].to), (0, 1));
    }

    #[test]
    fn manifest_grid_shape_node_count() {
        assert_eq!(ShapeSpec::Grid { rows: 8, cols: 8 }.num_nodes(), 64);
        assert_eq!(ShapeSpec::Line(5).num_nodes(), 5);
        assert_eq!(
            ShapeSpec::VariableLine {
                default: 8,
                min: 1,
                max: 16
            }
            .num_nodes(),
            8
        );
        assert_eq!(
            ShapeSpec::VariableLine {
                default: 8,
                min: 1,
                max: 16
            }
            .capacity_num_nodes(),
            16
        );
        assert_eq!(ShapeSpec::Ring(3).num_nodes(), 3);
    }

    #[test]
    fn neural_group_override_resolves_and_clamps() {
        let manifest = GraphManifest {
            id: 21,
            name: "grouped".into(),
            owner_rack: None,
            shape: ShapeSpec::Line(3),
            energy_decay: 1.0,
            reset_every_beats: 0.0,
            seed_on_reset: 0.0,
            max_poly: 0,
            max_poly_selection: NeuralMaxPolySelection::Deterministic,
            duration: GraphDurationSpec::default(),
            swing: GraphSwingSpec::default(),
            requires: Vec::new(),
            before_steps: false,
            node: NodeProto {
                name: "nrn".into(),
                ..NodeProto::default()
            },
            edge_sets: vec![],
        };
        let intrinsic =
            |instance: usize, neural_group: Option<u8>| ProjectGraphNodeIntrinsicOverride {
                group: "nrn".into(),
                instance,
                resolution: None,
                delay_steps: None,
                quantize: None,
                route: None,
                route_variant: None,
                seed_from: None,
                seed_on_reset: None,
                duration: None,
                swing: None,
                neural_group,
                process_chain: None,
            };
        let overrides = ProjectGraphOverrides {
            sequencer_id: manifest.id,
            sequencer_name: manifest.name.clone(),
            node_intrinsics: vec![intrinsic(1, Some(2)), intrinsic(2, Some(9))],
            ..ProjectGraphOverrides::default()
        };

        let config = manifest.runtime_config_with_overrides(Some(&overrides));
        // No override: group A, matching pre-groups behavior.
        assert_eq!(config.nodes[0].neural_group, 0);
        assert_eq!(config.nodes[1].neural_group, 2);
        // Out-of-range assignments clamp into the v1 group space.
        assert_eq!(config.nodes[2].neural_group, NEURAL_GROUP_MAX - 1);
    }

    #[test]
    fn variable_line_materialization_preserves_dormant_overrides() {
        let manifest = GraphManifest {
            id: 17,
            name: "variable".into(),
            owner_rack: None,
            shape: ShapeSpec::VariableLine {
                default: 8,
                min: 1,
                max: 16,
            },
            energy_decay: 1.0,
            reset_every_beats: 0.0,
            seed_on_reset: 0.0,
            max_poly: 0,
            max_poly_selection: NeuralMaxPolySelection::Deterministic,
            duration: GraphDurationSpec::default(),
            swing: GraphSwingSpec::default(),
            requires: Vec::new(),
            before_steps: false,
            node: NodeProto {
                name: "nrn".into(),
                params: vec![ParamSpec {
                    name: "transpose".into(),
                    min: -48.0,
                    max: 48.0,
                    default: 0.0,
                    is_int: true,
                }],
                ..NodeProto::default()
            },
            edge_sets: vec![EdgeSetSpec {
                from: "nrn".into(),
                to: "nrn".into(),
                topology: Topology::AllToAll,
                distribution: EdgeDistribution::BroadcastWeighted,
                gather_source: None,
                params: vec![ParamSpec {
                    name: "weight".into(),
                    min: -1.0,
                    max: 1.0,
                    default: 0.0,
                    is_int: false,
                }],
            }],
        };
        let group = edge_set_group_id(&manifest.edge_sets[0]);
        let mut overrides = ProjectGraphOverrides {
            sequencer_id: manifest.id,
            sequencer_name: manifest.name.clone(),
            node_count: Some(16),
            node_intrinsics: vec![ProjectGraphNodeIntrinsicOverride {
                group: "nrn".into(),
                instance: 14,
                resolution: None,
                delay_steps: None,
                quantize: None,
                route: Some(ProjectGraphRouteOverride::Track(3)),
                route_variant: None,
                seed_from: Some(ProjectGraphSeedFrom::Route),
                seed_on_reset: Some(1.25),
                duration: None,
                swing: None,
                neural_group: None,
                process_chain: None,
            }],
            node_params: vec![ProjectGraphNodeParamOverride {
                group: "nrn".into(),
                instance: 14,
                param: "transpose".into(),
                value: 7.0,
            }],
            edge_params: vec![
                ProjectGraphEdgeParamOverride {
                    group: group.clone(),
                    from: 14,
                    to: 3,
                    param: "weight".into(),
                    value: 0.8,
                },
                ProjectGraphEdgeParamOverride {
                    group,
                    from: 10,
                    to: 3,
                    param: "weight".into(),
                    value: 0.4,
                },
            ],
            ..ProjectGraphOverrides::default()
        };

        let grown = manifest.runtime_config_with_overrides(Some(&overrides));
        assert_eq!(grown.nodes.len(), 16);
        assert_eq!(grown.edges.len(), 16 * 16);
        assert_eq!(grown.node_params[14]["transpose"], 7.0);
        assert_eq!(grown.nodes[14].route, Some(3));
        assert_eq!(grown.nodes[14].seed_track_mask, seed_track_mask(&[3]));
        assert_eq!(grown.nodes[14].seed_on_reset, 1.25);
        assert!(grown.nodes[14].trigger_on_reset);
        assert_eq!(
            grown
                .edges
                .iter()
                .find(|edge| edge.from == 14 && edge.to == 3)
                .expect("active dormant edge restored")
                .weight,
            0.8
        );

        overrides.node_count = Some(12);
        let shrunk = manifest.runtime_config_with_overrides(Some(&overrides));
        assert_eq!(shrunk.nodes.len(), 12);
        assert_eq!(shrunk.edges.len(), 12 * 12);
        assert_eq!(shrunk.node_params.len(), 12);
        assert!(shrunk
            .edges
            .iter()
            .all(|edge| edge.from < 12 && edge.to < 12));
        assert_eq!(
            shrunk
                .edges
                .iter()
                .find(|edge| edge.from == 10 && edge.to == 3)
                .expect("still-active edge override")
                .weight,
            0.4
        );

        overrides.node_count = Some(99);
        let clamped = manifest.runtime_config_with_overrides(Some(&overrides));
        assert_eq!(clamped.nodes.len(), 16);
    }

    #[test]
    fn quantize_snaps_fire_forward() {
        // node fires on an 8th grid but quantizes to the quarter grid: the off-quarter
        // fire at beat 0.5 snaps forward to beat 1.0.
        let mut n0 = node(Timebase::Eighth);
        n0.quantize = Some(Timebase::Quarter);
        n0.quantize_cycle = vec![Some(Timebase::Quarter)];
        let nodes = vec![n0];
        let edges = vec![GraphEdge::new(0, 0, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 0.0, 0.0);
        // Make it ready to fire on the first 8th boundary (beat 0.5).
        runtime.energy[0] = 5.0;

        let mut out = Vec::new();
        let mut update = threshold_update(vec![1.0]);
        runtime.process_block(0.0, 0.5, 0, 48_000.0, 0, &mut update, &mut out);
        assert_eq!(out.len(), 1);
        // beat 0.5 boundary snapped to beat 1.0 -> sample 48000.
        assert_eq!(out[0].sample_time, 48_000);
    }

    #[test]
    fn resolution_cycle_round_robins_eval_grid_per_fire() {
        // A node whose resolution cycles [Half, Sixteenth] evaluates on the half grid
        // until it fires, then advances to the sixteenth grid for the next fire, then
        // wraps back to half. With an always-fire rule: fire at beat 2.0 (half), then
        // the grid realigns and the next fire lands at beat 2.25 (a sixteenth later),
        // then wraps back to half so the following boundary is beat 4.0 (out of range).
        let mut n0 = node(Timebase::Half);
        n0.resolution_cycle = vec![Timebase::Half, Timebase::Sixteenth];
        let nodes = vec![n0];
        let edges = vec![GraphEdge::new(0, 0, 1.0)];
        let mut runtime = GraphRuntime::new(1, "g".into(), nodes, edges, 1.0, 0.0);

        let mut out = Vec::new();
        runtime.process_block(
            0.0,
            3.0,
            0,
            48_000.0,
            0,
            |_| NodeFire {
                fired: true,
                ..NodeFire::default()
            },
            &mut out,
        );

        // Two fires within (0, 3.0]: beat 2.0 on the half grid, beat 2.25 on the sixteenth.
        let samples: Vec<u64> = out.iter().map(|e| e.sample_time).collect();
        assert_eq!(samples, vec![96_000, 108_000]);
    }
}
