//! Built-in modulator-track instrument and modulation-input DSP nodes.

use std::os::raw::{c_int, c_void};

use crate::audiograph::NodeVTable;
use crate::effects::{
    EffectDescriptor, InstrumentModulationTarget, InstrumentModulatorDescriptor, ParamDescriptor, ParamKind,
    ParamScaling, SyncDivision,
};
use crate::instruments::voice_modulator as vm;

mod engine;
#[cfg(test)]
mod tests;

pub use engine::*;

/// Both mod-port tap nodes keep one float: the block peak of what they just
/// passed, read at meter rate by the UI to light the port (eseq mod-port glow).
pub const MOD_TAP_STATE_LEVEL: usize = 0;
/// Track mod input clips add one cell: the `mod_trigger_lanes` lane this
/// clip publishes to, plus one (0 = never publishes, as on buses). Set from
/// `ModInClipInitialState` at creation and re-pushed after a track reindex.
pub const MOD_IN_CLIP_STATE_PUBLISH: usize = 1;
pub const MOD_IN_CLIP_STATE_SIZE: usize = 2;

/// `add_node` initial state for a track's mod input clip.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct ModInClipInitialState {
    pub level: f32,
    pub publish: f32,
}

const _: () = assert!(
    std::mem::size_of::<ModInClipInitialState>() == MOD_IN_CLIP_STATE_SIZE * std::mem::size_of::<f32>()
);

impl ModInClipInitialState {
    pub fn for_track_input(track: usize, input: usize) -> Self {
        Self { level: 0.0, publish: mod_in_clip_publish_value(track, input) }
    }
}

/// The `MOD_IN_CLIP_STATE_PUBLISH` value for a track's mod input.
pub fn mod_in_clip_publish_value(track: usize, input: usize) -> f32 {
    super::mod_trigger_lanes::lane_index(track, input).map_or(0.0, |lane| (lane + 1) as f32)
}
pub const MOD_OUT_TAP_STATE_SIZE: usize = 1;

unsafe extern "C" fn mod_tap_init(
    state: *mut c_void,
    _sample_rate: c_int,
    _max_block: c_int,
    _init_msg: *const c_void,
) {
    if !state.is_null() {
        *(state as *mut f32).add(MOD_TAP_STATE_LEVEL) = 0.0;
    }
}

/// Track/bus modulation input: the audiograph sums every source connected to
/// this input, and the clip keeps the sum inside the unit range the voice
/// modulators expect. The block peak of the clipped sum is published for the
/// port light.
unsafe extern "C" fn mod_in_clip_process(
    inp: *const *mut f32,
    out: *const *mut f32,
    nframes: c_int,
    state: *mut c_void,
    _buffers: *mut c_void,
) {
    let clip_lane = if state.is_null() {
        None
    } else {
        let cell = *(state as *const f32).add(MOD_IN_CLIP_STATE_PUBLISH);
        (cell >= 1.0).then(|| cell as usize - 1)
    };
    // Mod input roles (docs/mod-input-roles-spec.md): an armed track's clips
    // hand their external cable block to the audio callback for trigger
    // detection and sequencer-device ext1..4 input (never self-feeding back the
    // track's own sequencer mod output).
    let publish_lane = clip_lane.filter(|lane| super::mod_trigger_lanes::lane_armed(*lane));
    let seq_lane = clip_lane.filter(|lane| super::seq_mod_lanes::lane_active(*lane));
    let ext_silent = crate::effects::silence::inputs_silent();
    if ext_silent && seq_lane.is_none() {
        crate::effects::silence::emit(out, 1, nframes);
        if !state.is_null() {
            *(state as *mut f32).add(MOD_TAP_STATE_LEVEL) = 0.0;
        }
        if let Some(lane) = publish_lane {
            super::mod_trigger_lanes::publish(lane, None);
        }
        return;
    }
    let input = *inp.add(0);
    let output = *out.add(0);
    let frames = nframes.max(0) as usize;
    let mut peak = 0.0_f32;
    if let Some(seq_lane) = seq_lane {
        // When a sequencer mod lane is active, publish only the external cable
        // signal to `mod_trigger_lanes` so cross-track cables never loop back.
        if let Some(lane) = publish_lane {
            if ext_silent {
                super::mod_trigger_lanes::publish(lane, None);
            } else {
                let mut ext_buf = [0.0_f32; super::mod_trigger_lanes::LANE_FRAMES];
                let count = frames.min(ext_buf.len());
                for i in 0..count {
                    ext_buf[i] = (*input.add(i)).clamp(0.0, 1.0);
                }
                super::mod_trigger_lanes::publish(lane, Some(&ext_buf[..count]));
            }
        }
        for i in 0..frames {
            let ext_val = if ext_silent {
                0.0
            } else {
                (*input.add(i)).clamp(0.0, 1.0)
            };
            let seq_val = super::seq_mod_lanes::read_sample(seq_lane, i);
            let value = (ext_val + seq_val).clamp(0.0, 1.0);
            *output.add(i) = value;
            peak = peak.max(value);
        }
    } else {
        for i in 0..frames {
            let value = (*input.add(i)).clamp(0.0, 1.0);
            *output.add(i) = value;
            peak = peak.max(value);
        }
        if let Some(lane) = publish_lane {
            super::mod_trigger_lanes::publish(
                lane,
                Some(std::slice::from_raw_parts(output, frames)),
            );
        }
    }
    if !state.is_null() {
        *(state as *mut f32).add(MOD_TAP_STATE_LEVEL) = peak;
    }
}

unsafe extern "C" fn mod_in_clip_init(
    state: *mut c_void,
    _sample_rate: c_int,
    _max_block: c_int,
    init_msg: *const c_void,
) {
    if state.is_null() {
        return;
    }
    let initial = if init_msg.is_null() {
        ModInClipInitialState::default()
    } else {
        *(init_msg as *const ModInClipInitialState)
    };
    *(state as *mut ModInClipInitialState) = ModInClipInitialState { level: 0.0, ..initial };
}

/// Track modulation output hub: every mod route fans out from here. A plain
/// pass-through that also keeps the block peak (clamped to the unit range for
/// display) so the OUT port can light with what the track is sending.
unsafe extern "C" fn mod_out_tap_process(
    inp: *const *mut f32,
    out: *const *mut f32,
    nframes: c_int,
    state: *mut c_void,
    _buffers: *mut c_void,
) {
    let input = *inp.add(0);
    let output = *out.add(0);
    let mut peak = 0.0_f32;
    for i in 0..nframes as usize {
        let value = *input.add(i);
        *output.add(i) = value;
        peak = peak.max(value.clamp(0.0, 1.0));
    }
    if !state.is_null() {
        *(state as *mut f32).add(MOD_TAP_STATE_LEVEL) = peak;
    }
}

pub fn mod_in_clip_vtable() -> NodeVTable {
    NodeVTable {
        process: Some(mod_in_clip_process),
        init: Some(mod_in_clip_init),
        reset: None,
        migrate: None,
        ..NodeVTable::default()
    }
}

pub fn mod_out_tap_vtable() -> NodeVTable {
    NodeVTable {
        process: Some(mod_out_tap_process),
        init: Some(mod_tap_init),
        reset: None,
        migrate: None,
        ..NodeVTable::default()
    }
}

fn param(name: &str, min: f32, max: f32, default: f32, kind: ParamKind, scaling: ParamScaling, cell: usize) -> ParamDescriptor {
    ParamDescriptor {
        name: name.to_string(),
        min,
        max,
        default,
        kind,
        scaling,
        node_param_idx: cell as u32,
        node_param_span: 1,
        percent_ratio: false,
        host_control: None,
        ui_metadata: None,
    }
}

fn time_param(name: &str, max: f32, default: f32, cell: usize) -> ParamDescriptor {
    param(
        name,
        0.0,
        max,
        default,
        ParamKind::Continuous { unit: Some("ms".to_string()) },
        ParamScaling::Exponential,
        cell,
    )
}

fn unit_param(name: &str, min: f32, max: f32, default: f32, cell: usize) -> ParamDescriptor {
    param(name, min, max, default, ParamKind::Continuous { unit: None }, ParamScaling::Linear, cell)
}

fn toggle_param(name: &str, default: bool, cell: usize) -> ParamDescriptor {
    param(name, 0.0, 1.0, if default { 1.0 } else { 0.0 }, ParamKind::Boolean, ParamScaling::Linear, cell)
}

fn enum_param(name: &str, labels: &[&str], default: usize, cell: usize) -> ParamDescriptor {
    param(
        name,
        0.0,
        (labels.len() - 1) as f32,
        default as f32,
        ParamKind::Enum { labels: labels.iter().map(|label| label.to_string()).collect() },
        ParamScaling::Linear,
        cell,
    )
}

fn division_param(name: &str, default: SyncDivision, cell: usize) -> ParamDescriptor {
    let labels: Vec<&str> = SyncDivision::ALL.iter().map(|division| division.label()).collect();
    enum_param(name, &labels, default as usize, cell)
}

/// The node cell a descriptor param writes: the node's own params name their
/// cell directly, the embedded modulation slots' settings
/// (`vm::MOD_PARAM_BASE + k`) live inside the kernel block.
pub fn node_cell_for_param(node_param_idx: u32) -> u64 {
    match node_param_idx.checked_sub(vm::MOD_PARAM_BASE) {
        Some(kernel_idx) => STATE_KERNEL as u64 + kernel_idx as u64,
        None => node_param_idx as u64,
    }
}

pub const DESCRIPTOR_NAME: &str = "Modulator";

/// Whether `desc` is this instrument's descriptor (not merely something that
/// shares its name). Every param of it names a fixed node cell, which is what
/// lets a saved slot be restored cell by cell (`app/projects.rs`).
pub fn is_descriptor(desc: &EffectDescriptor) -> bool {
    desc.name == DESCRIPTOR_NAME
        && [PARAM_ENABLED, PARAM_RISE_MS, PARAM_FALL_MS]
            .iter()
            .zip(&desc.params)
            .filter(|(cell, param)| param.node_param_idx as u64 == **cell)
            .count()
            == 3
}

pub const MODE_LABELS: [&str; 4] = ["simple", "adsr", "curve", "lfo"];
pub const LFO_SHAPE_LABELS: [&str; LFO_SHAPE_COUNT] =
    ["triangle", "sine", "pulse", "sawtooth", "rand step", "rand ramp", "ramp down"];
pub const CURVE_TIME_LABELS: [&str; 2] = ["fixed", "stretch"];

/// The Modulator instrument. A saved slot whose layout differs from this one
/// is restored cell by cell (`is_descriptor`), so params may be added
/// anywhere as long as no existing param's cell changes; keep the original
/// `enabled / rise / fall` first all the same, since in-session snapshots
/// carry their leading params over by position.
///
/// The block after the mode's own controls is the embedded modulation slots'
/// settings (`modN_*`, as on any instrument) followed by one depth lane per
/// slot for each `MOD_DESTS` entry.
pub fn descriptor() -> EffectDescriptor {
    let mut params = vec![
        EffectDescriptor::enabled_param(PARAM_ENABLED as u32, 1.0),
        time_param("rise", RISE_FALL_MAX_MS, 1.0, engine::STATE_RISE_MS),
        time_param("fall", RISE_FALL_MAX_MS, 1.0, engine::STATE_FALL_MS),
        enum_param("mode", &MODE_LABELS, MODE_SIMPLE, engine::STATE_MODE),
        time_param("attack", TIME_MAX_MS, 5.0, engine::STATE_ADSR_ATTACK_MS),
        time_param("decay", TIME_MAX_MS, 200.0, engine::STATE_ADSR_DECAY_MS),
        unit_param("sustain", 0.0, 1.0, 0.6, engine::STATE_ADSR_SUSTAIN),
        time_param("release", TIME_MAX_MS, 300.0, engine::STATE_ADSR_RELEASE_MS),
        param(
            "lfo rate",
            LFO_RATE_MIN_HZ,
            LFO_RATE_MAX_HZ,
            1.0,
            ParamKind::Continuous { unit: Some("Hz".to_string()) },
            ParamScaling::Exponential,
            engine::STATE_LFO_RATE_HZ,
        ),
        toggle_param("lfo sync", false, engine::STATE_LFO_SYNC),
        division_param("lfo div", SyncDivision::Quarter, engine::STATE_LFO_DIV),
        enum_param("lfo shape", &LFO_SHAPE_LABELS, 0, engine::STATE_LFO_SHAPE),
        unit_param("lfo width", 0.05, 0.95, 0.5, engine::STATE_LFO_WIDTH),
        param(
            "lfo phase",
            0.0,
            360.0,
            0.0,
            ParamKind::Continuous { unit: Some("°".to_string()) },
            ParamScaling::Linear,
            engine::STATE_LFO_PHASE,
        ),
        toggle_param("lfo retrig", false, engine::STATE_LFO_RETRIG),
        toggle_param("lfo gate", true, engine::STATE_LFO_GATED),
        unit_param("lfo amount", 0.0, 1.0, 1.0, engine::STATE_LFO_AMOUNT),
        enum_param("curve time", &CURVE_TIME_LABELS, CURVE_TIME_FIXED, engine::STATE_CURVE_TIME),
        toggle_param("curve sync", true, engine::STATE_CURVE_SYNC),
        division_param("curve div", SyncDivision::Whole, engine::STATE_CURVE_DIV),
        time_param("curve length", TIME_MAX_MS, 1000.0, engine::STATE_CURVE_MS),
        time_param("curve release", TIME_MAX_MS, 20.0, engine::STATE_CURVE_RELEASE_MS),
        toggle_param("curve loop", false, engine::STATE_CURVE_LOOP),
        unit_param(
            "curve points",
            0.0,
            CURVE_MAX_POINTS as f32,
            DEFAULT_CURVE.len() as f32,
            engine::STATE_CURVE_COUNT,
        ),
    ];
    for point in 0..CURVE_MAX_POINTS {
        let (x, y, bend) = default_curve_point(point);
        let n = point + 1;
        params.push(unit_param(&format!("curve p{n} x"), 0.0, 1.0, x, curve_point_cell(point, engine::CURVE_POINT_X)));
        params.push(unit_param(&format!("curve p{n} y"), 0.0, 1.0, y, curve_point_cell(point, engine::CURVE_POINT_Y)));
        params.push(unit_param(
            &format!("curve p{n} bend"),
            -1.0,
            1.0,
            bend,
            curve_point_cell(point, engine::CURVE_POINT_BEND),
        ));
    }

    params.extend(vm::embedded_param_descriptors());

    let mut instrument_modulation_targets = Vec::new();
    for (dest, info) in MOD_DESTS.iter().enumerate() {
        let base_param_idx = params
            .iter()
            .position(|param| param.name == info.name)
            .expect("every modulation destination is a descriptor param");
        let (depth_range, depth_unit, mod_mode) = match info.mode {
            DestMode::Additive => (info.max - info.min, None, vm::ModulationMode::Additive),
            DestMode::Octaves => (OCTAVE_DEPTH_RANGE, Some("oct".to_string()), vm::ModulationMode::Octaves),
        };
        for slot in 0..vm::SLOT_COUNT {
            let depth_param_idx = params.len();
            params.push(param(
                &format!("mod {} slot {} amt", info.name, slot + 1),
                -depth_range,
                depth_range,
                0.0,
                ParamKind::Continuous { unit: depth_unit.clone() },
                ParamScaling::Linear,
                depth_cell(dest, slot),
            ));
            instrument_modulation_targets.push(InstrumentModulationTarget {
                base_param_idx,
                source_param_idx: None,
                modulator_slot: slot + 1,
                depth_param_idx,
                active_param_idx: None,
                depth_min: -depth_range,
                depth_max: depth_range,
                depth_unit: depth_unit.clone(),
                mod_mode,
            });
        }
    }

    crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
        name: DESCRIPTOR_NAME.to_string(),
        input_channels: 0,
        output_channels: 0,
        instrument_modulators: (1..=vm::SLOT_COUNT)
            .map(|slot| InstrumentModulatorDescriptor {
                slot,
                label: vm::modulator_slot_label(slot, ""),
                ext: None,
            })
            .collect(),
        declared_latency_samples: None,
        instrument_modulation_targets,
        tensor_params: Vec::new(),
        params,
    })
}
