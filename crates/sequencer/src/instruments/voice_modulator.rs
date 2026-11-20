//! Per-voice modulation DSP and modulation-parameter metadata.

use std::os::raw::{c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};

use crate::audiograph::NodeVTable;
use crate::effects::output_lanes::OutputLanes;
use crate::effects::{ParamDescriptor, ParamKind, ParamScaling, SyncDivision};
use crate::sequencer::{MAX_INSTRUMENT_ENGINES, MAX_SAMPLER_POOLS};

// The DSP kernel and its state layout, shared with exported plugins.
pub use eseq_voice_mod::*;


/// Sentinel base for modulation-source param indices: any `node_param_idx`
/// at or above this is a modulation param routed to the modulator node, not a
/// real effect cell. It must sit ABOVE the largest real effect `node_param_idx`
/// (HEADER_SLOTS + cellId). Spectral effects like the Convolution Reverb need
/// millions of state slots, so this is set far above any plausible real index
/// (1e9 ≈ 4 GB of state — unreachable) rather than the old 1.1M.
pub const MOD_PARAM_BASE: u32 = 1_000_000_000;
/// Start of the frozen legacy window [1_000_000, 1_100_000) used by the very
/// first fixed-source layout. Only consulted when migrating old projects.
pub const LEGACY_FIXED_MOD_PARAM_BASE: u32 = 1_000_000;
/// End (exclusive) of that frozen legacy window. Pinned to the old MOD_PARAM_BASE
/// value so raising MOD_PARAM_BASE doesn't widen the legacy-detection range.
pub const LEGACY_FIXED_MOD_PARAM_BASE_END: u32 = 1_100_000;


/// Runtime cache of which output lanes already hold zeros
/// (`effects::output_lanes`); idle and unleased slots skip rewriting them.
const OUTPUT_LANE_CACHE: usize = STATE_DISPLAY_SLOT_PHASE + SLOT_COUNT;

pub const STATE_SIZE: usize =
    OUTPUT_LANE_CACHE + crate::effects::output_lanes::state_cells(NUM_OUTPUTS);


const UNBOUND_CUSTOM_ENGINE: f32 = -1.0;
const TRANSPORT_CLOCK_SOURCE_PARAMS: f32 = 0.0;
const TRANSPORT_CLOCK_SOURCE_INPUT: f32 = 1.0;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceModulatorInitialState {
    pub custom_engine_id: u32,
    pub custom_voice_idx: u32,
    pub sampler_track_idx: u32,
    pub sampler_voice_idx: u32,
    pub transport_clock_source: u32,
}

pub fn custom_engine_initial_state(
    custom_engine_id: usize,
    custom_voice_idx: usize,
) -> VoiceModulatorInitialState {
    VoiceModulatorInitialState {
        custom_engine_id: custom_engine_id as u32,
        custom_voice_idx: custom_voice_idx as u32,
        sampler_track_idx: u32::MAX,
        sampler_voice_idx: u32::MAX,
        transport_clock_source: TRANSPORT_CLOCK_SOURCE_INPUT as u32,
    }
}

pub fn sampler_voice_initial_state(
    sampler_track_idx: usize,
    sampler_voice_idx: usize,
) -> VoiceModulatorInitialState {
    VoiceModulatorInitialState {
        custom_engine_id: u32::MAX,
        custom_voice_idx: u32::MAX,
        sampler_track_idx: sampler_track_idx as u32,
        sampler_voice_idx: sampler_voice_idx as u32,
        transport_clock_source: TRANSPORT_CLOCK_SOURCE_INPUT as u32,
    }
}

static PROCESS_STATS_ENABLED: AtomicBool = AtomicBool::new(false);
static SAMPLER_ACTIVE_MASKS: [AtomicU64; MAX_SAMPLER_POOLS] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; MAX_SAMPLER_POOLS]
};
static PROCESS_CALLS: AtomicU64 = AtomicU64::new(0);
static RENDERED_CALLS: AtomicU64 = AtomicU64::new(0);
static DISABLED_CUSTOM_SKIPS: AtomicU64 = AtomicU64::new(0);
static DISABLED_SAMPLER_SKIPS: AtomicU64 = AtomicU64::new(0);
static ALL_SLOTS_OFF_CALLS: AtomicU64 = AtomicU64::new(0);
static UNBOUND_RENDERED_CALLS: AtomicU64 = AtomicU64::new(0);
static RENDERED_FRAMES: AtomicU64 = AtomicU64::new(0);
static DISABLED_FRAMES: AtomicU64 = AtomicU64::new(0);
static ALL_SLOTS_OFF_FRAMES: AtomicU64 = AtomicU64::new(0);
static CUSTOM_ENGINE_CALLS: [AtomicU64; MAX_INSTRUMENT_ENGINES] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; MAX_INSTRUMENT_ENGINES]
};
static CUSTOM_ENGINE_RENDERED_CALLS: [AtomicU64; MAX_INSTRUMENT_ENGINES] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; MAX_INSTRUMENT_ENGINES]
};
static CUSTOM_ENGINE_DISABLED_SKIPS: [AtomicU64; MAX_INSTRUMENT_ENGINES] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; MAX_INSTRUMENT_ENGINES]
};
static CUSTOM_ENGINE_RENDERED_FRAMES: [AtomicU64; MAX_INSTRUMENT_ENGINES] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; MAX_INSTRUMENT_ENGINES]
};
static CUSTOM_ENGINE_DISABLED_FRAMES: [AtomicU64; MAX_INSTRUMENT_ENGINES] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; MAX_INSTRUMENT_ENGINES]
};
/// Per custom engine, the ext input each slot's patch read it with
/// `(ext N)`: a nibble per slot, 0 for an unclaimed slot. A claimed slot's
/// source is ext N whatever its source param says.
static CUSTOM_ENGINE_EXT_CLAIMS: [AtomicU16; MAX_INSTRUMENT_ENGINES] = {
    const INIT: AtomicU16 = AtomicU16::new(0);
    [INIT; MAX_INSTRUMENT_ENGINES]
};

/// Publish which of `engine_id`'s slots its patch claimed with `(ext N)`, as
/// `(slot, N)` pairs (both 1-based). Called whenever the engine registry
/// (re)registers the engine's manifest.
pub fn set_custom_engine_ext_claims(engine_id: usize, claims: impl IntoIterator<Item = (usize, usize)>) {
    let Some(cell) = CUSTOM_ENGINE_EXT_CLAIMS.get(engine_id) else {
        return;
    };
    let packed = claims
        .into_iter()
        .filter(|(slot, _)| (1..=SLOT_COUNT).contains(slot))
        .fold(0u16, |packed, (slot, ext)| {
            packed | (ext.clamp(1, EXT_INPUT_COUNT) as u16) << (4 * (slot - 1))
        });
    cell.store(packed, Ordering::Release);
}

static SAMPLER_TRACK_CALLS: [AtomicU64; MAX_SAMPLER_POOLS] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; MAX_SAMPLER_POOLS]
};
static SAMPLER_TRACK_RENDERED_CALLS: [AtomicU64; MAX_SAMPLER_POOLS] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; MAX_SAMPLER_POOLS]
};
static SAMPLER_TRACK_DISABLED_SKIPS: [AtomicU64; MAX_SAMPLER_POOLS] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; MAX_SAMPLER_POOLS]
};
static SAMPLER_TRACK_RENDERED_FRAMES: [AtomicU64; MAX_SAMPLER_POOLS] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; MAX_SAMPLER_POOLS]
};
static SAMPLER_TRACK_DISABLED_FRAMES: [AtomicU64; MAX_SAMPLER_POOLS] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; MAX_SAMPLER_POOLS]
};

#[derive(Clone, Debug, Default)]
pub struct VoiceModulatorEngineProcessStats {
    pub engine_id: usize,
    pub enabled_voices: usize,
    pub calls: u64,
    pub rendered_calls: u64,
    pub disabled_skips: u64,
    pub rendered_frames: u64,
    pub disabled_frames: u64,
}

#[derive(Clone, Debug, Default)]
pub struct VoiceModulatorSamplerTrackProcessStats {
    pub track_idx: usize,
    pub active_mask: u64,
    pub calls: u64,
    pub rendered_calls: u64,
    pub disabled_skips: u64,
    pub rendered_frames: u64,
    pub disabled_frames: u64,
}

#[derive(Clone, Debug, Default)]
pub struct VoiceModulatorProcessStats {
    pub calls: u64,
    pub rendered_calls: u64,
    pub disabled_custom_skips: u64,
    pub disabled_sampler_skips: u64,
    pub all_slots_off_calls: u64,
    pub unbound_rendered_calls: u64,
    pub rendered_frames: u64,
    pub disabled_frames: u64,
    pub all_slots_off_frames: u64,
    pub engines: Vec<VoiceModulatorEngineProcessStats>,
    pub sampler_tracks: Vec<VoiceModulatorSamplerTrackProcessStats>,
}

pub fn set_process_stats_enabled(enabled: bool) {
    PROCESS_STATS_ENABLED.store(enabled, Ordering::Release);
}

pub fn set_sampler_active_mask(track_idx: usize, active_mask: u64) {
    if track_idx < MAX_SAMPLER_POOLS {
        SAMPLER_ACTIVE_MASKS[track_idx].store(active_mask, Ordering::Release);
    }
}

pub fn take_process_stats() -> VoiceModulatorProcessStats {
    let engines = (0..MAX_INSTRUMENT_ENGINES)
        .filter_map(|engine_id| {
            let calls = CUSTOM_ENGINE_CALLS[engine_id].swap(0, Ordering::AcqRel);
            let rendered_calls = CUSTOM_ENGINE_RENDERED_CALLS[engine_id].swap(0, Ordering::AcqRel);
            let disabled_skips = CUSTOM_ENGINE_DISABLED_SKIPS[engine_id].swap(0, Ordering::AcqRel);
            let rendered_frames =
                CUSTOM_ENGINE_RENDERED_FRAMES[engine_id].swap(0, Ordering::AcqRel);
            let disabled_frames =
                CUSTOM_ENGINE_DISABLED_FRAMES[engine_id].swap(0, Ordering::AcqRel);
            (calls > 0 || rendered_calls > 0 || disabled_skips > 0).then(|| {
                VoiceModulatorEngineProcessStats {
                    engine_id,
                    enabled_voices: crate::lisp_host::get_dgen_engine_enabled_voices(engine_id),
                    calls,
                    rendered_calls,
                    disabled_skips,
                    rendered_frames,
                    disabled_frames,
                }
            })
        })
        .collect();
    let sampler_tracks = (0..MAX_SAMPLER_POOLS)
        .filter_map(|track_idx| {
            let calls = SAMPLER_TRACK_CALLS[track_idx].swap(0, Ordering::AcqRel);
            let rendered_calls = SAMPLER_TRACK_RENDERED_CALLS[track_idx].swap(0, Ordering::AcqRel);
            let disabled_skips = SAMPLER_TRACK_DISABLED_SKIPS[track_idx].swap(0, Ordering::AcqRel);
            let rendered_frames =
                SAMPLER_TRACK_RENDERED_FRAMES[track_idx].swap(0, Ordering::AcqRel);
            let disabled_frames =
                SAMPLER_TRACK_DISABLED_FRAMES[track_idx].swap(0, Ordering::AcqRel);
            (calls > 0 || rendered_calls > 0 || disabled_skips > 0).then(|| {
                VoiceModulatorSamplerTrackProcessStats {
                    track_idx,
                    active_mask: SAMPLER_ACTIVE_MASKS[track_idx].load(Ordering::Acquire),
                    calls,
                    rendered_calls,
                    disabled_skips,
                    rendered_frames,
                    disabled_frames,
                }
            })
        })
        .collect();

    VoiceModulatorProcessStats {
        calls: PROCESS_CALLS.swap(0, Ordering::AcqRel),
        rendered_calls: RENDERED_CALLS.swap(0, Ordering::AcqRel),
        disabled_custom_skips: DISABLED_CUSTOM_SKIPS.swap(0, Ordering::AcqRel),
        disabled_sampler_skips: DISABLED_SAMPLER_SKIPS.swap(0, Ordering::AcqRel),
        all_slots_off_calls: ALL_SLOTS_OFF_CALLS.swap(0, Ordering::AcqRel),
        unbound_rendered_calls: UNBOUND_RENDERED_CALLS.swap(0, Ordering::AcqRel),
        rendered_frames: RENDERED_FRAMES.swap(0, Ordering::AcqRel),
        disabled_frames: DISABLED_FRAMES.swap(0, Ordering::AcqRel),
        all_slots_off_frames: ALL_SLOTS_OFF_FRAMES.swap(0, Ordering::AcqRel),
        engines,
        sampler_tracks,
    }
}






pub fn slot_source_node_param_idx(slot: usize) -> u32 {
    MOD_PARAM_BASE + slot_source_param_idx(slot) as u32
}

pub fn is_source_param(node_param_idx: u32) -> bool {
    node_param_idx >= MOD_PARAM_BASE
}

pub fn is_envelope_source_param_value(node_param_idx: u32, value: f32) -> bool {
    is_source_param(node_param_idx) && source_type_label(value.round().max(0.0) as usize) == "env"
}

fn sync_labels() -> Vec<String> {
    SyncDivision::ALL
        .iter()
        .map(|division| division.label().to_string())
        .collect()
}

/// Source menu, indexed by the saved `SOURCE_*` value. `key` (keytrack, named
/// as the synths' own keytrack controls are labelled) follows the
/// voice's note, so it is offered only where the modulator has a voice
/// (`ModulatorHost::Voice`): an effect-chain modulator's pitch input is
/// unconnected.
fn source_labels(host: ModulatorHost) -> Vec<String> {
    let last = match host {
        ModulatorHost::Voice => SOURCE_KEYTRACK,
        ModulatorHost::Effect => SOURCE_EXT4,
    };
    (SOURCE_OFF..=last).map(|source| source_type_label(source).to_string()).collect()
}

/// Which graph position a modulator descriptor is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModulatorHost {
    /// Per-voice, fed gate/pitch/trigger by the voice's gatepitch node.
    Voice,
    /// On an effect chain: no gate, no pitch.
    Effect,
}

fn keytrack_curve_labels() -> Vec<String> {
    ["linear", "log", "exp"]
        .iter()
        .map(|label| label.to_string())
        .collect()
}

/// A keytrack setting (`modN_key_*`). These are appended after every other
/// modulator param, so descriptors that keep fixed positions behind the
/// modulator block (the sampler's slice tail) move them to their own end.
pub fn is_keytrack_param_name(name: &str) -> bool {
    source_type_name_from_param_name(name) == Some("key")
}

fn shape_labels() -> Vec<String> {
    ["triangle", "sine", "pulse", "sawtooth"]
        .iter()
        .map(|label| label.to_string())
        .collect()
}









pub fn selected_source_param_indices<F>(
    params: &[ParamDescriptor],
    mut value_for_param: F,
) -> Vec<usize>
where
    F: FnMut(usize, &ParamDescriptor) -> f32,
{
    let sources: Vec<(usize, &str)> = params
        .iter()
        .enumerate()
        .filter(|(_, param)| is_source_param(param.node_param_idx))
        .map(|(idx, param)| (idx, param.name.as_str()))
        .collect();
    selected_source_settings(&sources, |idx| value_for_param(idx, &params[idx]))
}













/// `(first phase, last phase, advancing)` when the input clock's source
/// declared the phase lane a `PhaseRamp` and the increment lane constant for
/// this pass (gatepitch does), so a skipped block can count its bar wraps
/// without reading every frame.
unsafe fn declared_ramp(clock: &BlockTransportClock, nf: usize) -> Option<(f32, f32, bool)> {
    use crate::effects::silence::{input_shape, LaneShape};
    if nf == 0
        || clock.phase_in.is_null()
        || clock.phase_inc_in.is_null()
        || crate::effects::tail_sleep::force_awake(
            crate::effects::tail_sleep::FORCE_REFERENCE_VOICE_CONTROL,
        )
        || input_shape(INPUT_TRANSPORT_BAR_PHASE) != LaneShape::PhaseRamp
        || input_shape(INPUT_TRANSPORT_BAR_PHASE_INC) != LaneShape::Constant
    {
        return None;
    }
    let (first, advancing) = clock.frame(0);
    let (last, _) = clock.frame(nf - 1);
    Some((first, last, advancing))
}

/// Count the wraps of a block this node does not render.
pub(crate) unsafe fn skip_block(bars: &mut BarTracker, clock: &BlockTransportClock, nf: usize) {
    if let Some((first, last, advancing)) = declared_ramp(clock, nf) {
        // What the per-frame loop counts, read off the endpoints: the
        // declared ramp's frames rise except at most one wrap, and the last
        // frame is below the first iff that wrap is in here.
        if advancing {
            if first < bars.prev_bar_phase - 0.5 {
                bars.bar_count += 1.0;
            }
            if last < first {
                bars.bar_count += 1.0;
            }
        }
        bars.prev_bar_phase = last;
        #[cfg(test)]
        idle_fast_path_tests::DECLARED_RAMP_SKIPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    bars.note_frames(clock, nf);
}

fn sync_division_index(division: SyncDivision) -> f32 {
    SyncDivision::ALL
        .iter()
        .position(|candidate| *candidate == division)
        .unwrap_or(0) as f32
}

fn default_source(slot: usize) -> f32 {
    match slot {
        0 => SOURCE_LFO as f32,
        1 => SOURCE_ENV as f32,
        2 => SOURCE_RAND as f32,
        3 => SOURCE_DRIFT as f32,
        _ => SOURCE_OFF as f32,
    }
}

unsafe fn init_param_defaults_with_source<F>(s: *mut f32, mut source_for_slot: F)
where
    F: FnMut(usize) -> f32,
{
    *s.add(PARAM_BPM) = 120.0;
    *s.add(PARAM_TRANSPORT_BAR_PHASE) = 0.0;
    *s.add(PARAM_TRANSPORT_BAR_PHASE_INC) = 0.0;
    *s.add(PARAM_RESET_COUNTER) = 0.0;

    for slot in 0..SLOT_COUNT {
        *s.add(slot_source_param_idx(slot)) = source_for_slot(slot);

        *s.add(slot_param_idx(slot, PARAM_LFO_RATE_HZ)) = match slot {
            1 => 1.7,
            2 => 0.37,
            _ => 5.0,
        };
        *s.add(slot_param_idx(slot, PARAM_LFO_SYNC)) = 0.0;
        *s.add(slot_param_idx(slot, PARAM_LFO_DIV)) = match slot {
            1 => sync_division_index(SyncDivision::Half),
            2 => sync_division_index(SyncDivision::Whole),
            _ => sync_division_index(SyncDivision::Quarter),
        };
        *s.add(slot_param_idx(slot, PARAM_LFO_SHAPE)) = SHAPE_TRIANGLE as f32;
        *s.add(slot_param_idx(slot, PARAM_LFO_PW)) = 0.5;
        *s.add(slot_param_idx(slot, PARAM_LFO_RETRIGGER)) = 0.0;

        *s.add(slot_param_idx(slot, PARAM_ENV_ATTACK_MS)) = 6.0;
        *s.add(slot_param_idx(slot, PARAM_ENV_DECAY_MS)) = 180.0;
        *s.add(slot_param_idx(slot, PARAM_ENV_SUSTAIN)) = 0.55;
        *s.add(slot_param_idx(slot, PARAM_ENV_RELEASE_MS)) = 240.0;

        *s.add(slot_param_idx(slot, PARAM_RAND_RATE_HZ)) = 3.0;
        *s.add(slot_param_idx(slot, PARAM_RAND_SYNC)) = 0.0;
        *s.add(slot_param_idx(slot, PARAM_RAND_DIV)) = sync_division_index(SyncDivision::Whole);
        *s.add(slot_param_idx(slot, PARAM_RAND_SLEW)) = 0.0;

        *s.add(slot_param_idx(slot, PARAM_DRIFT_RATE)) = 0.00035;
        *s.add(slot_param_idx(slot, PARAM_DRIFT_SYNC)) = 0.0;
        *s.add(slot_param_idx(slot, PARAM_DRIFT_DIV)) = sync_division_index(SyncDivision::Whole);

        *s.add(slot_keytrack_param_idx(slot, PARAM_KEYTRACK_CENTER)) = KEYTRACK_CENTER_DEFAULT;
        *s.add(slot_keytrack_param_idx(slot, PARAM_KEYTRACK_RANGE)) = KEYTRACK_RANGE_DEFAULT;
        *s.add(slot_keytrack_param_idx(slot, PARAM_KEYTRACK_CURVE)) = KEYTRACK_CURVE_LINEAR as f32;
    }
}

unsafe fn init_param_defaults(s: *mut f32) {
    init_param_defaults_with_source(s, default_source);
}

unsafe fn init_effect_param_defaults(s: *mut f32) {
    init_param_defaults_with_source(s, |_| SOURCE_OFF as f32);
}

fn push_param(
    out: &mut Vec<ParamDescriptor>,
    name: &str,
    min: f32,
    max: f32,
    default: f32,
    kind: ParamKind,
    scaling: ParamScaling,
    idx: usize,
) {
    out.push(ParamDescriptor {
        name: name.to_string(),
        min,
        max,
        default,
        // Every modulator % param (the envelope sustain) is a stored ratio.
        percent_ratio: kind.unit() == Some("%"),
        kind,
        scaling,
        node_param_idx: MOD_PARAM_BASE + idx as u32,
        node_param_span: 1,
        host_control: None,
        ui_metadata: None,
    });
}

pub fn param_descriptors() -> Vec<ParamDescriptor> {
    param_descriptors_with_default_source(ModulatorHost::Voice, default_source)
}

/// Settings of a modulator kernel embedded in another node that has a note
/// of its own (the Modulator track instrument): every source off until the
/// user picks one, keytrack included.
pub fn embedded_param_descriptors() -> Vec<ParamDescriptor> {
    param_descriptors_with_default_source(ModulatorHost::Voice, |_| SOURCE_OFF as f32)
}

/// Initialise a kernel embedded in another node's state: every source off,
/// transport clock read from the `PARAM_TRANSPORT_BAR_PHASE*` cells.
///
/// # Safety
/// `s` must point at `KERNEL_STATE_SIZE` writable cells.
pub unsafe fn init_embedded_kernel(s: *mut f32, sample_rate: f32) {
    init_state(s, sample_rate);
    *s.add(IDX_TRANSPORT_CLOCK_SOURCE) = TRANSPORT_CLOCK_SOURCE_PARAMS;
    init_effect_param_defaults(s);
}

pub fn effect_param_descriptors() -> Vec<ParamDescriptor> {
    param_descriptors_with_default_source(ModulatorHost::Effect, |_| SOURCE_OFF as f32)
}

fn param_descriptors_with_default_source<F>(host: ModulatorHost, mut source_for_slot: F) -> Vec<ParamDescriptor>
where
    F: FnMut(usize) -> f32,
{
    let mut out = Vec::new();
    let source_labels = source_labels(host);
    let sync_div_labels = sync_labels();
    let shape_labels = shape_labels();

    for slot in 0..SLOT_COUNT {
        let prefix = format!("mod{}", slot + 1);
        push_param(
            &mut out,
            &format!("{prefix}_source"),
            SOURCE_OFF as f32,
            (source_labels.len() - 1) as f32,
            source_for_slot(slot),
            ParamKind::Enum {
                labels: source_labels.clone(),
            },
            ParamScaling::Linear,
            slot_source_param_idx(slot),
        );
        push_param(
            &mut out,
            &format!("{prefix}_lfo_rate"),
            0.01,
            20.0,
            match slot {
                1 => 1.7,
                2 => 0.37,
                _ => 5.0,
            },
            ParamKind::Continuous {
                unit: Some("Hz".to_string()),
            },
            ParamScaling::Exponential,
            slot_param_idx(slot, PARAM_LFO_RATE_HZ),
        );
        push_param(
            &mut out,
            &format!("{prefix}_lfo_sync"),
            0.0,
            1.0,
            0.0,
            ParamKind::Boolean,
            ParamScaling::Linear,
            slot_param_idx(slot, PARAM_LFO_SYNC),
        );
        push_param(
            &mut out,
            &format!("{prefix}_lfo_div"),
            0.0,
            (sync_div_labels.len() - 1) as f32,
            match slot {
                1 => sync_division_index(SyncDivision::Half),
                2 => sync_division_index(SyncDivision::Whole),
                _ => sync_division_index(SyncDivision::Quarter),
            },
            ParamKind::Enum {
                labels: sync_div_labels.clone(),
            },
            ParamScaling::Linear,
            slot_param_idx(slot, PARAM_LFO_DIV),
        );
        push_param(
            &mut out,
            &format!("{prefix}_lfo_shape"),
            0.0,
            (shape_labels.len() - 1) as f32,
            0.0,
            ParamKind::Enum {
                labels: shape_labels.clone(),
            },
            ParamScaling::Linear,
            slot_param_idx(slot, PARAM_LFO_SHAPE),
        );
        push_param(
            &mut out,
            &format!("{prefix}_lfo_pw"),
            0.05,
            0.95,
            0.5,
            ParamKind::Continuous { unit: None },
            ParamScaling::Linear,
            slot_param_idx(slot, PARAM_LFO_PW),
        );
        push_param(
            &mut out,
            &format!("{prefix}_lfo_retrigger"),
            0.0,
            1.0,
            0.0,
            ParamKind::Boolean,
            ParamScaling::Linear,
            slot_param_idx(slot, PARAM_LFO_RETRIGGER),
        );

        for (suffix, offset, min, max, default, unit, scaling) in [
            (
                "env_attack",
                PARAM_ENV_ATTACK_MS,
                1.0,
                ENV_TIME_MAX_MS,
                6.0,
                Some("ms"),
                ParamScaling::Exponential,
            ),
            (
                "env_decay",
                PARAM_ENV_DECAY_MS,
                5.0,
                ENV_TIME_MAX_MS,
                180.0,
                Some("ms"),
                ParamScaling::Exponential,
            ),
            (
                "env_sustain",
                PARAM_ENV_SUSTAIN,
                0.0,
                1.0,
                0.55,
                Some("%"),
                ParamScaling::Linear,
            ),
            (
                "env_release",
                PARAM_ENV_RELEASE_MS,
                5.0,
                ENV_TIME_MAX_MS,
                240.0,
                Some("ms"),
                ParamScaling::Exponential,
            ),
        ] {
            push_param(
                &mut out,
                &format!("{prefix}_{suffix}"),
                min,
                max,
                default,
                ParamKind::Continuous {
                    unit: unit.map(str::to_string),
                },
                scaling,
                slot_param_idx(slot, offset),
            );
        }

        push_param(
            &mut out,
            &format!("{prefix}_rand_rate"),
            0.05,
            20.0,
            3.0,
            ParamKind::Continuous {
                unit: Some("Hz".to_string()),
            },
            ParamScaling::Exponential,
            slot_param_idx(slot, PARAM_RAND_RATE_HZ),
        );
        push_param(
            &mut out,
            &format!("{prefix}_rand_sync"),
            0.0,
            1.0,
            0.0,
            ParamKind::Boolean,
            ParamScaling::Linear,
            slot_param_idx(slot, PARAM_RAND_SYNC),
        );
        push_param(
            &mut out,
            &format!("{prefix}_rand_div"),
            0.0,
            (sync_div_labels.len() - 1) as f32,
            sync_division_index(SyncDivision::Whole),
            ParamKind::Enum {
                labels: sync_div_labels.clone(),
            },
            ParamScaling::Linear,
            slot_param_idx(slot, PARAM_RAND_DIV),
        );
        push_param(
            &mut out,
            &format!("{prefix}_rand_slew"),
            0.0,
            0.999,
            0.0,
            ParamKind::Continuous { unit: None },
            ParamScaling::Linear,
            slot_param_idx(slot, PARAM_RAND_SLEW),
        );

        push_param(
            &mut out,
            &format!("{prefix}_drift_rate"),
            DRIFT_RATE_MIN_HZ,
            DRIFT_RATE_MAX_HZ,
            0.5,
            ParamKind::Continuous {
                unit: Some("Hz".to_string()),
            },
            ParamScaling::Exponential,
            slot_param_idx(slot, PARAM_DRIFT_RATE),
        );
        push_param(
            &mut out,
            &format!("{prefix}_drift_sync"),
            0.0,
            1.0,
            0.0,
            ParamKind::Boolean,
            ParamScaling::Linear,
            slot_param_idx(slot, PARAM_DRIFT_SYNC),
        );
        push_param(
            &mut out,
            &format!("{prefix}_drift_div"),
            0.0,
            (sync_div_labels.len() - 1) as f32,
            sync_division_index(SyncDivision::Whole),
            ParamKind::Enum {
                labels: sync_div_labels.clone(),
            },
            ParamScaling::Linear,
            slot_param_idx(slot, PARAM_DRIFT_DIV),
        );
    }

    // Appended after the slot block; see `PARAM_LFO_PHASE_BASE`.
    for slot in 0..SLOT_COUNT {
        push_param(
            &mut out,
            &format!("mod{}_lfo_phase", slot + 1),
            0.0,
            360.0,
            0.0,
            ParamKind::Continuous {
                unit: Some("°".to_string()),
            },
            ParamScaling::Linear,
            slot_lfo_phase_param_idx(slot),
        );
    }

    // Keytrack settings, voices only (see `source_labels`). Last on purpose:
    // effect descriptors append their depth lanes right after this block and
    // restore saved values by position, so the effect layout must not grow.
    if host == ModulatorHost::Voice {
        for slot in 0..SLOT_COUNT {
            let prefix = format!("mod{}", slot + 1);
            push_param(
                &mut out,
                &format!("{prefix}_key_center"),
                0.0,
                127.0,
                KEYTRACK_CENTER_DEFAULT,
                ParamKind::Continuous {
                    unit: Some("note".to_string()),
                },
                ParamScaling::Linear,
                slot_keytrack_param_idx(slot, PARAM_KEYTRACK_CENTER),
            );
            push_param(
                &mut out,
                &format!("{prefix}_key_range"),
                KEYTRACK_RANGE_MIN,
                KEYTRACK_RANGE_MAX,
                KEYTRACK_RANGE_DEFAULT,
                ParamKind::Continuous {
                    unit: Some("st".to_string()),
                },
                ParamScaling::Linear,
                slot_keytrack_param_idx(slot, PARAM_KEYTRACK_RANGE),
            );
            push_param(
                &mut out,
                &format!("{prefix}_key_curve"),
                0.0,
                KEYTRACK_CURVE_EXP as f32,
                KEYTRACK_CURVE_LINEAR as f32,
                ParamKind::Enum {
                    labels: keytrack_curve_labels(),
                },
                ParamScaling::Linear,
                slot_keytrack_param_idx(slot, PARAM_KEYTRACK_CURVE),
            );
        }
    }

    out
}

pub fn ui_param_descriptors() -> Vec<ParamDescriptor> {
    param_descriptors()
}

unsafe fn init_identity(s: *mut f32, initial_state: *const c_void) {
    *s.add(IDX_CUSTOM_ENGINE_ID) = UNBOUND_CUSTOM_ENGINE;
    *s.add(IDX_CUSTOM_VOICE_IDX) = UNBOUND_CUSTOM_ENGINE;
    *s.add(IDX_SAMPLER_TRACK_IDX) = UNBOUND_CUSTOM_ENGINE;
    *s.add(IDX_SAMPLER_VOICE_IDX) = UNBOUND_CUSTOM_ENGINE;
    *s.add(IDX_TRANSPORT_CLOCK_SOURCE) = TRANSPORT_CLOCK_SOURCE_PARAMS;
    *s.add(IDX_EVENT_SLICE_START) = 0.0;
    *s.add(IDX_PREV_BAR_PHASE) = 0.0;
    *s.add(IDX_BAR_COUNT) = 0.0;

    if initial_state.is_null() {
        return;
    }

    let initial = &*(initial_state as *const VoiceModulatorInitialState);
    *s.add(IDX_TRANSPORT_CLOCK_SOURCE) = if initial.transport_clock_source != 0 {
        TRANSPORT_CLOCK_SOURCE_INPUT
    } else {
        TRANSPORT_CLOCK_SOURCE_PARAMS
    };
    if initial.custom_engine_id != u32::MAX && initial.custom_voice_idx != u32::MAX {
        *s.add(IDX_CUSTOM_ENGINE_ID) = initial.custom_engine_id as f32;
        *s.add(IDX_CUSTOM_VOICE_IDX) = initial.custom_voice_idx as f32;
    }
    if initial.sampler_track_idx != u32::MAX && initial.sampler_voice_idx != u32::MAX {
        *s.add(IDX_SAMPLER_TRACK_IDX) = initial.sampler_track_idx as f32;
        *s.add(IDX_SAMPLER_VOICE_IDX) = initial.sampler_voice_idx as f32;
    }
}

unsafe extern "C" fn voice_modulator_init(
    state: *mut c_void,
    sample_rate: c_int,
    _max_block: c_int,
    initial_state: *const c_void,
) {
    let s = state as *mut f32;
    for i in 0..STATE_SIZE {
        *s.add(i) = 0.0;
    }
    for slot in 0..SLOT_COUNT {
        *s.add(slot_state_idx(slot, IDX_RNG)) = 0x1234_5678u32.wrapping_add(slot as u32) as f32;
    }
    *s.add(IDX_SAMPLE_RATE) = sample_rate as f32;
    init_identity(s, initial_state);
    init_param_defaults(s);
}

unsafe extern "C" fn effect_modulator_init(
    state: *mut c_void,
    sample_rate: c_int,
    _max_block: c_int,
    initial_state: *const c_void,
) {
    let s = state as *mut f32;
    for i in 0..STATE_SIZE {
        *s.add(i) = 0.0;
    }
    for slot in 0..SLOT_COUNT {
        *s.add(slot_state_idx(slot, IDX_RNG)) = 0x1234_5678u32.wrapping_add(slot as u32) as f32;
    }
    *s.add(IDX_SAMPLE_RATE) = sample_rate as f32;
    init_identity(s, initial_state);
    init_effect_param_defaults(s);
}

unsafe extern "C" fn voice_modulator_begin_event_slice(
    state: *mut c_void,
    _block_serial: u64,
    slice_start: c_int,
    _slice_nframes: c_int,
) {
    let s = state as *mut f32;
    *s.add(IDX_EVENT_SLICE_START) = slice_start.max(0) as f32;
}

unsafe fn clear_outputs(lanes: &OutputLanes, out: *const *mut f32, nf: usize) {
    for slot in 0..NUM_OUTPUTS {
        clear_output_slot(lanes, out, slot, nf);
    }
}

unsafe fn clear_output_slot(lanes: &OutputLanes, out: *const *mut f32, slot: usize, nf: usize) {
    if out.is_null() || slot >= NUM_OUTPUTS {
        return;
    }
    let out_slot = *out.add(slot);
    if out_slot.is_null() {
        return;
    }
    lanes.fill(slot, std::slice::from_raw_parts_mut(out_slot, nf), 0.0);
    crate::effects::silence::declare_port(slot);
}



unsafe fn clear_output_frame(out: *const *mut f32, frame: usize) {
    if out.is_null() {
        return;
    }
    for slot in 0..NUM_OUTPUTS {
        let out_slot = *out.add(slot);
        if !out_slot.is_null() {
            *out_slot.add(frame) = 0.0;
        }
    }
}

unsafe fn gate_timeline_has_activity(
    gate_in: *const f32,
    trigger_in: *const f32,
    nf: usize,
    prev_gate: f32,
) -> bool {
    if prev_gate > 0.5 {
        return true;
    }
    if gate_in.is_null() || trigger_in.is_null() {
        return false;
    }
    if nf > 0 && gate_and_trigger_declared_constant() {
        #[cfg(test)]
        idle_fast_path_tests::DECLARED_GATE_CHECKS.fetch_add(1, Ordering::Relaxed);
        return (*gate_in).clamp(0.0, 1.0) > 0.5 || (*trigger_in).max(0.0) > 0.5;
    }
    for i in 0..nf {
        if (*gate_in.add(i)).clamp(0.0, 1.0) > 0.5 || (*trigger_in.add(i)).max(0.0) > 0.5 {
            return true;
        }
    }
    false
}

/// Gatepitch declared this pass's gate and trigger lanes constant (no event
/// in the block), so frame 0 stands for every frame.
fn gate_and_trigger_declared_constant() -> bool {
    use crate::effects::silence::{input_shape, LaneShape};
    !crate::effects::tail_sleep::force_awake(crate::effects::tail_sleep::FORCE_REFERENCE_VOICE_CONTROL)
        && input_shape(INPUT_GATE) == LaneShape::Constant
        && input_shape(INPUT_TRIGGER) == LaneShape::Constant
}

/// The `modN_source` value selecting ext input `ext` (1-4).
pub fn ext_source_value(ext: usize) -> f32 {
    ext_source(ext) as f32
}

fn engine_ext_claims(engine_id: usize) -> [Option<usize>; SLOT_COUNT] {
    let packed = CUSTOM_ENGINE_EXT_CLAIMS
        .get(engine_id)
        .map_or(0, |cell| cell.load(Ordering::Acquire));
    std::array::from_fn(|slot| match (packed >> (4 * slot)) & 0xf {
        0 => None,
        ext => Some(ext as usize),
    })
}


unsafe fn custom_engine_identity(s: *const f32) -> Option<(usize, usize)> {
    let engine_id = *s.add(IDX_CUSTOM_ENGINE_ID);
    if engine_id < 0.0 {
        return None;
    }
    let voice_idx = *s.add(IDX_CUSTOM_VOICE_IDX);
    if voice_idx < 0.0 {
        return None;
    }

    Some((engine_id as usize, voice_idx as usize))
}

unsafe fn sampler_identity(s: *const f32) -> Option<(usize, usize)> {
    let track_idx = *s.add(IDX_SAMPLER_TRACK_IDX);
    if track_idx < 0.0 {
        return None;
    }
    let voice_idx = *s.add(IDX_SAMPLER_VOICE_IDX);
    if voice_idx < 0.0 {
        return None;
    }

    Some((track_idx as usize, voice_idx as usize))
}

// ── Slot leases ──
//
// A custom-engine voice modulator only renders a slot while some depth lane of
// that slot is nonzero in its own synth voice. The check reads the synth's
// param cells directly at the start of every process call (one per event
// slice), so defaults, p-locks, key locks, macros and process writes all
// count the moment they land, with no host-side bookkeeping. An unleased
// slot outputs zero and holds its state; the synth multiplies that output by
// a zero depth anyway. Slots without a published table stay leased.

/// Depth lanes one engine can publish. More lanes, or a lane spanning several
/// cells, leases its slot permanently.
const MAX_LEASE_LANES: usize = 64;
const LEASE_LANE_SLOT_SHIFT: u32 = 24;
const LEASE_LANE_CELL_MASK: u32 = (1 << LEASE_LANE_SLOT_SHIFT) - 1;
const ALL_SLOTS_LEASED: u8 = (1 << SLOT_COUNT) - 1;
const MAX_LEASE_VOICES: usize = crate::audio::MAX_VOICES;

extern "C" {
    fn ap_graph_node_state(logical_id: u64, out_slots: *mut c_int) -> *const f32;
}

struct EngineModLease {
    /// Seqlock: odd while the host rewrites the table.
    seq: AtomicU32,
    known: AtomicBool,
    /// Slots leased regardless of lane values.
    always: AtomicU32,
    lane_count: AtomicU32,
    /// `(slot << LEASE_LANE_SLOT_SHIFT) | synth state cell`, slot zero-based.
    lanes: [AtomicU32; MAX_LEASE_LANES],
    synth_ids: [AtomicU64; MAX_LEASE_VOICES],
}

static ENGINE_MOD_LEASES: [EngineModLease; MAX_INSTRUMENT_ENGINES] = {
    #[allow(clippy::declare_interior_mutable_const)]
    const LANE: AtomicU32 = AtomicU32::new(0);
    #[allow(clippy::declare_interior_mutable_const)]
    const SYNTH: AtomicU64 = AtomicU64::new(0);
    #[allow(clippy::declare_interior_mutable_const)]
    const INIT: EngineModLease = EngineModLease {
        seq: AtomicU32::new(0),
        known: AtomicBool::new(false),
        always: AtomicU32::new(0),
        lane_count: AtomicU32::new(0),
        lanes: [LANE; MAX_LEASE_LANES],
        synth_ids: [SYNTH; MAX_LEASE_VOICES],
    };
    [INIT; MAX_INSTRUMENT_ENGINES]
};

/// One modulation depth lane: `slot` is one-based as in the DGen manifest,
/// `state_idx` the synth node state cell holding its depth.
#[derive(Clone, Copy, Debug)]
pub struct ModLeaseLane {
    pub slot: usize,
    pub state_idx: usize,
    pub span: usize,
}

/// Publish (or with `lanes: None`, withdraw) an engine's lease table. Call
/// after the synth node ids are final; a withdrawn table leases every slot.
pub fn publish_engine_mod_lease(engine_id: usize, synth_ids: &[i32], lanes: Option<&[ModLeaseLane]>) {
    let Some(lease) = ENGINE_MOD_LEASES.get(engine_id) else {
        return;
    };
    lease.seq.fetch_add(1, Ordering::AcqRel);
    std::sync::atomic::fence(Ordering::Release);
    lease.known.store(lanes.is_some(), Ordering::Relaxed);
    let mut always = 0u32;
    let mut count = 0usize;
    for lane in lanes.unwrap_or(&[]) {
        if !(1..=SLOT_COUNT).contains(&lane.slot) {
            continue;
        }
        let slot = lane.slot - 1;
        if lane.span != 1 || lane.state_idx > LEASE_LANE_CELL_MASK as usize || count == MAX_LEASE_LANES {
            always |= 1 << slot;
            continue;
        }
        lease.lanes[count].store(
            ((slot as u32) << LEASE_LANE_SLOT_SHIFT) | lane.state_idx as u32,
            Ordering::Relaxed,
        );
        count += 1;
    }
    lease.always.store(always, Ordering::Relaxed);
    lease.lane_count.store(count as u32, Ordering::Relaxed);
    for (voice, synth) in lease.synth_ids.iter().enumerate() {
        let id = synth_ids.get(voice).copied().unwrap_or(0).max(0) as u64;
        synth.store(id, Ordering::Relaxed);
    }
    lease.seq.fetch_add(1, Ordering::Release);
}

/// Slots of this voice with a nonzero depth lane, as a bitmask.
unsafe fn leased_slots(engine_id: usize, voice_idx: usize) -> u8 {
    let (Some(lease), true) = (ENGINE_MOD_LEASES.get(engine_id), voice_idx < MAX_LEASE_VOICES) else {
        return ALL_SLOTS_LEASED;
    };
    let seq = lease.seq.load(Ordering::Acquire);
    if seq & 1 == 1 || !lease.known.load(Ordering::Relaxed) {
        return ALL_SLOTS_LEASED;
    }
    let synth_id = lease.synth_ids[voice_idx].load(Ordering::Relaxed);
    let mut slots: c_int = 0;
    let memory = if synth_id == 0 {
        std::ptr::null()
    } else {
        ap_graph_node_state(synth_id, &mut slots)
    };
    if memory.is_null() {
        return ALL_SLOTS_LEASED;
    }
    let mut mask = lease.always.load(Ordering::Relaxed) as u8;
    let count = (lease.lane_count.load(Ordering::Relaxed) as usize).min(MAX_LEASE_LANES);
    for lane in &lease.lanes[..count] {
        let lane = lane.load(Ordering::Relaxed);
        let cell = (lane & LEASE_LANE_CELL_MASK) as usize;
        if cell >= slots.max(0) as usize {
            return ALL_SLOTS_LEASED;
        }
        if *memory.add(cell) != 0.0 {
            mask |= 1 << (lane >> LEASE_LANE_SLOT_SHIFT);
        }
    }
    std::sync::atomic::fence(Ordering::Acquire);
    if lease.seq.load(Ordering::Relaxed) != seq {
        return ALL_SLOTS_LEASED;
    }
    mask & ALL_SLOTS_LEASED
}

fn sampler_voice_is_active(track_idx: usize, voice_idx: usize) -> bool {
    if track_idx >= MAX_SAMPLER_POOLS || voice_idx >= 64 {
        return false;
    }
    let mask = SAMPLER_ACTIVE_MASKS[track_idx].load(Ordering::Acquire);
    (mask & (1u64 << voice_idx)) != 0
}

fn record_disabled_custom_skip(engine_id: usize, nf: usize) {
    if !PROCESS_STATS_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    PROCESS_CALLS.fetch_add(1, Ordering::Relaxed);
    DISABLED_CUSTOM_SKIPS.fetch_add(1, Ordering::Relaxed);
    DISABLED_FRAMES.fetch_add(nf as u64, Ordering::Relaxed);
    if engine_id < MAX_INSTRUMENT_ENGINES {
        CUSTOM_ENGINE_CALLS[engine_id].fetch_add(1, Ordering::Relaxed);
        CUSTOM_ENGINE_DISABLED_SKIPS[engine_id].fetch_add(1, Ordering::Relaxed);
        CUSTOM_ENGINE_DISABLED_FRAMES[engine_id].fetch_add(nf as u64, Ordering::Relaxed);
    }
}

fn record_disabled_sampler_skip(track_idx: usize, nf: usize) {
    if !PROCESS_STATS_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    PROCESS_CALLS.fetch_add(1, Ordering::Relaxed);
    DISABLED_SAMPLER_SKIPS.fetch_add(1, Ordering::Relaxed);
    DISABLED_FRAMES.fetch_add(nf as u64, Ordering::Relaxed);
    if track_idx < MAX_SAMPLER_POOLS {
        SAMPLER_TRACK_CALLS[track_idx].fetch_add(1, Ordering::Relaxed);
        SAMPLER_TRACK_DISABLED_SKIPS[track_idx].fetch_add(1, Ordering::Relaxed);
        SAMPLER_TRACK_DISABLED_FRAMES[track_idx].fetch_add(nf as u64, Ordering::Relaxed);
    }
}

fn record_all_slots_off(nf: usize) {
    if !PROCESS_STATS_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    PROCESS_CALLS.fetch_add(1, Ordering::Relaxed);
    ALL_SLOTS_OFF_CALLS.fetch_add(1, Ordering::Relaxed);
    ALL_SLOTS_OFF_FRAMES.fetch_add(nf as u64, Ordering::Relaxed);
}

fn record_rendered_call(
    custom_identity: Option<(usize, usize)>,
    sampler_identity: Option<(usize, usize)>,
    nf: usize,
) {
    if !PROCESS_STATS_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    PROCESS_CALLS.fetch_add(1, Ordering::Relaxed);
    RENDERED_CALLS.fetch_add(1, Ordering::Relaxed);
    RENDERED_FRAMES.fetch_add(nf as u64, Ordering::Relaxed);

    if let Some((engine_id, _)) = custom_identity {
        if engine_id < MAX_INSTRUMENT_ENGINES {
            CUSTOM_ENGINE_CALLS[engine_id].fetch_add(1, Ordering::Relaxed);
            CUSTOM_ENGINE_RENDERED_CALLS[engine_id].fetch_add(1, Ordering::Relaxed);
            CUSTOM_ENGINE_RENDERED_FRAMES[engine_id].fetch_add(nf as u64, Ordering::Relaxed);
        }
    } else if let Some((track_idx, _)) = sampler_identity {
        if track_idx < MAX_SAMPLER_POOLS {
            SAMPLER_TRACK_CALLS[track_idx].fetch_add(1, Ordering::Relaxed);
            SAMPLER_TRACK_RENDERED_CALLS[track_idx].fetch_add(1, Ordering::Relaxed);
            SAMPLER_TRACK_RENDERED_FRAMES[track_idx].fetch_add(nf as u64, Ordering::Relaxed);
        }
    } else {
        UNBOUND_RENDERED_CALLS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Per-sample reference renderer. Production renders a whole block per slot
/// in `render_slot_block`; the equivalence test pins the two bit-for-bit.
#[cfg(test)]
unsafe fn render_slot(
    s: *mut f32,
    ext_inputs: &[*mut f32; EXT_INPUT_COUNT],
    slot: usize,
    source: usize,
    frame: usize,
    gate: f32,
    note_on: bool,
    pitch_hz: f32,
    sample_rate: f32,
    bpm: f32,
    transport_bar_phase: f32,
    transport_clock_advancing: bool,
    bar_count: f32,
) -> f32 {
    if source == SOURCE_OFF {
        return 0.0;
    }
    if source == SOURCE_KEYTRACK {
        return slot_keytrack_value(s, slot, pitch_hz);
    }
    if (SOURCE_EXT1..=SOURCE_EXT4).contains(&source) {
        let ext_idx = source - SOURCE_EXT1;
        let ptr = ext_inputs[ext_idx];
        return if ptr.is_null() {
            0.0
        } else {
            (*ptr.add(frame)).clamp(0.0, 1.0)
        };
    }

    let mut rng_state = *s.add(slot_state_idx(slot, IDX_RNG)) as u32;
    if rng_state == 0 {
        rng_state = 0x1234_5678u32.wrapping_add(slot as u32);
    }

    let out = match source {
        SOURCE_LFO => {
            let mut phase = *s.add(slot_state_idx(slot, IDX_LFO_PHASE));
            let sync = *s.add(slot_param_idx(slot, PARAM_LFO_SYNC)) > 0.5;
            if sync && transport_clock_advancing {
                let bar_derived = synced_phase_from_bar_phase(
                    (*s.add(slot_param_idx(slot, PARAM_LFO_DIV))).round() as usize,
                    transport_bar_phase,
                    bar_count,
                );
                phase = if *s.add(slot_param_idx(slot, PARAM_LFO_RETRIGGER)) > 0.5 {
                    if note_on {
                        *s.add(slot_state_idx(slot, IDX_LFO_SYNC_ANCHOR)) = bar_derived;
                    }
                    normalize_phase(bar_derived - *s.add(slot_state_idx(slot, IDX_LFO_SYNC_ANCHOR)))
                } else {
                    bar_derived
                };
            } else {
                if note_on && *s.add(slot_param_idx(slot, PARAM_LFO_RETRIGGER)) > 0.5 {
                    phase = 0.0;
                }
                let rate = if sync {
                    synced_rate_hz(
                        (*s.add(slot_param_idx(slot, PARAM_LFO_DIV))).round() as usize,
                        bpm,
                    )
                } else {
                    (*s.add(slot_param_idx(slot, PARAM_LFO_RATE_HZ))).clamp(0.01, 20.0)
                };
                phase = normalize_phase(phase + rate / sample_rate);
            }
            *s.add(slot_state_idx(slot, IDX_LFO_PHASE)) = phase;
            let shape = (*s.add(slot_param_idx(slot, PARAM_LFO_SHAPE))).round() as usize;
            let pw = (*s.add(slot_param_idx(slot, PARAM_LFO_PW))).clamp(0.05, 0.95);
            let effective = lfo_effective_phase(phase, *s.add(slot_lfo_phase_param_idx(slot)));
            bipolar_to_unipolar(shape_value(shape, effective, pw))
        }
        SOURCE_ENV => {
            let mut env = *s.add(slot_state_idx(slot, IDX_ENV));
            let mut stage = *s.add(slot_state_idx(slot, IDX_ENV_STAGE));
            if note_on {
                env = 0.0;
                stage = ENV_STAGE_ATTACK;
            }
            if gate <= 0.5 && stage != ENV_STAGE_IDLE && stage != ENV_STAGE_RELEASE {
                stage = ENV_STAGE_RELEASE;
            }
            let attack = 1.0
                / ((*s.add(slot_param_idx(slot, PARAM_ENV_ATTACK_MS))).clamp(1.0, ENV_TIME_MAX_MS)
                    * 0.001
                    * sample_rate);
            let decay = 1.0
                / ((*s.add(slot_param_idx(slot, PARAM_ENV_DECAY_MS))).clamp(5.0, ENV_TIME_MAX_MS)
                    * 0.001
                    * sample_rate);
            let sustain = (*s.add(slot_param_idx(slot, PARAM_ENV_SUSTAIN))).clamp(0.0, 1.0);
            let release = 1.0
                / ((*s.add(slot_param_idx(slot, PARAM_ENV_RELEASE_MS))).clamp(5.0, ENV_TIME_MAX_MS)
                    * 0.001
                    * sample_rate);

            if stage == ENV_STAGE_ATTACK {
                env = (env + attack).min(1.0);
                if env >= 0.999 {
                    env = 1.0;
                    stage = ENV_STAGE_DECAY;
                }
            } else if stage == ENV_STAGE_DECAY {
                env += (sustain - env) * decay;
                if (env - sustain).abs() <= 0.001 {
                    env = sustain;
                    stage = if gate > 0.5 {
                        ENV_STAGE_SUSTAIN
                    } else {
                        ENV_STAGE_RELEASE
                    };
                }
            } else if stage == ENV_STAGE_SUSTAIN {
                env = sustain;
                if gate <= 0.5 {
                    stage = ENV_STAGE_RELEASE;
                }
            } else if stage == ENV_STAGE_RELEASE {
                env += (0.0 - env) * release;
                if env <= 0.0005 {
                    env = 0.0;
                    stage = ENV_STAGE_IDLE;
                }
            }
            env = env.clamp(0.0, 1.0);
            *s.add(slot_state_idx(slot, IDX_ENV)) = env;
            *s.add(slot_state_idx(slot, IDX_ENV_STAGE)) = stage;
            env
        }
        SOURCE_RAND => {
            let mut phase = *s.add(slot_state_idx(slot, IDX_RAND_PHASE));
            let mut hold = *s.add(slot_state_idx(slot, IDX_RAND_HOLD));
            let mut smooth = *s.add(slot_state_idx(slot, IDX_RAND_SMOOTH));
            if note_on {
                hold = next_rand(&mut rng_state);
            }
            let rate = if *s.add(slot_param_idx(slot, PARAM_RAND_SYNC)) > 0.5 {
                synced_rate_hz(
                    (*s.add(slot_param_idx(slot, PARAM_RAND_DIV))).round() as usize,
                    bpm,
                )
            } else {
                (*s.add(slot_param_idx(slot, PARAM_RAND_RATE_HZ))).clamp(0.01, 20.0)
            };
            let prev_phase = phase;
            phase = (phase + rate / sample_rate).fract();
            if phase < prev_phase {
                hold = next_rand(&mut rng_state);
            }
            let slew = (*s.add(slot_param_idx(slot, PARAM_RAND_SLEW))).clamp(0.0, 0.999);
            smooth += (hold - smooth) * (1.0 - slew);
            *s.add(slot_state_idx(slot, IDX_RAND_PHASE)) = phase;
            *s.add(slot_state_idx(slot, IDX_RAND_HOLD)) = hold;
            *s.add(slot_state_idx(slot, IDX_RAND_SMOOTH)) = smooth;
            bipolar_to_unipolar(smooth)
        }
        SOURCE_DRIFT => {
            let mut from = *s.add(slot_state_idx(slot, IDX_DRIFT));
            let mut target = *s.add(slot_state_idx(slot, IDX_DRIFT_TARGET));
            let mut phase = *s.add(slot_state_idx(slot, IDX_DRIFT_PHASE));
            let rate = if *s.add(slot_param_idx(slot, PARAM_DRIFT_SYNC)) > 0.5 {
                synced_rate_hz(
                    (*s.add(slot_param_idx(slot, PARAM_DRIFT_DIV))).round() as usize,
                    bpm,
                )
            } else {
                (*s.add(slot_param_idx(slot, PARAM_DRIFT_RATE)))
                    .clamp(DRIFT_RATE_MIN_HZ, DRIFT_RATE_MAX_HZ)
            };
            phase += rate / sample_rate;
            if phase >= 1.0 {
                phase = normalize_phase(phase);
                from = target;
                target = next_rand(&mut rng_state);
            }
            let value = drift_value(from, target, phase);
            *s.add(slot_state_idx(slot, IDX_DRIFT)) = from;
            *s.add(slot_state_idx(slot, IDX_DRIFT_TARGET)) = target;
            *s.add(slot_state_idx(slot, IDX_DRIFT_PHASE)) = phase;
            bipolar_to_unipolar(value)
        }
        _ => 0.0,
    };

    *s.add(slot_state_idx(slot, IDX_RNG)) = rng_state as f32;
    out.clamp(0.0, 1.0)
}

unsafe extern "C" fn voice_modulator_process(
    inp: *const *mut f32,
    out: *const *mut f32,
    nframes: c_int,
    state: *mut c_void,
    _buffers: *mut c_void,
) {
    let nf = nframes as usize;
    let s = state as *mut f32;
    let lanes = OutputLanes::begin(s.add(OUTPUT_LANE_CACHE));

    let custom_identity = custom_engine_identity(s);
    let sampler_identity = sampler_identity(s);

    let gate_in = *inp.add(INPUT_GATE);
    let trigger_in = *inp.add(INPUT_TRIGGER);
    let pitch_in = *inp.add(INPUT_PITCH);
    let transport_bar_phase_in = *inp.add(INPUT_TRANSPORT_BAR_PHASE);
    let transport_bar_phase_inc_in = *inp.add(INPUT_TRANSPORT_BAR_PHASE_INC);
    let ext_inputs = [
        *inp.add(INPUT_EXT_BASE),
        *inp.add(INPUT_EXT_BASE + 1),
        *inp.add(INPUT_EXT_BASE + 2),
        *inp.add(INPUT_EXT_BASE + 3),
    ];

    let mut prev_gate = *s.add(IDX_PREV_GATE);
    let mut last_reset_counter = *s.add(IDX_LAST_RESET_COUNTER);
    let sample_rate = (*s.add(IDX_SAMPLE_RATE)).max(1.0);
    let bpm = (*s.add(PARAM_BPM)).clamp(20.0, 400.0);
    let reset_counter = *s.add(PARAM_RESET_COUNTER);
    let transport_clock_source = *s.add(IDX_TRANSPORT_CLOCK_SOURCE);
    let clock = BlockTransportClock {
        phase_in: if transport_clock_source > 0.5 {
            transport_bar_phase_in
        } else {
            std::ptr::null()
        },
        phase_inc_in: if transport_clock_source > 0.5 {
            transport_bar_phase_inc_in
        } else {
            std::ptr::null()
        },
        param_phase: *s.add(PARAM_TRANSPORT_BAR_PHASE),
        param_phase_inc: *s.add(PARAM_TRANSPORT_BAR_PHASE_INC),
        event_slice_start: (*s.add(IDX_EVENT_SLICE_START)).max(0.0) as usize,
    };
    let mut bars = BarTracker::load(s);

    // The reset and the bar counter run before every early return so idle
    // blocks still count the bar wraps that pass through them.
    if reset_counter != last_reset_counter {
        reset_slot_cycles(s);
        if nf > 0 {
            bars.reset(clock.frame(0).0);
        } else {
            bars.reset(0.0);
        }
        last_reset_counter = reset_counter;
    }

    if let Some((engine_id, voice_idx)) = custom_identity {
        if !crate::lisp_host::dgen_engine_voice_runs(engine_id, voice_idx) {
            record_disabled_custom_skip(engine_id, nf);
            clear_outputs(&lanes, out, nf);
            publish_slot_display_values(s, out, nf);
            skip_block(&mut bars, &clock, nf);
            bars.store(s);
            *s.add(IDX_LAST_RESET_COUNTER) = last_reset_counter;
            return;
        }
    }

    if let Some((track_idx, voice_idx)) = sampler_identity {
        let sampler_active = sampler_voice_is_active(track_idx, voice_idx);
        if !sampler_active && !gate_timeline_has_activity(gate_in, trigger_in, nf, prev_gate) {
            record_disabled_sampler_skip(track_idx, nf);
            clear_outputs(&lanes, out, nf);
            publish_slot_display_values(s, out, nf);
            skip_block(&mut bars, &clock, nf);
            bars.store(s);
            *s.add(IDX_LAST_RESET_COUNTER) = last_reset_counter;
            return;
        }
    }

    let slot_sources = match custom_identity {
        Some((engine_id, voice_idx)) => effective_sources(
            s,
            &engine_ext_claims(engine_id),
            leased_slots(engine_id, voice_idx),
        ),
        None => std::array::from_fn(|slot| slot_source(s, slot)),
    };
    if slot_sources.iter().all(|source| *source == SOURCE_OFF) {
        record_all_slots_off(nf);
        clear_outputs(&lanes, out, nf);
        // The depth lanes and `__dgen_mod_active__` stay set when a source is
        // switched to Off, so the host keeps reading the display tail. Publish
        // the just-zeroed outputs or the visualizer freezes at the last
        // pre-Off value while the DSP renders the base (eseq-dtx.13).
        publish_slot_display_values(s, out, nf);
        if nf > 0 && !gate_in.is_null() {
            *s.add(IDX_PREV_GATE) = (*gate_in.add(nf - 1)).clamp(0.0, 1.0);
        }
        skip_block(&mut bars, &clock, nf);
        bars.store(s);
        *s.add(IDX_LAST_RESET_COUNTER) = last_reset_counter;
        return;
    }
    record_rendered_call(custom_identity, sampler_identity, nf);

    for (slot, source) in slot_sources.iter().copied().enumerate() {
        if source == SOURCE_OFF {
            clear_output_slot(&lanes, out, slot, nf);
        }
    }

    let mut sampler_voice_started = sampler_identity.is_none() || prev_gate > 0.5;
    #[cfg(test)]
    let render_frames = if tests::REFERENCE_RENDER.with(|reference| reference.get()) {
        render_frames_reference
    } else {
        render_frames
    };
    render_frames(
        s,
        out,
        &ext_inputs,
        &slot_sources,
        gate_in,
        trigger_in,
        pitch_in,
        &clock,
        &mut bars,
        &mut prev_gate,
        &mut sampler_voice_started,
        sampler_identity.is_some(),
        nf,
        sample_rate,
        bpm,
    );
    for (slot, source) in slot_sources.iter().enumerate() {
        if *source != SOURCE_OFF {
            lanes.written(slot);
        }
    }

    *s.add(IDX_PREV_GATE) = prev_gate;
    bars.store(s);
    *s.add(IDX_LAST_RESET_COUNTER) = last_reset_counter;
    publish_slot_display_values(s, out, nf);
}







/// Frame-major per-sample reference for `render_frames`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
unsafe fn render_frames_reference(
    s: *mut f32,
    out: *const *mut f32,
    ext_inputs: &[*mut f32; EXT_INPUT_COUNT],
    slot_sources: &[usize; SLOT_COUNT],
    gate_in: *const f32,
    trigger_in: *const f32,
    pitch_in: *const f32,
    clock: &BlockTransportClock,
    bars: &mut BarTracker,
    prev_gate: &mut f32,
    sampler_voice_started: &mut bool,
    is_sampler: bool,
    nf: usize,
    sample_rate: f32,
    bpm: f32,
) {
    for i in 0..nf {
        let gate = (*gate_in.add(i)).clamp(0.0, 1.0);
        let trigger = (*trigger_in.add(i)).max(0.0);
        // Bar wraps are counted before the not-yet-started skip below, so a
        // sampler voice waiting for its first gate stays on the bar grid.
        let (transport_bar_phase, transport_clock_advancing) = clock.frame(i);
        bars.note_frame(transport_bar_phase, transport_clock_advancing);
        if !*sampler_voice_started && gate <= 0.5 && trigger <= 0.5 {
            clear_output_frame(out, i);
            *prev_gate = gate;
            continue;
        }
        if is_sampler && (gate > 0.5 || trigger > 0.5) {
            *sampler_voice_started = true;
        }
        let note_on = (gate > 0.5 && *prev_gate <= 0.5) || trigger > 0.5;

        for (slot, source) in slot_sources.iter().copied().enumerate() {
            if source == SOURCE_OFF {
                continue;
            }
            let out_slot = *out.add(slot);
            *out_slot.add(i) = render_slot(
                s,
                ext_inputs,
                slot,
                source,
                i,
                gate,
                note_on,
                if pitch_in.is_null() { 0.0 } else { *pitch_in.add(i) },
                sample_rate,
                bpm,
                transport_bar_phase,
                transport_clock_advancing,
                bars.bar_count,
            );
        }

        *prev_gate = gate;
    }
}

pub fn voice_modulator_vtable() -> NodeVTable {
    NodeVTable {
        process: Some(voice_modulator_process),
        init: Some(voice_modulator_init),
        reset: None,
        migrate: None,
        begin_event_slice: Some(voice_modulator_begin_event_slice),
        ..NodeVTable::default()
    }
}

pub fn effect_modulator_vtable() -> NodeVTable {
    NodeVTable {
        process: Some(voice_modulator_process),
        init: Some(effect_modulator_init),
        reset: None,
        migrate: None,
        begin_event_slice: Some(voice_modulator_begin_event_slice),
        ..NodeVTable::default()
    }
}

pub fn is_bar_resync_param(node_param_idx: u32) -> bool {
    if node_param_idx < MOD_PARAM_BASE {
        return false;
    }
    let idx = (node_param_idx - MOD_PARAM_BASE) as usize;
    for slot in 0..SLOT_COUNT {
        let base = slot_param_idx(slot, 0);
        if matches!(
            idx,
            x if x == base + PARAM_LFO_SYNC
                || x == base + PARAM_LFO_DIV
                || x == base + PARAM_LFO_RETRIGGER
                || x == base + PARAM_RAND_SYNC
                || x == base + PARAM_RAND_DIV
                || x == base + PARAM_DRIFT_SYNC
                || x == base + PARAM_DRIFT_DIV
        ) {
            return true;
        }
    }
    false
}

pub fn modulator_slot_label(slot: usize, fallback_name: &str) -> String {
    if (1..=SLOT_COUNT).contains(&slot) {
        format!("Mod {slot}")
    } else {
        fallback_name.to_string()
    }
}

pub fn modulator_slot_label_static(slot: usize) -> Option<&'static str> {
    match slot {
        1 => Some("Mod 1"),
        2 => Some("Mod 2"),
        3 => Some("Mod 3"),
        4 => Some("Mod 4"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The kernel's division table is `SyncDivision` by index.
    #[test]
    fn kernel_division_beats_match_sync_divisions() {
        assert_eq!(eseq_voice_mod::DIVISION_BEATS.len(), SyncDivision::ALL.len());
        for (index, division) in SyncDivision::ALL.iter().enumerate() {
            assert_eq!(eseq_voice_mod::division_beats(index), division.to_beats() as f32, "{division:?}");
        }
    }

    thread_local! {
        /// Routes `voice_modulator_process` through the per-sample reference.
        pub(super) static REFERENCE_RENDER: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
    }

    struct TestRng(u64);

    impl TestRng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn unit(&mut self) -> f32 {
            (self.next() % 1_000_000) as f32 / 1_000_000.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    fn process_block(
        state: &mut [f32],
        inputs: &[Vec<f32>; INPUT_COUNT],
        frames: usize,
        reference: bool,
    ) -> [Vec<f32>; NUM_OUTPUTS] {
        let input_ptrs: Vec<*mut f32> = inputs.iter().map(|lane| lane.as_ptr() as *mut f32).collect();
        // Poison outputs so a frame the renderer forgets to write shows up.
        let mut outputs: [Vec<f32>; NUM_OUTPUTS] = std::array::from_fn(|_| vec![f32::NAN; frames]);
        let output_ptrs: Vec<*mut f32> = outputs.iter_mut().map(|lane| lane.as_mut_ptr()).collect();
        REFERENCE_RENDER.with(|flag| flag.set(reference));
        unsafe {
            voice_modulator_process(
                input_ptrs.as_ptr(),
                output_ptrs.as_ptr(),
                frames as c_int,
                state.as_mut_ptr().cast(),
                std::ptr::null_mut(),
            );
        }
        REFERENCE_RENDER.with(|flag| flag.set(false));
        outputs
    }

    #[test]
    #[ignore = "timing probe; run with --release --run-ignored only"]
    fn source_cost_probe() {
        for source in [SOURCE_OFF, SOURCE_LFO, SOURCE_ENV, SOURCE_RAND, SOURCE_DRIFT, 99] {
            let mut state = init_state();
            for slot in 0..SLOT_COUNT {
                state[slot_param_idx(slot, PARAM_SLOT_SOURCE)] =
                    if source == 99 { default_source(slot) } else if slot == 0 { source as f32 } else { 0.0 };
            }
            let mut inputs: [Vec<f32>; INPUT_COUNT] = std::array::from_fn(|_| vec![0.0; 512]);
            inputs[INPUT_GATE].iter_mut().for_each(|g| *g = 1.0);
            let start = std::time::Instant::now();
            for _ in 0..20_000 {
                std::hint::black_box(process_block(&mut state, &inputs, 512, false));
            }
            eprintln!("source {source}: {:.2} us/block", start.elapsed().as_secs_f64() * 1e6 / 20_000.0);
        }
    }

    #[test]
    fn block_renderer_matches_per_sample_reference() {
        let mut rng = TestRng(0x5eed);
        let divisions = SyncDivision::ALL.len() as u64;
        for trial in 0..300 {
            let sampler = trial % 5 == 4;
            let mut state = if sampler {
                init_sampler_voice_state(MAX_SAMPLER_POOLS - 1, 63)
            } else {
                init_state()
            };
            for slot in 0..SLOT_COUNT {
                let mut set = |offset: usize, value: f32| state[slot_param_idx(slot, offset)] = value;
                set(PARAM_SLOT_SOURCE, rng.below(10) as f32);
                set(PARAM_LFO_RATE_HZ, rng.unit() * 25.0);
                set(PARAM_LFO_SYNC, rng.below(2) as f32);
                set(PARAM_LFO_DIV, rng.below(divisions) as f32);
                set(PARAM_LFO_SHAPE, rng.below(4) as f32);
                set(PARAM_LFO_PW, rng.unit());
                set(PARAM_LFO_RETRIGGER, rng.below(2) as f32);
                let env_scale = if trial % 2 == 0 { 1.0 } else { 0.1 };
                set(PARAM_ENV_ATTACK_MS, rng.unit() * 30.0 * env_scale);
                set(PARAM_ENV_DECAY_MS, rng.unit() * 60.0 * env_scale);
                set(PARAM_ENV_SUSTAIN, rng.unit());
                set(PARAM_ENV_RELEASE_MS, rng.unit() * 60.0);
                set(PARAM_RAND_RATE_HZ, rng.unit() * 400.0);
                set(PARAM_RAND_SYNC, rng.below(2) as f32);
                set(PARAM_RAND_DIV, rng.below(divisions) as f32);
                set(PARAM_RAND_SLEW, rng.unit());
                set(PARAM_DRIFT_RATE, rng.unit() * 10.0);
                set(PARAM_DRIFT_SYNC, rng.below(2) as f32);
                set(PARAM_DRIFT_DIV, rng.below(divisions) as f32);
                state[slot_lfo_phase_param_idx(slot)] = rng.unit() * 400.0 - 20.0;
                state[slot_keytrack_param_idx(slot, PARAM_KEYTRACK_CENTER)] = rng.unit() * 127.0;
                state[slot_keytrack_param_idx(slot, PARAM_KEYTRACK_RANGE)] = rng.unit() * 70.0;
                state[slot_keytrack_param_idx(slot, PARAM_KEYTRACK_CURVE)] = rng.below(3) as f32;
            }
            state[PARAM_BPM] = 40.0 + rng.unit() * 300.0;
            state[IDX_TRANSPORT_CLOCK_SOURCE] = rng.below(2) as f32;
            let mut reference_state = state.clone();

            let mut bar_phase = rng.unit();
            let mut gate = 0.0f32;
            let mut pitch = 440.0f32;
            for block in 0..40 {
                let frames = 1 + rng.below(300) as usize;
                let phase_inc = if rng.below(4) == 0 { 0.0 } else { rng.unit() * 0.002 };
                for target in [&mut state, &mut reference_state] {
                    target[PARAM_TRANSPORT_BAR_PHASE] = bar_phase;
                    target[PARAM_TRANSPORT_BAR_PHASE_INC] = phase_inc;
                    target[IDX_EVENT_SLICE_START] = (block % 3) as f32 * 7.0;
                    if block == 20 {
                        target[PARAM_RESET_COUNTER] += 1.0;
                    }
                }
                let mut inputs: [Vec<f32>; INPUT_COUNT] = std::array::from_fn(|_| vec![0.0; frames]);
                for i in 0..frames {
                    // Odd trials hold gates long enough to reach steady
                    // sustain and idle across whole chunks.
                    if rng.below(if trial % 2 == 0 { 40 } else { 1500 }) == 0 {
                        gate = if gate > 0.5 { 0.0 } else { 1.0 };
                        // A new note, now and then not a pitch at all.
                        pitch = if rng.below(12) == 0 { 0.0 } else { 20.0 + rng.unit() * 8000.0 };
                    }
                    inputs[INPUT_GATE][i] = gate;
                    inputs[INPUT_PITCH][i] = pitch;
                    inputs[INPUT_VELOCITY][i] = 1.0;
                    inputs[INPUT_TRIGGER][i] =
                        if rng.below(if trial % 2 == 0 { 150 } else { 5000 }) == 0 { 1.0 } else { 0.0 };
                    for ext in 0..EXT_INPUT_COUNT {
                        inputs[INPUT_EXT_BASE + ext][i] = rng.unit() * 1.4 - 0.2;
                    }
                    bar_phase = normalize_phase(bar_phase + phase_inc);
                    inputs[INPUT_TRANSPORT_BAR_PHASE][i] = bar_phase;
                    inputs[INPUT_TRANSPORT_BAR_PHASE_INC][i] = phase_inc;
                }
                let block_out = process_block(&mut state, &inputs, frames, false);
                let reference_out = process_block(&mut reference_state, &inputs, frames, true);
                for slot in 0..NUM_OUTPUTS {
                    for i in 0..frames {
                        assert_eq!(
                            block_out[slot][i].to_bits(),
                            reference_out[slot][i].to_bits(),
                            "trial {trial} block {block} slot {slot} frame {i}: {} vs {}",
                            block_out[slot][i],
                            reference_out[slot][i],
                        );
                    }
                }
                for idx in 0..STATE_SIZE {
                    assert_eq!(
                        state[idx].to_bits(),
                        reference_state[idx].to_bits(),
                        "trial {trial} block {block} state[{idx}]: {} vs {}",
                        state[idx],
                        reference_state[idx],
                    );
                }
            }
        }
    }

    fn render_voice_modulator(
        state: &mut [f32; STATE_SIZE],
        frames: usize,
        ext: [[f32; 64]; EXT_INPUT_COUNT],
    ) -> [[f32; 64]; NUM_OUTPUTS] {
        let gate = [1.0f32; 64];
        let velocity = [1.0f32; 64];
        let trigger = [0.0f32; 64];
        render_voice_modulator_with_gate(state, frames, gate, velocity, trigger, ext)
    }

    fn render_voice_modulator_with_gate(
        state: &mut [f32; STATE_SIZE],
        frames: usize,
        gate: [f32; 64],
        velocity: [f32; 64],
        trigger: [f32; 64],
        ext: [[f32; 64]; EXT_INPUT_COUNT],
    ) -> [[f32; 64]; NUM_OUTPUTS] {
        render_voice_modulator_with_gate_and_clock(
            state, frames, gate, velocity, trigger, [0.0; 64], [0.0; 64], ext,
        )
    }

    fn render_voice_modulator_with_gate_and_clock(
        state: &mut [f32; STATE_SIZE],
        frames: usize,
        gate: [f32; 64],
        velocity: [f32; 64],
        trigger: [f32; 64],
        transport_bar_phase: [f32; 64],
        transport_bar_phase_inc: [f32; 64],
        ext: [[f32; 64]; EXT_INPUT_COUNT],
    ) -> [[f32; 64]; NUM_OUTPUTS] {
        assert!(frames <= 64);

        let pitch = [440.0f32; 64];
        let inputs = [
            gate.as_ptr() as *mut f32,
            pitch.as_ptr() as *mut f32,
            velocity.as_ptr() as *mut f32,
            trigger.as_ptr() as *mut f32,
            ext[0].as_ptr() as *mut f32,
            ext[1].as_ptr() as *mut f32,
            ext[2].as_ptr() as *mut f32,
            ext[3].as_ptr() as *mut f32,
            transport_bar_phase.as_ptr() as *mut f32,
            transport_bar_phase_inc.as_ptr() as *mut f32,
        ];

        let mut outputs = [[0.0f32; 64]; NUM_OUTPUTS];
        let output_ptrs = [
            outputs[0].as_mut_ptr(),
            outputs[1].as_mut_ptr(),
            outputs[2].as_mut_ptr(),
            outputs[3].as_mut_ptr(),
        ];

        unsafe {
            voice_modulator_process(
                inputs.as_ptr(),
                output_ptrs.as_ptr(),
                frames as c_int,
                state.as_mut_ptr().cast(),
                std::ptr::null_mut(),
            );
        }

        outputs
    }

    fn init_state() -> [f32; STATE_SIZE] {
        let mut state = [0.0f32; STATE_SIZE];
        unsafe {
            voice_modulator_init(state.as_mut_ptr().cast(), 48_000, 64, std::ptr::null());
        }
        state
    }

    fn init_custom_engine_state(engine_id: usize, voice_idx: usize) -> [f32; STATE_SIZE] {
        let mut state = [0.0f32; STATE_SIZE];
        let initial = custom_engine_initial_state(engine_id, voice_idx);
        unsafe {
            voice_modulator_init(
                state.as_mut_ptr().cast(),
                48_000,
                64,
                (&initial as *const VoiceModulatorInitialState).cast(),
            );
        }
        state
    }

    fn init_sampler_voice_state(track_idx: usize, voice_idx: usize) -> [f32; STATE_SIZE] {
        let mut state = [0.0f32; STATE_SIZE];
        let initial = sampler_voice_initial_state(track_idx, voice_idx);
        unsafe {
            voice_modulator_init(
                state.as_mut_ptr().cast(),
                48_000,
                64,
                (&initial as *const VoiceModulatorInitialState).cast(),
            );
        }
        state
    }

    #[test]
    fn synced_lfo_divisions_are_calibrated_to_quarter_note_beats() {
        let bpm = 120.0;

        assert!(
            (synced_rate_hz(SyncDivision::ThirtySecond as usize, bpm) - 16.0).abs() < f32::EPSILON
        );
        assert!((synced_rate_hz(SyncDivision::Quarter as usize, bpm) - 2.0).abs() < f32::EPSILON);
        assert!((synced_rate_hz(SyncDivision::Whole as usize, bpm) - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn synced_lfo_uses_transport_phase_params_instead_of_stored_phase() {
        let mut state = init_state();
        state[slot_source_param_idx(0)] = SOURCE_LFO as f32;
        state[slot_param_idx(0, PARAM_LFO_SYNC)] = 1.0;
        state[slot_param_idx(0, PARAM_LFO_DIV)] = sync_division_index(SyncDivision::Quarter);
        state[slot_param_idx(0, PARAM_LFO_SHAPE)] = SHAPE_SAW as f32;
        state[slot_state_idx(0, IDX_LFO_PHASE)] = 0.875;
        state[PARAM_TRANSPORT_BAR_PHASE] = 0.125;
        state[PARAM_TRANSPORT_BAR_PHASE_INC] = 0.001;

        let outputs = render_voice_modulator(&mut state, 1, [[0.0; 64]; EXT_INPUT_COUNT]);

        assert!((outputs[0][0] - 0.5).abs() <= 0.00001);
        assert!((state[slot_state_idx(0, IDX_LFO_PHASE)] - 0.5).abs() <= 0.00001);
    }

    /// eseq-dtx.13: the block's last output frame per slot lands in the
    /// display tail so a UI poller can read the live modulation signal back
    /// off the watchlist. The Filter Table spectrum visualizer is the first
    /// consumer.
    #[test]
    fn process_publishes_last_frame_slot_values_to_the_display_tail() {
        let mut state = init_state();
        state[slot_source_param_idx(0)] = SOURCE_LFO as f32;
        state[slot_param_idx(0, PARAM_LFO_SYNC)] = 1.0;
        state[slot_param_idx(0, PARAM_LFO_DIV)] = sync_division_index(SyncDivision::Quarter);
        state[slot_param_idx(0, PARAM_LFO_SHAPE)] = SHAPE_SAW as f32;
        state[PARAM_TRANSPORT_BAR_PHASE] = 0.0;
        state[PARAM_TRANSPORT_BAR_PHASE_INC] = 0.0625;
        // A stale display value must be overwritten, not left behind.
        for slot in 0..SLOT_COUNT {
            state[STATE_DISPLAY_SLOT_VALUE + slot] = -7.0;
        }

        let outputs = render_voice_modulator(&mut state, 4, [[0.0; 64]; EXT_INPUT_COUNT]);

        assert!(
            (state[STATE_DISPLAY_SLOT_VALUE] - outputs[0][3]).abs() <= 0.00001,
            "display tail should carry the block's last frame, got {} vs {}",
            state[STATE_DISPLAY_SLOT_VALUE],
            outputs[0][3],
        );
        assert!(
            outputs[0][3] > outputs[0][0],
            "the synced saw should have advanced across the block",
        );
        for slot in 1..SLOT_COUNT {
            assert!(
                (state[STATE_DISPLAY_SLOT_VALUE + slot] - outputs[slot][3]).abs() <= 0.00001,
                "slot {slot} display tail should mirror its own last frame",
            );
        }
    }

    #[test]
    fn additive_modulation_sums_every_assigned_depth_lane() {
        let depths = [0.25, -0.5, 0.0, 0.0];
        let slot_values = [1.0, 0.5, 1.0, 1.0];
        // Inactive destinations render the base value untouched.
        assert_eq!(
            additive_modulated_value(0.4, false, &depths, &slot_values),
            0.4
        );
        // Two simultaneous mods both land (requirement (d)).
        let value = additive_modulated_value(0.4, true, &depths, &slot_values);
        assert!((value - (0.4 + 0.25 - 0.25)).abs() <= 0.000001, "got {value}");
        // A modulator resting at zero is exactly the base value, which is what
        // makes the display settle back when modulation stops.
        assert_eq!(
            additive_modulated_value(0.4, true, &depths, &[0.0; SLOT_COUNT]),
            0.4
        );
    }

    #[test]
    fn synced_lfo_advances_sample_accurately_from_transport_increment() {
        let mut state = init_state();
        state[slot_source_param_idx(0)] = SOURCE_LFO as f32;
        state[slot_param_idx(0, PARAM_LFO_SYNC)] = 1.0;
        state[slot_param_idx(0, PARAM_LFO_DIV)] = sync_division_index(SyncDivision::Quarter);
        state[slot_param_idx(0, PARAM_LFO_SHAPE)] = SHAPE_SAW as f32;
        state[PARAM_TRANSPORT_BAR_PHASE] = 0.0;
        state[PARAM_TRANSPORT_BAR_PHASE_INC] = 0.0625;

        let outputs = render_voice_modulator(&mut state, 4, [[0.0; 64]; EXT_INPUT_COUNT]);

        assert!((outputs[0][0] - 0.0).abs() <= 0.00001);
        assert!((outputs[0][1] - 0.25).abs() <= 0.00001);
        assert!((outputs[0][2] - 0.5).abs() <= 0.00001);
        assert!((outputs[0][3] - 0.75).abs() <= 0.00001);
    }

    #[test]
    fn param_clocked_synced_lfo_runs_locally_when_transport_is_paused() {
        let mut state = init_state();
        state[slot_source_param_idx(0)] = SOURCE_LFO as f32;
        state[slot_param_idx(0, PARAM_LFO_SYNC)] = 1.0;
        state[slot_param_idx(0, PARAM_LFO_DIV)] = sync_division_index(SyncDivision::Quarter);
        state[slot_param_idx(0, PARAM_LFO_SHAPE)] = SHAPE_SAW as f32;
        state[PARAM_BPM] = 120.0;
        state[PARAM_TRANSPORT_BAR_PHASE] = 0.0;
        state[PARAM_TRANSPORT_BAR_PHASE_INC] = 0.0;
        state[slot_state_idx(0, IDX_LFO_PHASE)] = 0.25;

        let outputs = render_voice_modulator(&mut state, 2, [[0.0; 64]; EXT_INPUT_COUNT]);

        assert!(outputs[0][1] > outputs[0][0]);
        assert!(state[slot_state_idx(0, IDX_LFO_PHASE)] > 0.25);
    }

    #[test]
    fn param_clocked_synced_lfo_accounts_for_event_slice_start() {
        let mut state = init_state();
        state[slot_source_param_idx(0)] = SOURCE_LFO as f32;
        state[slot_param_idx(0, PARAM_LFO_SYNC)] = 1.0;
        state[slot_param_idx(0, PARAM_LFO_DIV)] = sync_division_index(SyncDivision::Quarter);
        state[slot_param_idx(0, PARAM_LFO_SHAPE)] = SHAPE_SAW as f32;
        state[PARAM_TRANSPORT_BAR_PHASE] = 0.0;
        state[PARAM_TRANSPORT_BAR_PHASE_INC] = 0.0625;
        unsafe {
            voice_modulator_begin_event_slice(state.as_mut_ptr().cast(), 7, 2, 2);
        }

        let outputs = render_voice_modulator(&mut state, 2, [[0.0; 64]; EXT_INPUT_COUNT]);

        assert!((outputs[0][0] - 0.5).abs() <= 0.00001);
        assert!((outputs[0][1] - 0.75).abs() <= 0.00001);
    }

    #[test]
    fn voice_synced_lfo_uses_transport_phase_input_clock() {
        let track_idx = 61;
        let voice_idx = 2;
        set_sampler_active_mask(track_idx, 1u64 << voice_idx);
        let mut state = init_sampler_voice_state(track_idx, voice_idx);
        state[slot_source_param_idx(0)] = SOURCE_LFO as f32;
        state[slot_param_idx(0, PARAM_LFO_SYNC)] = 1.0;
        state[slot_param_idx(0, PARAM_LFO_DIV)] = sync_division_index(SyncDivision::Quarter);
        state[slot_param_idx(0, PARAM_LFO_SHAPE)] = SHAPE_SAW as f32;
        state[PARAM_TRANSPORT_BAR_PHASE] = 0.0;
        state[PARAM_TRANSPORT_BAR_PHASE_INC] = 0.0;

        let mut clock = [0.0f32; 64];
        clock[0] = 0.125;
        let mut clock_inc = [0.0f32; 64];
        clock_inc[0] = 0.0625;
        let outputs = render_voice_modulator_with_gate_and_clock(
            &mut state,
            1,
            [1.0; 64],
            [1.0; 64],
            [0.0; 64],
            clock,
            clock_inc,
            [[0.0; 64]; EXT_INPUT_COUNT],
        );

        assert!((outputs[0][0] - 0.5).abs() <= 0.00001);
        set_sampler_active_mask(track_idx, 0);
    }

    #[test]
    fn voice_synced_lfo_runs_locally_when_transport_input_clock_is_paused() {
        let track_idx = 60;
        let voice_idx = 2;
        set_sampler_active_mask(track_idx, 1u64 << voice_idx);
        let mut state = init_sampler_voice_state(track_idx, voice_idx);
        state[slot_source_param_idx(0)] = SOURCE_LFO as f32;
        state[slot_param_idx(0, PARAM_LFO_SYNC)] = 1.0;
        state[slot_param_idx(0, PARAM_LFO_DIV)] = sync_division_index(SyncDivision::Quarter);
        state[slot_param_idx(0, PARAM_LFO_SHAPE)] = SHAPE_SAW as f32;
        state[PARAM_BPM] = 120.0;
        state[slot_state_idx(0, IDX_LFO_PHASE)] = 0.25;

        let outputs = render_voice_modulator_with_gate_and_clock(
            &mut state,
            2,
            [1.0; 64],
            [1.0; 64],
            [0.0; 64],
            [0.0; 64],
            [0.0; 64],
            [[0.0; 64]; EXT_INPUT_COUNT],
        );

        assert!(outputs[0][1] > outputs[0][0]);
        assert!(state[slot_state_idx(0, IDX_LFO_PHASE)] > 0.25);
        set_sampler_active_mask(track_idx, 0);
    }

    #[test]
    fn source_type_is_enum_and_defaults_to_legacy_first_four_classes() {
        let desc = param_descriptors();
        let sources = desc
            .iter()
            .filter(|param| param.name.ends_with("_source"))
            .map(|param| (param.name.as_str(), param.default, &param.kind))
            .collect::<Vec<_>>();
        assert_eq!(sources.len(), SLOT_COUNT);
        assert_eq!(sources[0].0, "mod1_source");
        assert_eq!(sources[0].1, SOURCE_LFO as f32);
        assert_eq!(sources[1].1, SOURCE_ENV as f32);
        assert_eq!(sources[2].1, SOURCE_RAND as f32);
        assert_eq!(sources[3].1, SOURCE_DRIFT as f32);
        match sources[0].2 {
            ParamKind::Enum { labels } => assert_eq!(
                labels,
                &vec![
                    "off".to_string(),
                    "lfo".to_string(),
                    "env".to_string(),
                    "rand".to_string(),
                    "drift".to_string(),
                    "ext1".to_string(),
                    "ext2".to_string(),
                    "ext3".to_string(),
                    "ext4".to_string(),
                    "key".to_string(),
                ]
            ),
            other => panic!("source type should be enum, got {other:?}"),
        }
    }

    #[test]
    fn keytrack_params_end_the_voice_block_and_stay_out_of_effect_descriptors() {
        let params = param_descriptors();
        let names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
        let start = names.iter().position(|name| *name == "mod1_key_center").expect("mod1_key_center");
        assert_eq!(names.len() - start, SLOT_COUNT * KEYTRACK_PARAM_STRIDE, "keytrack params are last");
        assert_eq!(&names[start..start + 3], &["mod1_key_center", "mod1_key_range", "mod1_key_curve"]);
        assert_eq!(
            params[start + 4].node_param_idx,
            MOD_PARAM_BASE + slot_keytrack_param_idx(1, PARAM_KEYTRACK_RANGE) as u32
        );
        assert!(names[start..].iter().all(|name| is_keytrack_param_name(name)));
        assert!(!is_keytrack_param_name("mod1_lfo_phase"));
        assert_eq!(source_type_name_from_param_name("mod3_key_range"), Some("key"));
        assert_eq!(source_param_display_name("mod3_key_range"), "range");

        // An effect modulator has no voice: same layout as before keytrack,
        // so the depth lanes effects append behind it keep their positions.
        let effect = effect_param_descriptors();
        assert_eq!(effect.len(), start);
        assert!(effect.iter().all(|param| !is_keytrack_param_name(&param.name)));
        let effect_source = effect.iter().find(|param| param.name == "mod1_source").unwrap();
        assert_eq!(effect_source.max, SOURCE_EXT4 as f32);
        match &effect_source.kind {
            ParamKind::Enum { labels } => assert_eq!(labels.last().map(String::as_str), Some("ext4")),
            other => panic!("source type should be enum, got {other:?}"),
        }

        let mut values = params.iter().map(|param| param.default).collect::<Vec<_>>();
        let source = names.iter().position(|name| *name == "mod2_source").unwrap();
        values[source] = SOURCE_KEYTRACK as f32;
        let selected = selected_source_param_indices(&params, |idx, _| values[idx])
            .into_iter()
            .map(|idx| params[idx].name.as_str())
            .collect::<Vec<_>>();
        for name in ["mod2_key_center", "mod2_key_range", "mod2_key_curve"] {
            assert!(selected.contains(&name), "{name} shows for a keytrack slot");
        }
        assert!(!selected.contains(&"mod1_key_center"), "slot 1 is still an lfo");
        assert!(!selected.contains(&"mod2_env_attack"));
    }

    #[test]
    fn keytrack_source_follows_the_voice_pitch() {
        let hz = |note: f32| 440.0 * 2f32.powf((note - 69.0) / 12.0);
        let render = |note_hz: f32, curve: usize| {
            let mut state = init_state();
            state[slot_source_param_idx(0)] = SOURCE_KEYTRACK as f32;
            state[slot_keytrack_param_idx(0, PARAM_KEYTRACK_CENTER)] = 60.0;
            state[slot_keytrack_param_idx(0, PARAM_KEYTRACK_RANGE)] = 24.0;
            state[slot_keytrack_param_idx(0, PARAM_KEYTRACK_CURVE)] = curve as f32;
            let mut inputs: [Vec<f32>; INPUT_COUNT] = std::array::from_fn(|_| vec![0.0; 16]);
            inputs[INPUT_GATE].fill(1.0);
            inputs[INPUT_PITCH].fill(note_hz);
            process_block(&mut state, &inputs, 16, false)[0][15]
        };
        let near = |value: f32, want: f32| assert!((value - want).abs() < 1e-3, "{value} vs {want}");
        near(render(hz(60.0), KEYTRACK_CURVE_LINEAR), 0.5);
        near(render(hz(72.0), KEYTRACK_CURVE_LINEAR), 0.75);
        near(render(hz(48.0), KEYTRACK_CURVE_LINEAR), 0.25);
        near(render(hz(84.0), KEYTRACK_CURVE_LINEAR), 1.0);
        near(render(hz(120.0), KEYTRACK_CURVE_LINEAR), 1.0);
        near(render(hz(36.0), KEYTRACK_CURVE_LINEAR), 0.0);
        // Half the range up: log is past the linear midpoint, exp short of it.
        near(render(hz(72.0), KEYTRACK_CURVE_LOG), 0.5 + 0.5 * 0.5f32.sqrt());
        near(render(hz(72.0), KEYTRACK_CURVE_EXP), 0.5 + 0.5 * 0.25);
        near(render(hz(48.0), KEYTRACK_CURVE_EXP), 0.5 - 0.5 * 0.25);
        // No pitch on the input (an unconnected port) reads as the center.
        near(render(0.0, KEYTRACK_CURVE_LINEAR), 0.5);
    }

    #[test]
    fn selected_source_param_indices_follow_slot_source_state() {
        let params = param_descriptors();
        let mut values = params.iter().map(|param| param.default).collect::<Vec<_>>();
        let idx = |name: &str| {
            params
                .iter()
                .position(|param| param.name == name)
                .unwrap_or_else(|| panic!("missing param {name}"))
        };
        let selected_names = |values: &[f32]| {
            selected_source_param_indices(&params, |idx, _| values[idx])
                .into_iter()
                .map(|idx| params[idx].name.as_str())
                .collect::<Vec<_>>()
        };

        let names = selected_names(&values);
        assert!(names.contains(&"mod1_source"));
        assert!(names.contains(&"mod1_lfo_rate"));
        assert!(!names.contains(&"mod1_lfo_div"));
        // Triangle (the default) uses pw as its peak position, so it shows.
        assert!(names.contains(&"mod1_lfo_pw"));
        values[idx("mod1_lfo_shape")] = SHAPE_SINE as f32;
        assert!(!selected_names(&values).contains(&"mod1_lfo_pw"));
        assert!(names.contains(&"mod2_env_attack"));
        assert!(names.contains(&"mod3_rand_rate"));
        assert!(names.contains(&"mod4_drift_rate"));

        values[idx("mod1_lfo_sync")] = 1.0;
        values[idx("mod1_lfo_shape")] = SHAPE_PULSE as f32;
        let names = selected_names(&values);
        assert!(!names.contains(&"mod1_lfo_rate"));
        assert!(names.contains(&"mod1_lfo_div"));
        assert!(names.contains(&"mod1_lfo_pw"));

        values[idx("mod1_source")] = SOURCE_EXT2 as f32;
        let names = selected_names(&values);
        assert!(names.contains(&"mod1_source"));
        assert!(!names.contains(&"mod1_lfo_div"));
        assert!(!names.contains(&"mod1_lfo_pw"));
    }

    #[test]
    fn default_slots_render_lfo_env_rand_and_drift() {
        let mut state = init_state();
        let outputs = render_voice_modulator(&mut state, 64, [[0.0; 64]; EXT_INPUT_COUNT]);

        assert!(outputs[0].iter().any(|value| *value > 0.0));
        assert!(outputs[1].iter().any(|value| *value > 0.0));
        assert!(outputs[2].iter().any(|value| *value > 0.0));
        assert!(outputs[3].iter().any(|value| *value > 0.0));
    }

    #[test]
    fn duplicate_envelope_slots_are_independent() {
        let mut state = init_state();
        state[slot_source_param_idx(0)] = SOURCE_ENV as f32;
        state[slot_source_param_idx(1)] = SOURCE_ENV as f32;
        state[slot_param_idx(0, PARAM_ENV_ATTACK_MS)] = 10.0;
        state[slot_param_idx(1, PARAM_ENV_ATTACK_MS)] = 1000.0;

        let outputs = render_voice_modulator(&mut state, 64, [[0.0; 64]; EXT_INPUT_COUNT]);

        assert!(outputs[0][63] > outputs[1][63] * 10.0);
        assert_ne!(
            state[slot_state_idx(0, IDX_ENV)],
            state[slot_state_idx(1, IDX_ENV)]
        );
    }

    #[test]
    fn ext_source_copies_selected_external_input() {
        let mut state = init_state();
        state[slot_source_param_idx(0)] = SOURCE_EXT3 as f32;
        let mut ext = [[0.0f32; 64]; EXT_INPUT_COUNT];
        ext[2][0] = 0.25;
        ext[2][1] = 0.75;
        ext[2][2] = 1.25;

        let outputs = render_voice_modulator(&mut state, 3, ext);

        assert_eq!(&outputs[0][..3], &[0.25, 0.75, 1.0]);
    }

    #[test]
    fn off_slot_outputs_zero_and_does_not_advance_slot_state() {
        let mut state = init_state();
        state[slot_source_param_idx(0)] = SOURCE_OFF as f32;
        let before_phase = state[slot_state_idx(0, IDX_LFO_PHASE)];
        let before_env = state[slot_state_idx(0, IDX_ENV)];

        let outputs = render_voice_modulator(&mut state, 64, [[0.0; 64]; EXT_INPUT_COUNT]);

        assert!(outputs[0].iter().all(|value| *value == 0.0));
        assert_eq!(state[slot_state_idx(0, IDX_LFO_PHASE)], before_phase);
        assert_eq!(state[slot_state_idx(0, IDX_ENV)], before_env);
    }

    #[test]
    fn all_off_slots_clear_outputs_without_advancing_any_slot_state() {
        let mut state = init_state();
        for slot in 0..SLOT_COUNT {
            state[slot_source_param_idx(slot)] = SOURCE_OFF as f32;
        }
        state[slot_state_idx(0, IDX_LFO_PHASE)] = 0.5;
        state[PARAM_RESET_COUNTER] = 1.0;
        let before_lfo_phase = state[slot_state_idx(0, IDX_LFO_PHASE)];
        let before_env = state[slot_state_idx(1, IDX_ENV)];
        let before_rand_phase = state[slot_state_idx(2, IDX_RAND_PHASE)];
        let before_drift = state[slot_state_idx(3, IDX_DRIFT)];

        let outputs = render_voice_modulator(&mut state, 64, [[0.0; 64]; EXT_INPUT_COUNT]);

        assert!(outputs
            .iter()
            .all(|slot| slot.iter().all(|value| *value == 0.0)));
        assert_ne!(before_lfo_phase, 0.0);
        assert_eq!(state[slot_state_idx(0, IDX_LFO_PHASE)], 0.0);
        assert_eq!(state[slot_state_idx(1, IDX_ENV)], before_env);
        assert_eq!(state[slot_state_idx(2, IDX_RAND_PHASE)], before_rand_phase);
        assert_eq!(state[slot_state_idx(3, IDX_DRIFT)], before_drift);
        assert_eq!(state[IDX_PREV_GATE], 1.0);
        assert_eq!(state[IDX_LAST_RESET_COUNTER], 1.0);
    }

    /// eseq-dtx.13: switching every slot source to Off leaves the destination's
    /// depth lanes and `__dgen_mod_active__` flag set, so the UI keeps reading
    /// the display tail. The all-off early return therefore has to publish the
    /// zeroed outputs; otherwise the visualizer freezes at the last pre-Off
    /// offset while the DSP renders the base value.
    #[test]
    fn all_off_slots_publish_zero_display_values() {
        let mut state = init_state();
        for slot in 0..SLOT_COUNT {
            state[slot_source_param_idx(slot)] = SOURCE_OFF as f32;
            // A stale pre-Off value must not survive the early return.
            state[STATE_DISPLAY_SLOT_VALUE + slot] = 0.75;
        }

        let _ = render_voice_modulator(&mut state, 64, [[0.0; 64]; EXT_INPUT_COUNT]);

        for slot in 0..SLOT_COUNT {
            assert_eq!(
                state[STATE_DISPLAY_SLOT_VALUE + slot],
                0.0,
                "slot {slot} display tail should settle to zero when the source is Off",
            );
        }
    }

    #[test]
    fn custom_engine_disabled_voice_outputs_zero_without_advancing_modulators() {
        let engine_id = 63;
        crate::lisp_host::set_dgen_engine_enabled_voices(engine_id, 1);
        let mut state = init_custom_engine_state(engine_id, 3);
        let before_lfo_phase = state[slot_state_idx(0, IDX_LFO_PHASE)];
        let before_rand_phase = state[slot_state_idx(2, IDX_RAND_PHASE)];

        let outputs = render_voice_modulator(&mut state, 64, [[0.0; 64]; EXT_INPUT_COUNT]);

        assert!(outputs
            .iter()
            .all(|slot| slot.iter().all(|value| *value == 0.0)));
        assert_eq!(state[slot_state_idx(0, IDX_LFO_PHASE)], before_lfo_phase);
        assert_eq!(state[slot_state_idx(2, IDX_RAND_PHASE)], before_rand_phase);

        crate::lisp_host::set_dgen_engine_enabled_voices(engine_id, 4);
        let outputs = render_voice_modulator(&mut state, 64, [[0.0; 64]; EXT_INPUT_COUNT]);

        assert!(outputs[0].iter().any(|value| *value > 0.0));
        crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
    }

    #[test]
    fn ext_claimed_slot_reads_its_ext_input_whatever_its_source_param_says() {
        let engine_id = 61;
        crate::lisp_host::set_dgen_engine_enabled_voices(engine_id, 4);
        set_custom_engine_ext_claims(engine_id, [(2, 2)]);
        let mut state = init_custom_engine_state(engine_id, 0);
        state[slot_source_param_idx(0)] = SOURCE_EXT2 as f32;
        state[slot_source_param_idx(1)] = SOURCE_LFO as f32;
        let mut ext = [[0.0f32; 64]; EXT_INPUT_COUNT];
        ext[0][..3].copy_from_slice(&[0.9, 0.9, 0.9]);
        ext[1][..3].copy_from_slice(&[0.1, 0.4, 0.7]);

        let outputs = render_voice_modulator(&mut state, 3, ext);

        assert_eq!(&outputs[1][..3], &[0.1, 0.4, 0.7], "slot 2 is pinned to ext 2");
        assert_eq!(&outputs[0][..3], &[0.1, 0.4, 0.7], "an unclaimed slot keeps its own source");

        set_custom_engine_ext_claims(engine_id, []);
        let outputs = render_voice_modulator(&mut state, 3, ext);
        assert_ne!(&outputs[1][..3], &[0.1, 0.4, 0.7], "releasing the claim restores the LFO");
        crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
    }

    #[test]
    fn inactive_sampler_voice_outputs_zero_without_advancing_modulators() {
        let track_idx = 62;
        set_sampler_active_mask(track_idx, 0);
        let mut state = init_sampler_voice_state(track_idx, 2);
        let before_lfo_phase = state[slot_state_idx(0, IDX_LFO_PHASE)];
        let before_rand_phase = state[slot_state_idx(2, IDX_RAND_PHASE)];
        let gate = [0.0f32; 64];
        let velocity = [1.0f32; 64];
        let trigger = [0.0f32; 64];

        let outputs = render_voice_modulator_with_gate(
            &mut state,
            64,
            gate,
            velocity,
            trigger,
            [[0.0; 64]; EXT_INPUT_COUNT],
        );

        assert!(outputs
            .iter()
            .all(|slot| slot.iter().all(|value| *value == 0.0)));
        assert_eq!(state[slot_state_idx(0, IDX_LFO_PHASE)], before_lfo_phase);
        assert_eq!(state[slot_state_idx(2, IDX_RAND_PHASE)], before_rand_phase);

        set_sampler_active_mask(track_idx, 1u64 << 2);
        let outputs = render_voice_modulator(&mut state, 64, [[0.0; 64]; EXT_INPUT_COUNT]);

        assert!(outputs[0].iter().any(|value| *value > 0.0));
        set_sampler_active_mask(track_idx, 0);
    }

    #[test]
    fn active_sampler_voice_starts_modulating_at_in_block_trigger_frame() {
        let track_idx = 61;
        set_sampler_active_mask(track_idx, 1u64 << 1);
        let mut state = init_sampler_voice_state(track_idx, 1);
        state[slot_source_param_idx(0)] = SOURCE_LFO as f32;
        for slot in 1..SLOT_COUNT {
            state[slot_source_param_idx(slot)] = SOURCE_OFF as f32;
        }
        let mut gate = [0.0f32; 64];
        let velocity = [1.0f32; 64];
        let mut trigger = [0.0f32; 64];
        for sample in gate.iter_mut().skip(3) {
            *sample = 1.0;
        }
        trigger[3] = 1.0;

        let outputs = render_voice_modulator_with_gate(
            &mut state,
            8,
            gate,
            velocity,
            trigger,
            [[0.0; 64]; EXT_INPUT_COUNT],
        );

        assert_eq!(&outputs[0][..3], &[0.0, 0.0, 0.0]);
        assert!(outputs[0][3] > 0.0);
        set_sampler_active_mask(track_idx, 0);
    }

    #[test]
    fn inactive_sampler_voice_with_in_block_gate_activity_does_not_skip_whole_block() {
        let track_idx = 60;
        set_sampler_active_mask(track_idx, 0);
        let mut state = init_sampler_voice_state(track_idx, 0);
        state[slot_source_param_idx(0)] = SOURCE_LFO as f32;
        for slot in 1..SLOT_COUNT {
            state[slot_source_param_idx(slot)] = SOURCE_OFF as f32;
        }
        let mut gate = [0.0f32; 64];
        let velocity = [1.0f32; 64];
        let mut trigger = [0.0f32; 64];
        gate[2] = 1.0;
        gate[3] = 1.0;
        trigger[2] = 1.0;

        let outputs = render_voice_modulator_with_gate(
            &mut state,
            6,
            gate,
            velocity,
            trigger,
            [[0.0; 64]; EXT_INPUT_COUNT],
        );

        assert_eq!(&outputs[0][..2], &[0.0, 0.0]);
        assert!(outputs[0][2] > 0.0);
        assert!(state[slot_state_idx(0, IDX_LFO_PHASE)] > 0.0);
    }

    #[test]
    fn inactive_sampler_voice_with_previous_gate_renders_until_in_block_release() {
        let track_idx = 59;
        set_sampler_active_mask(track_idx, 0);
        let mut state = init_sampler_voice_state(track_idx, 0);
        state[slot_source_param_idx(0)] = SOURCE_LFO as f32;
        for slot in 1..SLOT_COUNT {
            state[slot_source_param_idx(slot)] = SOURCE_OFF as f32;
        }
        state[IDX_PREV_GATE] = 1.0;
        let mut gate = [0.0f32; 64];
        let velocity = [1.0f32; 64];
        let trigger = [0.0f32; 64];
        gate[0] = 1.0;
        gate[1] = 1.0;
        gate[2] = 1.0;

        let outputs = render_voice_modulator_with_gate(
            &mut state,
            6,
            gate,
            velocity,
            trigger,
            [[0.0; 64]; EXT_INPUT_COUNT],
        );

        assert!(outputs[0][0] > 0.0);
        assert!(outputs[0][2] > 0.0);
        assert_eq!(state[IDX_PREV_GATE], 0.0);
    }

    /// The rewritten drift picks full-range random targets and glides between
    /// them, so its output covers the unipolar range at every rate — the old
    /// one-pole design scaled its target by 0.08 and looked broken at max rate.
    #[test]
    fn drift_covers_the_full_range_at_max_rate() {
        let mut state = init_state();
        state[slot_source_param_idx(3)] = SOURCE_DRIFT as f32;
        state[slot_param_idx(3, PARAM_DRIFT_RATE)] = DRIFT_RATE_MAX_HZ;
        let mut min = f32::MAX;
        let mut max = f32::MIN;
        // Two seconds at 48 kHz: sixteen targets at 8 Hz.
        for _ in 0..1500 {
            let outputs = render_voice_modulator(&mut state, 64, [[0.0; 64]; EXT_INPUT_COUNT]);
            for value in outputs[3] {
                min = min.min(value);
                max = max.max(value);
            }
        }
        assert!(min < 0.25, "drift min {min}");
        assert!(max > 0.75, "drift max {max}");
    }

    #[test]
    fn drift_glides_without_jumps() {
        let mut state = init_state();
        state[slot_source_param_idx(3)] = SOURCE_DRIFT as f32;
        state[slot_param_idx(3, PARAM_DRIFT_RATE)] = DRIFT_RATE_MAX_HZ;
        let mut previous = None;
        for _ in 0..400 {
            let outputs = render_voice_modulator(&mut state, 64, [[0.0; 64]; EXT_INPUT_COUNT]);
            for value in outputs[3] {
                if let Some(previous) = previous {
                    // 8 Hz over a ±1 swing is at most ~0.0005 per sample.
                    assert!((value - previous as f32).abs() < 0.002, "drift jumped {previous} -> {value}");
                }
                previous = Some(value);
            }
        }
    }

    #[test]
    fn drift_value_is_a_raised_cosine_between_targets() {
        assert_eq!(drift_value(-1.0, 1.0, 0.0), -1.0);
        assert!((drift_value(-1.0, 1.0, 0.5)).abs() < 1e-6);
        assert_eq!(drift_value(-1.0, 1.0, 1.0), 1.0);
    }

    #[test]
    fn lfo_phase_param_offsets_the_shape() {
        let mut base = init_state();
        base[slot_param_idx(0, PARAM_LFO_SHAPE)] = SHAPE_SINE as f32;
        base[slot_param_idx(0, PARAM_LFO_RATE_HZ)] = 0.01;
        let mut shifted = base;
        shifted[slot_lfo_phase_param_idx(0)] = 90.0;
        let base_out = render_voice_modulator(&mut base, 64, [[0.0; 64]; EXT_INPUT_COUNT]);
        let shifted_out = render_voice_modulator(&mut shifted, 64, [[0.0; 64]; EXT_INPUT_COUNT]);
        // sin(0) = 0 -> 0.5 unipolar; sin(90°) = 1 -> 1.0.
        assert!((base_out[0][0] - 0.5).abs() < 0.01, "{}", base_out[0][0]);
        assert!((shifted_out[0][0] - 1.0).abs() < 0.01, "{}", shifted_out[0][0]);
        assert!((lfo_effective_phase(0.9, 90.0) - 0.15).abs() < 1e-5);
    }

    #[test]
    fn lfo_phase_params_are_appended_after_the_slot_block() {
        let params = param_descriptors();
        let names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
        let phase_start = names
            .iter()
            .position(|name| *name == "mod1_lfo_phase")
            .expect("mod1_lfo_phase");
        assert_eq!(
            &names[phase_start..phase_start + SLOT_COUNT],
            &["mod1_lfo_phase", "mod2_lfo_phase", "mod3_lfo_phase", "mod4_lfo_phase"],
        );
        assert_eq!(
            params[phase_start].node_param_idx,
            MOD_PARAM_BASE + PARAM_LFO_PHASE_BASE as u32
        );
        assert_eq!(source_type_name_from_param_name("mod2_lfo_phase"), Some("lfo"));
        assert_eq!(source_param_display_name("mod2_lfo_phase"), "phase");
        let values = params.iter().map(|param| param.default).collect::<Vec<_>>();
        let selected = selected_source_param_indices(&params, |idx, _| values[idx])
            .into_iter()
            .map(|idx| params[idx].name.as_str())
            .collect::<Vec<_>>();
        assert!(selected.contains(&"mod1_lfo_phase"));
        assert!(!selected.contains(&"mod2_lfo_phase"), "slot 2 defaults to env");
    }

    #[test]
    fn display_tail_publishes_each_slot_cycle_position() {
        let mut state = init_state();
        state[slot_lfo_phase_param_idx(0)] = 180.0;
        let _ = render_voice_modulator(&mut state, 64, [[0.0; 64]; EXT_INPUT_COUNT]);
        let lfo = state[STATE_DISPLAY_SLOT_PHASE];
        assert!(
            (lfo - lfo_effective_phase(state[slot_state_idx(0, IDX_LFO_PHASE)], 180.0)).abs()
                < 1e-6,
            "lfo display phase {lfo}"
        );
        assert!(lfo > 0.5 && lfo < 0.51, "offset by half a cycle, got {lfo}");
        assert_eq!(state[STATE_DISPLAY_SLOT_PHASE + 1], DISPLAY_PHASE_NONE, "env has no cycle");
        let rand = state[STATE_DISPLAY_SLOT_PHASE + 2];
        assert!((0.0..1.0).contains(&rand), "rand progress {rand}");
        let drift = state[STATE_DISPLAY_SLOT_PHASE + 3];
        assert!((0.0..1.0).contains(&drift), "drift progress {drift}");

        state[slot_source_param_idx(0)] = SOURCE_OFF as f32;
        let _ = render_voice_modulator(&mut state, 64, [[0.0; 64]; EXT_INPUT_COUNT]);
        assert_eq!(state[STATE_DISPLAY_SLOT_PHASE], DISPLAY_PHASE_NONE);
    }

    /// Input-clocked block with a fixed gate: the bar phase input is the
    /// caller's ramp, the increment says the clock is advancing.
    fn run_input_clocked_synced_block(
        state: &mut [f32; STATE_SIZE],
        bar: [f32; 64],
        gate: f32,
    ) -> [f32; 64] {
        let gate_in = [gate; 64];
        let pitch = [440.0f32; 64];
        let velocity = [1.0f32; 64];
        let zeros = [0.0f32; 64];
        let inc = [1.0 / 640.0f32; 64];
        let mut outs = [[0.0f32; 64]; NUM_OUTPUTS];
        let inputs = [
            gate_in.as_ptr() as *mut f32,
            pitch.as_ptr() as *mut f32,
            velocity.as_ptr() as *mut f32,
            zeros.as_ptr() as *mut f32,
            zeros.as_ptr() as *mut f32,
            zeros.as_ptr() as *mut f32,
            zeros.as_ptr() as *mut f32,
            zeros.as_ptr() as *mut f32,
            bar.as_ptr() as *mut f32,
            inc.as_ptr() as *mut f32,
        ];
        let mut out_ptrs = [std::ptr::null_mut::<f32>(); NUM_OUTPUTS];
        for (slot, out) in outs.iter_mut().enumerate() {
            out_ptrs[slot] = out.as_mut_ptr();
        }
        unsafe {
            voice_modulator_process(
                inputs.as_ptr(),
                out_ptrs.as_ptr(),
                64,
                state.as_mut_ptr().cast(),
                std::ptr::null_mut(),
            );
        }
        outs[0]
    }

    /// One bar = 640 frames = 10 blocks; block `block` of that ramp.
    fn bar_phase_block(block: usize) -> [f32; 64] {
        let mut bar = [0.0f32; 64];
        for (i, v) in bar.iter_mut().enumerate() {
            *v = (block * 64 + i) as f32 / 640.0;
        }
        bar
    }

    fn input_clocked_synced_saw_state(division: SyncDivision) -> [f32; STATE_SIZE] {
        let mut state = init_state();
        state[slot_param_idx(0, PARAM_LFO_SYNC)] = 1.0;
        state[slot_param_idx(0, PARAM_LFO_DIV)] = sync_division_index(division);
        state[slot_param_idx(0, PARAM_LFO_SHAPE)] = SHAPE_SAW as f32;
        state[IDX_TRANSPORT_CLOCK_SOURCE] = TRANSPORT_CLOCK_SOURCE_INPUT;
        state
    }

    /// A mod resync is deferred to the bar line, so the frame before the reset
    /// sits near phase 1 and the frame after it near phase 0. That step must
    /// not read as a bar wrap: a freshly resynced 4-bar LFO starts at 0, not
    /// a quarter of the way through its cycle.
    #[test]
    fn mod_reset_does_not_count_the_stale_pre_reset_phase_as_a_bar_wrap() {
        let mut state = input_clocked_synced_saw_state(SyncDivision::FourBars);
        // Run to the end of a bar so the latched phase is near 1.
        for block in 0..10 {
            let _ = run_input_clocked_synced_block(&mut state, bar_phase_block(block), 1.0);
        }
        state[PARAM_RESET_COUNTER] = 1.0;
        let out = run_input_clocked_synced_block(&mut state, bar_phase_block(0), 1.0);
        assert!(out[0] < 0.01, "resynced 4-bar LFO should start at 0, got {}", out[0]);
        assert_eq!(state[IDX_BAR_COUNT], 0.0);
    }

    /// The scheduler's bar change and the host clock's wrap are not
    /// sample-aligned: when the reset lands a few frames *before* the wrap,
    /// the wrap that follows is the start of bar 0, not bar 1.
    #[test]
    fn mod_reset_just_before_the_bar_wrap_starts_at_bar_zero() {
        let mut state = input_clocked_synced_saw_state(SyncDivision::FourBars);
        for block in 0..9 {
            let _ = run_input_clocked_synced_block(&mut state, bar_phase_block(block), 1.0);
        }
        // Reset lands at the top of a block that wraps half way through.
        let mut bar = [0.0f32; 64];
        for (i, v) in bar.iter_mut().enumerate() {
            *v = ((9 * 64 + 32 + i) as f32 / 640.0).fract();
        }
        state[PARAM_RESET_COUNTER] = 1.0;
        let out = run_input_clocked_synced_block(&mut state, bar, 1.0);
        assert!(out[32] < 0.01, "bar 0 should begin at the wrap, got {}", out[32]);
        assert_eq!(state[IDX_BAR_COUNT], 0.0);
    }

    /// Blocks a node skips (every source Off here, the idle sampler / disabled
    /// custom voice returns take the same path) still count their bar wraps,
    /// so a 2-bar LFO that becomes audible in bar 1 renders bar 1, not bar 0.
    #[test]
    fn skipped_blocks_still_count_bar_wraps() {
        let mut state = input_clocked_synced_saw_state(SyncDivision::TwoBars);
        state[slot_param_idx(0, PARAM_LFO_SYNC)] = 1.0;
        let live_source = state[slot_source_param_idx(0)];
        state[slot_source_param_idx(0)] = SOURCE_OFF as f32;
        for slot in 1..SLOT_COUNT {
            state[slot_source_param_idx(slot)] = SOURCE_OFF as f32;
        }
        // Bar 0 passes entirely through the all-off early return.
        for block in 0..10 {
            let out = run_input_clocked_synced_block(&mut state, bar_phase_block(block), 1.0);
            assert!(out.iter().all(|v| *v == 0.0));
        }
        // Bar 1 begins: the wrap from block 9 to block 0 must be on record.
        state[slot_source_param_idx(0)] = live_source;
        let out = run_input_clocked_synced_block(&mut state, bar_phase_block(0), 1.0);
        assert_eq!(state[IDX_BAR_COUNT], 1.0);
        assert!(
            (out[0] - 0.5).abs() < 0.02,
            "second bar of a 2-bar cycle should start half way, got {}",
            out[0]
        );
    }

    /// A sampler voice waiting for its first gate skips rendering frame by
    /// frame; those frames still count bar wraps.
    #[test]
    fn sampler_voice_waiting_for_its_gate_still_counts_bar_wraps() {
        let mut state = init_sampler_voice_state(0, 0);
        state[slot_param_idx(0, PARAM_LFO_SYNC)] = 1.0;
        state[slot_param_idx(0, PARAM_LFO_DIV)] = sync_division_index(SyncDivision::TwoBars);
        state[slot_param_idx(0, PARAM_LFO_SHAPE)] = SHAPE_SAW as f32;
        state[IDX_TRANSPORT_CLOCK_SOURCE] = TRANSPORT_CLOCK_SOURCE_INPUT;
        // The voice is marked active so the block is rendered, but the gate
        // stays low: every frame takes the not-yet-started skip.
        SAMPLER_ACTIVE_MASKS[0].fetch_or(1, Ordering::AcqRel);
        for block in 0..10 {
            let _ = run_input_clocked_synced_block(&mut state, bar_phase_block(block), 0.0);
        }
        // Bar 1 begins: the wrap back to block 0 is the one to count.
        let _ = run_input_clocked_synced_block(&mut state, bar_phase_block(0), 0.0);
        SAMPLER_ACTIVE_MASKS[0].fetch_and(!1, Ordering::AcqRel);
        assert_eq!(state[IDX_BAR_COUNT], 1.0);
    }
}
#[cfg(test)]
mod retrigger_tests {
    use super::*;

    #[test]
    fn retrigger_resets_the_running_phase_on_gate_rise_and_on_trigger_pulse() {
        let mut state = [0.0f32; STATE_SIZE];
        unsafe {
            voice_modulator_init(state.as_mut_ptr().cast(), 48_000, 64, std::ptr::null());
        }
        state[slot_param_idx(0, PARAM_LFO_RETRIGGER)] = 1.0;
        state[slot_param_idx(0, PARAM_LFO_RATE_HZ)] = 20.0;
        let pitch = [440.0f32; 64];
        let velocity = [1.0f32; 64];
        let zeros = [0.0f32; 64];
        let run = |state: &mut [f32; STATE_SIZE], gate: [f32; 64], trigger: [f32; 64]| {
            let mut outs = [[0.0f32; 64]; NUM_OUTPUTS];
            let inputs = [
                gate.as_ptr() as *mut f32,
                pitch.as_ptr() as *mut f32,
                velocity.as_ptr() as *mut f32,
                trigger.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
            ];
            let mut out_ptrs = [std::ptr::null_mut::<f32>(); NUM_OUTPUTS];
            for (slot, out) in outs.iter_mut().enumerate() {
                out_ptrs[slot] = out.as_mut_ptr();
            }
            unsafe {
                voice_modulator_process(
                    inputs.as_ptr(),
                    out_ptrs.as_ptr(),
                    64,
                    state.as_mut_ptr().cast(),
                    std::ptr::null_mut(),
                );
            }
            outs
        };
        let gate_on = [1.0f32; 64];
        run(&mut state, gate_on, zeros);
        run(&mut state, gate_on, zeros);
        let advanced = state[slot_state_idx(0, IDX_LFO_PHASE)];
        assert!(advanced > 0.04, "phase should have advanced, got {advanced}");
        // Trigger pulse mid-block while the gate stays high (voice steal).
        let mut trigger = [0.0f32; 64];
        trigger[10] = 1.0;
        run(&mut state, gate_on, trigger);
        let after = state[slot_state_idx(0, IDX_LFO_PHASE)];
        let expected = 54.0 * 20.0 / 48_000.0;
        assert!((after - expected).abs() < 1e-4, "after trigger {after} vs {expected}");
        // Gate drop + rise.
        run(&mut state, zeros, zeros);
        run(&mut state, gate_on, zeros);
        let after_rise = state[slot_state_idx(0, IDX_LFO_PHASE)];
        assert!(after_rise < 0.03, "gate rise should reset, got {after_rise}");
    }

    /// Sync mode used to ignore retrigger (phase came straight from the bar),
    /// so "retrig ON" audibly did nothing while the transport ran. With
    /// retrigger on, the synced cycle restarts at the note.
    #[test]
    fn synced_lfo_retrigger_anchors_the_cycle_to_the_note() {
        let mut state = [0.0f32; STATE_SIZE];
        unsafe {
            voice_modulator_init(state.as_mut_ptr().cast(), 48_000, 64, std::ptr::null());
        }
        state[slot_param_idx(0, PARAM_LFO_SYNC)] = 1.0;
        state[slot_param_idx(0, PARAM_LFO_DIV)] = sync_division_index(SyncDivision::Whole);
        state[slot_param_idx(0, PARAM_LFO_SHAPE)] = SHAPE_SAW as f32;
        state[IDX_TRANSPORT_CLOCK_SOURCE] = TRANSPORT_CLOCK_SOURCE_INPUT;
        let pitch = [440.0f32; 64];
        let velocity = [1.0f32; 64];
        let zeros = [0.0f32; 64];
        let gate_on = [1.0f32; 64];
        // Transport parked at 0.6 of the bar and advancing.
        let bar = [0.6f32; 64];
        let inc = [1.0e-6f32; 64];
        let run = |state: &mut [f32; STATE_SIZE], gate: [f32; 64]| {
            let mut outs = [[0.0f32; 64]; NUM_OUTPUTS];
            let inputs = [
                gate.as_ptr() as *mut f32,
                pitch.as_ptr() as *mut f32,
                velocity.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                bar.as_ptr() as *mut f32,
                inc.as_ptr() as *mut f32,
            ];
            let mut out_ptrs = [std::ptr::null_mut::<f32>(); NUM_OUTPUTS];
            for (slot, out) in outs.iter_mut().enumerate() {
                out_ptrs[slot] = out.as_mut_ptr();
            }
            unsafe {
                voice_modulator_process(
                    inputs.as_ptr(),
                    out_ptrs.as_ptr(),
                    64,
                    state.as_mut_ptr().cast(),
                    std::ptr::null_mut(),
                );
            }
            outs
        };
        // Retrigger off: bar-locked, phase 0.6 -> saw 0.2 -> unipolar 0.6.
        let locked = run(&mut state, gate_on);
        assert!((locked[0][0] - 0.6).abs() < 1e-3, "bar-locked, got {}", locked[0][0]);
        // Retrigger on, new note at the same transport position: cycle restarts.
        state[slot_param_idx(0, PARAM_LFO_RETRIGGER)] = 1.0;
        run(&mut state, zeros);
        let anchored = run(&mut state, gate_on);
        assert!(anchored[0][0] < 0.01, "should restart at the note, got {}", anchored[0][0]);
        // Turning retrigger back off re-locks to the bar.
        state[slot_param_idx(0, PARAM_LFO_RETRIGGER)] = 0.0;
        let relocked = run(&mut state, gate_on);
        assert!((relocked[0][0] - 0.6).abs() < 1e-3, "re-locked, got {}", relocked[0][0]);
    }

    /// A synced division longer than a bar must not restart at every bar
    /// line: the modulator counts bar wraps so a 2-bar cycle spans two bars.
    #[test]
    fn multi_bar_sync_division_spans_bars_without_restarting() {
        let mut state = [0.0f32; STATE_SIZE];
        unsafe {
            voice_modulator_init(state.as_mut_ptr().cast(), 48_000, 64, std::ptr::null());
        }
        state[slot_param_idx(0, PARAM_LFO_SYNC)] = 1.0;
        state[slot_param_idx(0, PARAM_LFO_DIV)] = sync_division_index(SyncDivision::TwoBars);
        state[slot_param_idx(0, PARAM_LFO_SHAPE)] = SHAPE_SAW as f32;
        state[IDX_TRANSPORT_CLOCK_SOURCE] = TRANSPORT_CLOCK_SOURCE_INPUT;
        let pitch = [440.0f32; 64];
        let velocity = [1.0f32; 64];
        let zeros = [0.0f32; 64];
        let gate_on = [1.0f32; 64];
        let inc = [1.0 / 640.0f32; 64];
        let run = |state: &mut [f32; STATE_SIZE], bar: [f32; 64]| {
            let mut outs = [[0.0f32; 64]; NUM_OUTPUTS];
            let inputs = [
                gate_on.as_ptr() as *mut f32,
                pitch.as_ptr() as *mut f32,
                velocity.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                zeros.as_ptr() as *mut f32,
                bar.as_ptr() as *mut f32,
                inc.as_ptr() as *mut f32,
            ];
            let mut out_ptrs = [std::ptr::null_mut::<f32>(); NUM_OUTPUTS];
            for (slot, out) in outs.iter_mut().enumerate() {
                out_ptrs[slot] = out.as_mut_ptr();
            }
            unsafe {
                voice_modulator_process(
                    inputs.as_ptr(),
                    out_ptrs.as_ptr(),
                    64,
                    state.as_mut_ptr().cast(),
                    std::ptr::null_mut(),
                );
            }
            outs[0]
        };
        // Two bars, each 640 frames = 10 blocks of a ramping bar phase.
        let mut trace = Vec::new();
        for _bar in 0..2 {
            for block in 0..10 {
                let mut bar = [0.0f32; 64];
                for (i, v) in bar.iter_mut().enumerate() {
                    *v = (block * 64 + i) as f32 / 640.0;
                }
                trace.extend_from_slice(&run(&mut state, bar));
            }
        }
        // Saw rises monotonically across both bars: no drop at the bar line.
        let bar_line = 640;
        assert!(
            trace[bar_line] > trace[bar_line - 1] - 0.01,
            "phase reset at the bar line: {} -> {}",
            trace[bar_line - 1],
            trace[bar_line]
        );
        assert!((trace[bar_line] - 0.5).abs() < 0.02, "half way at bar 2, got {}", trace[bar_line]);
        assert!(trace[1279] > 0.95, "end of the 2-bar cycle, got {}", trace[1279]);
    }
}

/// The idle fast path (eseq-ka5t.16) against the reference, through a live
/// graph: gatepitch feeding a sampler voice modulator and a custom engine
/// voice modulator, across idle -> trigger -> release -> idle, with retrigs
/// at block boundaries, bar wraps while idle and a mod reset while idle.
#[cfg(test)]
mod idle_fast_path_tests {
    use super::*;
    use crate::audiograph as graph;
    use crate::effects::gatepitch as gp;
    use std::sync::atomic::AtomicU64;

    pub(super) static DECLARED_RAMP_SKIPS: AtomicU64 = AtomicU64::new(0);
    pub(super) static DECLARED_GATE_CHECKS: AtomicU64 = AtomicU64::new(0);

    const BLOCK: usize = 128;
    /// Observed lanes: 4 outputs per modulator, then gatepitch gate, trigger, clock.
    const LANES: usize = 2 * NUM_OUTPUTS + 3;
    const TRACK: usize = 5;
    const ENGINE: usize = 7;

    unsafe extern "C" fn observer_process(
        inp: *const *mut f32,
        _out: *const *mut f32,
        nframes: c_int,
        state: *mut c_void,
        _buffers: *mut c_void,
    ) {
        let s = state as *mut f32;
        for lane in 0..LANES {
            for frame in 0..(nframes as usize).min(BLOCK) {
                *s.add(lane * BLOCK + frame) = *(*inp.add(lane)).add(frame);
            }
        }
    }

    struct Run {
        frames: Vec<[f32; LANES * BLOCK]>,
        states: Vec<[[f32; STATE_SIZE]; 2]>,
    }

    fn run(reference: bool) -> Run {
        let _force = crate::effects::tail_sleep::ForceAwake::set(if reference {
            crate::effects::tail_sleep::FORCE_REFERENCE_VOICE_CONTROL
        } else {
            0
        });
        graph::initialize_engine_for_test(BLOCK as c_int, 48_000);
        let lg = unsafe { graph::create_live_graph(32, BLOCK as c_int, c"idle-voice-control".as_ptr(), 1) };
        assert!(!lg.is_null());
        let gp_id = unsafe {
            graph::add_node(lg, gp::gatepitch_vtable(), gp::GATEPITCH_STATE_SIZE * 4,
                c"gp".as_ptr(), 0, gp::OUTPUT_COUNT as c_int, std::ptr::null(), 0)
        };
        let sampler_init = sampler_voice_initial_state(TRACK, 0);
        let custom_init = custom_engine_initial_state(ENGINE, 0);
        let mods = [sampler_init, custom_init].map(|init| unsafe {
            graph::add_node(lg, voice_modulator_vtable(), STATE_SIZE * 4, c"mod".as_ptr(),
                INPUT_COUNT as c_int, NUM_OUTPUTS as c_int,
                (&init as *const VoiceModulatorInitialState).cast(),
                std::mem::size_of::<VoiceModulatorInitialState>())
        });
        let observer = unsafe {
            graph::add_node(lg,
                graph::NodeVTable { process: Some(observer_process), ..graph::NodeVTable::default() },
                LANES * BLOCK * 4, c"observer".as_ptr(), LANES as c_int, 0, std::ptr::null(), 0)
        };
        assert!(gp_id > 0 && mods.iter().all(|id| *id > 0) && observer > 0);
        for (index, &mod_id) in mods.iter().enumerate() {
            unsafe {
                for port in gp::OUTPUT_GATE..=gp::OUTPUT_TRIGGER {
                    let port = port as c_int;
                    assert!(graph::graph_connect(lg, gp_id, port, mod_id, port));
                }
                assert!(graph::graph_connect(lg, gp_id, gp::OUTPUT_CLOCK_PHASE as c_int,
                    mod_id, INPUT_TRANSPORT_BAR_PHASE as c_int));
                assert!(graph::graph_connect(lg, gp_id, gp::OUTPUT_CLOCK_INC as c_int,
                    mod_id, INPUT_TRANSPORT_BAR_PHASE_INC as c_int));
                for port in 0..NUM_OUTPUTS {
                    assert!(graph::graph_connect(lg, mod_id, port as c_int, observer,
                        (index * NUM_OUTPUTS + port) as c_int));
                }
            }
        }
        for (port, lane) in [(gp::OUTPUT_GATE, 0), (gp::OUTPUT_TRIGGER, 1), (gp::OUTPUT_CLOCK_PHASE, 2)] {
            assert!(unsafe { graph::graph_connect(lg, gp_id, port as c_int, observer,
                (2 * NUM_OUTPUTS + lane) as c_int) });
        }
        let param = |logical_id: c_int, idx: usize, fvalue: f32| unsafe {
            assert!(graph::params_push_wrapper(lg, graph::ParamMsg {
                idx: idx as u64, logical_id: logical_id as u64, fvalue,
            }));
        };
        for &mod_id in &mods {
            // Slot 0: a 4-bar synced saw, which reads the bar count.
            param(mod_id, slot_param_idx(0, PARAM_LFO_SYNC), 1.0);
            param(mod_id, slot_param_idx(0, PARAM_LFO_DIV), sync_division_index(SyncDivision::FourBars));
            param(mod_id, slot_param_idx(0, PARAM_LFO_SHAPE), SHAPE_SAW as f32);
            param(mod_id, slot_param_idx(1, PARAM_ENV_RELEASE_MS), 30.0);
        }
        let event = |frame_offset: u32, kind: u32, aux: &[f32]| {
            let mut event = graph::GraphBlockEvent {
                logical_id: gp_id as u64, frame_offset, sequence: frame_offset, kind,
                aux_count: aux.len() as u32, aux: [0.0; graph::GBE_AUX_CAP],
            };
            event.aux[..aux.len()].copy_from_slice(aux);
            assert!(unsafe { graph::push_block_event(lg, event) });
        };
        unsafe {
            assert!(graph::add_node_to_watchlist(lg, observer));
            for &mod_id in &mods {
                assert!(graph::add_node_to_watchlist(lg, mod_id));
            }
        }
        // A bar every 11.5 blocks, so wraps land mid-block, idle and playing.
        let inc = 1.0 / (BLOCK as f64 * 11.5);
        let mut out = Run { frames: Vec::new(), states: Vec::new() };
        let mut output = vec![0.0f32; BLOCK];
        for block in 0..140usize {
            let phase = ((block * BLOCK) as f64 * inc).fract() as f32;
            param(gp_id, gp::PARAM_CLOCK_PHASE as usize, phase);
            param(gp_id, gp::PARAM_CLOCK_INC as usize, inc as f32);
            // (sampler active, custom voice runs): the pools' view of the voice.
            let playing = matches!(block, 20..=29 | 45..=59 | 71..=79 | 100..=104);
            set_sampler_active_mask(TRACK, playing as u64);
            crate::lisp_host::set_dgen_engine_enabled_voices(ENGINE, playing as usize);
            match block {
                20 | 45 => event(0, graph::GBE_NOTE_ON, &[220.0, 0.8]),
                26 => event(37, graph::GBE_GATE_OFF, &[]),
                // Retrig exactly on the block boundary, then on its last frame.
                50 => {
                    event(0, graph::GBE_GATE_OFF, &[]);
                    event(0, graph::GBE_NOTE_ON, &[330.0, 0.6]);
                }
                52 => event(BLOCK as u32 - 1, graph::GBE_NOTE_ON, &[440.0, 1.0]),
                55 => event(64, graph::GBE_GATE_OFF, &[]),
                // A gate in a block whose voice is not marked active yet.
                70 => event(BLOCK as u32 - 1, graph::GBE_NOTE_ON, &[110.0, 0.5]),
                75 => event(0, graph::GBE_GATE_OFF, &[]),
                // A mod reset while idle.
                90 => {
                    for &mod_id in &mods {
                        param(mod_id, PARAM_RESET_COUNTER, 1.0);
                    }
                }
                100 => event(3, graph::GBE_NOTE_ON, &[550.0, 0.9]),
                103 => event(BLOCK as u32 - 1, graph::GBE_GATE_OFF, &[]),
                // A gate held by param, with no event and the voice not
                // marked active: constant-high lanes the declared check reads.
                110 => param(gp_id, gp::PARAM_GATE as usize, 1.0),
                115 => param(gp_id, gp::PARAM_GATE as usize, 0.0),
                _ => {}
            }
            unsafe { graph::process_next_block(lg, output.as_mut_ptr(), BLOCK as c_int) };
            let read = |id: c_int, into: &mut [f32]| unsafe {
                let mut size = 0;
                assert!(graph::get_node_state_into(lg, id, into.as_mut_ptr().cast(),
                    std::mem::size_of_val(into), &mut size));
                assert_eq!(size, std::mem::size_of_val(into));
            };
            let mut frames = [0.0f32; LANES * BLOCK];
            read(observer, &mut frames);
            let mut states = [[0.0f32; STATE_SIZE]; 2];
            for (state, &mod_id) in states.iter_mut().zip(&mods) {
                read(mod_id, state);
            }
            out.frames.push(frames);
            out.states.push(states);
        }
        unsafe { graph::destroy_live_graph(lg) };
        set_sampler_active_mask(TRACK, 0);
        out
    }

    #[test]
    fn idle_fast_path_matches_reference_through_trigger_release_and_retrig() {
        // The counters are process-wide; start from zero so another test in
        // the same binary (plain `cargo test`) cannot leak counts in.
        DECLARED_RAMP_SKIPS.store(0, Ordering::Relaxed);
        DECLARED_GATE_CHECKS.store(0, Ordering::Relaxed);
        let reference = run(true);
        assert_eq!(DECLARED_RAMP_SKIPS.load(Ordering::Relaxed), 0);
        assert_eq!(DECLARED_GATE_CHECKS.load(Ordering::Relaxed), 0);
        let fast = run(false);
        assert!(DECLARED_RAMP_SKIPS.load(Ordering::Relaxed) > 100, "idle blocks must take the declared-ramp skip");
        assert!(DECLARED_GATE_CHECKS.load(Ordering::Relaxed) > 50, "idle blocks must read the declared gate");
        for (block, (a, b)) in reference.frames.iter().zip(&fast.frames).enumerate() {
            for (index, (x, y)) in a.iter().zip(b).enumerate() {
                assert_eq!(x.to_bits(), y.to_bits(),
                    "block {block} lane {} frame {}", index / BLOCK, index % BLOCK);
            }
        }
        for (block, (a, b)) in reference.states.iter().zip(&fast.states).enumerate() {
            for voice in 0..2 {
                // The lane cache is keyed by graph-local IO generations.
                for idx in 0..OUTPUT_LANE_CACHE {
                    assert_eq!(a[voice][idx].to_bits(), b[voice][idx].to_bits(),
                        "block {block} voice {voice} state[{idx}]");
                }
            }
        }
        // The scenario reaches the states it is meant to: bars counted while
        // idle, and both voices sounding then silent.
        let last = &fast.states[fast.states.len() - 1];
        assert!(last[0][IDX_BAR_COUNT] >= 3.0, "bar count {}", last[0][IDX_BAR_COUNT]);
        let lane_peak = |block: usize, lane: usize| fast.frames[block][lane * BLOCK..(lane + 1) * BLOCK]
            .iter().fold(0.0f32, |peak, v| peak.max(v.abs()));
        assert!(lane_peak(22, 1) > 0.1 && lane_peak(22, NUM_OUTPUTS + 1) > 0.1, "envelopes sound while playing");
        assert_eq!(lane_peak(130, 1), 0.0);
    }
}
