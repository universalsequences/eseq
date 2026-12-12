/*!
Parses and models the JSON manifest emitted by the dgenlisp compiler.

Compiling a DGenLisp source produces a dylib plus a manifest describing its
interface; `parse_manifest` / `parse_manifest_with_base` turn that JSON into
`DGenManifest` (params, tensor inits, envelopes, inputs, sidechains, modulators,
mod destinations, UI groups). From the manifest this module derives host-facing
descriptors (`instrument_descriptor_from_manifest`, sidechain and host-
modulation param appenders) and loads the dylib itself (`load_dylib` ->
`LoadedDGenLib`, `build_init_message`). Consumed by `effect_compile` /
`instrument_compile` after each compile.
*/

use super::super::*;
use eseqlisp::live_audio::ProbeView;

#[cfg(target_os = "macos")]
pub(crate) const DGEN_SHARED_LIBRARY_EXTENSION: &str = "dylib";
#[cfg(target_os = "linux")]
pub(crate) const DGEN_SHARED_LIBRARY_EXTENSION: &str = "so";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectGraphNodeIds {
    pub effect_node_id: i32,
    pub modulator_node_id: Option<i32>,
    /// Edit batch whose application makes any replaced node unreachable.
    pub replacement_batch_serial: u64,
}

// ── Manifest types ──

#[derive(Clone)]
pub struct DGenManifest {
    /// Host-resolved, immutable algorithmic delay at this artifact's sample rate.
    pub effect_latency_samples: Option<u32>,
    /// The source's `(effect-tail-sleep [seconds])` opt-in; `None` never
    /// sleeps.
    pub tail_sleep: Option<super::effect_latency::TailSleep>,
    pub dylib_path: PathBuf,
    pub asset_base: Option<PathBuf>,
    pub version: u32,
    pub process_abi: String,
    pub total_memory_slots: usize,
    pub params: Vec<DGenParam>,
    pub groups: Vec<DGenUiGroup>,
    pub envelopes: Vec<DGenEnvelope>,
    pub inputs: Vec<DGenInput>,
    pub modulators: Vec<DGenModulator>,
    pub mod_outputs: Vec<DGenModOutput>,
    /// Output declared `@amp true`: nonzero while a voice is audible. Never
    /// mixed as audio; lets the engine pool retire a released voice as soon
    /// as its envelope finishes instead of holding the full release tail.
    pub amp_output_channel: Option<usize>,
    /// `(probe …)` taps: compiler-assigned output channels that carry a
    /// signal for display only. Never mixed as audio; the channel may or may
    /// not also appear in the manifest's `outputs[]`.
    pub probes: Vec<DGenProbe>,
    pub mod_destinations: Vec<DGenModDestination>,
    pub n_inputs: usize,
    pub n_outputs: usize,
    pub tensors: Vec<TensorMeta>,
    pub tensor_init_data: Vec<TensorInit>,
    /// Memory cell that holds the voice index (0-5) for voice-aware instruments.
    pub voice_cell_id: Option<usize>,
    /// Compiler-reported shape of each top-level binding (`bindingShapes`,
    /// docs/patcher-tensor-cables-spec.md §3). Empty for compilers that
    /// predate the field. The patch editor maps bindings back to nodes.
    pub binding_shapes: DGenBindingShapes,
}

/// Binding name -> shape, as the compiler reports it.
pub type DGenBindingShapes =
    std::collections::HashMap<String, eseqlisp::widget_render::patcher::BindingShape>;

/// Parse a `bindingShapes` object. Absent -> empty. An entry this build cannot
/// read is dropped (that binding's shape is unknown) rather than failing the
/// manifest: shapes are display metadata, never load-bearing.
pub(crate) fn parse_binding_shapes(value: &serde_json::Value) -> DGenBindingShapes {
    let Some(entries) = value.get("bindingShapes").and_then(serde_json::Value::as_object) else {
        return DGenBindingShapes::new();
    };
    entries
        .iter()
        .filter_map(|(name, shape)| {
            serde_json::from_value(shape.clone()).ok().map(|shape| (name.clone(), shape))
        })
        .collect()
}

impl DGenManifest {
    /// Output channels that never carry audio: `@modulator` outputs, the
    /// `@amp` voice-retirement flag, and probe taps. Sorted, deduplicated,
    /// and limited to channels the instance actually has buffers for. Every
    /// live and offline audio route excludes exactly this set.
    pub fn non_audio_output_channels(&self) -> Vec<usize> {
        let output_count = self.n_outputs.max(1);
        let mut channels: Vec<usize> = self
            .mod_outputs
            .iter()
            .map(|output| output.channel)
            .chain(self.amp_output_channel)
            .chain(self.probes.iter().filter_map(|probe| probe.channel))
            .filter(|&channel| channel < output_count)
            .collect();
        channels.sort_unstable();
        channels.dedup();
        channels
    }

    /// Output channels that carry audio, in channel order: every buffer the
    /// instance writes except `non_audio_output_channels`.
    pub fn audio_output_channels(&self) -> Vec<usize> {
        let non_audio = self.non_audio_output_channels();
        (0..self.n_outputs.max(1))
            .filter(|channel| non_audio.binary_search(channel).is_err())
            .collect()
    }

    /// Audio ports an effect presents to its chain neighbours. Equals
    /// `n_outputs` for a source with no mod/`@amp`/probe outputs; probes are
    /// compiler-assigned after every user channel, so they never displace audio.
    pub fn audio_output_count(&self) -> usize {
        self.audio_output_channels().len().max(1)
    }

    /// Shared by the live graph and offline renderer. Named inputs never
    /// inherit a positional signal; only wholly unnamed manifests use the
    /// original four-port convention. Modulator-owned ports route separately.
    pub(crate) fn host_signal_output_for_input(&self, input: &DGenInput) -> Option<usize> {
        use crate::effects::gatepitch as gp;
        if self.modulators.iter().any(|m| m.input_channel == input.channel) {
            return None;
        }
        let normalized: String = input.name.chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .flat_map(|ch| ch.to_lowercase())
            .collect();
        match normalized.as_str() {
            "gate" => Some(gp::OUTPUT_GATE),
            "pitch" => Some(gp::OUTPUT_PITCH),
            "velocity" | "vel" => Some(gp::OUTPUT_VELOCITY),
            "trigger" | "trig" => Some(gp::OUTPUT_TRIGGER),
            "pressure" => Some(gp::OUTPUT_PRESSURE),
            "pitchbend" => Some(gp::OUTPUT_PITCH_BEND),
            "modwheel" => Some(gp::OUTPUT_MOD_WHEEL),
            "slide" => Some(gp::OUTPUT_SLIDE),
            "noteon" => Some(gp::OUTPUT_NOTE_ON),
            "legato" => Some(gp::OUTPUT_LEGATO),
            "clockinc" => Some(gp::OUTPUT_CLOCK_INC),
            "clock" | "barclock" => Some(gp::OUTPUT_CLOCK_PHASE),
            _ if input.channel < 4 && self.inputs.iter().all(|i| i.name.trim().is_empty()) => {
                Some(input.channel)
            }
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct DGenParam {
    /// Canonical host-facing identity (`group.name` for grouped params).
    pub name: String,
    /// Literal declaration name emitted for UI and legacy saved-data aliasing.
    pub display_name: String,
    pub cell_id: usize,
    pub cell_span: usize,
    pub default: f32,
    pub min: f32,
    pub max: f32,
    pub unit: Option<String>,
    pub hidden: bool,
    pub group: Option<String>,
    pub env: Option<String>,
    pub role: Option<String>,
    pub options: Option<DGenParamOptions>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DGenParamOptions {
    Labels(Vec<String>),
    Asset {
        tensor: String,
        file: String,
        key: String,
    },
}

#[derive(Clone)]
pub struct DGenUiGroup {
    pub name: String,
}

#[derive(Clone)]
pub struct DGenEnvelope {
    pub name: String,
    pub group: Option<String>,
    pub roles: DGenEnvelopeRoles,
}

#[derive(Clone, Default)]
pub struct DGenEnvelopeRoles {
    pub attack: Option<String>,
    pub decay: Option<String>,
    pub sustain: Option<String>,
    pub release: Option<String>,
}

#[derive(Clone)]
pub struct TensorInit {
    pub offset: usize,
    pub data: Vec<f32>,
}

#[derive(Clone)]
pub struct TensorMeta {
    pub name: String,
    pub cell_offset: usize,
    pub shape: Vec<usize>,
    pub kind: String,
    pub mutable: bool,
    pub source_file: Option<String>,
    pub source_sample_rate: Option<u32>,
}

#[derive(Clone)]
pub struct DGenInput {
    pub channel: usize,
    pub name: String,
}

#[derive(Clone)]
pub struct DGenModulator {
    pub slot: usize,
    pub input_channel: usize,
    pub name: String,
    /// The patch read this slot with `(ext N)`: the slot is pinned to ext
    /// input N instead of a configurable source.
    pub ext: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DGenSidechainInput {
    pub input_channel: usize,
    pub name: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DGenModOutputRole {
    #[default]
    Mod,
    Trigger,
    Gate,
    Velocity,
    Duration,
    Note,
}

impl DGenModOutputRole {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "mod" => Some(Self::Mod),
            "trigger" => Some(Self::Trigger),
            "gate" => Some(Self::Gate),
            "velocity" => Some(Self::Velocity),
            "duration" => Some(Self::Duration),
            "note" => Some(Self::Note),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mod => "mod",
            Self::Trigger => "trigger",
            Self::Gate => "gate",
            Self::Velocity => "velocity",
            Self::Duration => "duration",
            Self::Note => "note",
        }
    }

    pub fn is_event_trigger(self) -> bool {
        matches!(self, Self::Trigger | Self::Gate)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DGenModOutput {
    pub slot: usize,
    pub channel: usize,
    pub name: String,
    pub range: String,
    pub role: DGenModOutputRole,
}

/// One `(probe …)` site. `occurrence` counts repeated `@id`s (a probe inside
/// a macro that expands several times) in evaluation order; `view` is the
/// author's display hint (`@view number|scope|meter`), parsed once here. A
/// view this build does not know reads as [`ProbeView::Number`], so the probe
/// still shows its value.
///
/// An entry with an empty `id` stays in [`DGenManifest::probes`]: its channel
/// is still a compiler-assigned display tap that must never be mixed as audio
/// (see `non_audio_output_channels`). Nothing can address it by id, so the
/// capture layer (`probe_capture::ProbeSet::from_manifest`) skips it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DGenProbe {
    pub id: String,
    pub occurrence: u32,
    /// Output channel for scalar probes; `None` for tensor probes stored in memory.
    pub channel: Option<usize>,
    /// Physical memory cell offset for tensor probes; `None` for scalar probes.
    pub cell_id: Option<usize>,
    /// Element count for tensor probes (0 for scalar probes).
    pub len: usize,
    pub view: ProbeView,
}

#[derive(Clone)]
pub struct DGenModDestination {
    pub name: String,
    pub param_cell_id: usize,
    pub active_cell_id: usize,
    pub depth_lanes: Vec<DGenModDepthLane>,
    pub mode: String,
    pub min: f32,
    pub max: f32,
    pub unit: Option<String>,
    pub depth_min: Option<f32>,
    pub depth_max: Option<f32>,
}

#[derive(Clone)]
pub struct DGenModDepthLane {
    pub slot: usize,
    pub depth_cell_id: usize,
}

// ── Loaded dylib handle ──

pub struct LoadedDGenLib {
    pub process_fn: DGenProcessFn,
    _handle: *mut c_void,
}

unsafe impl Send for LoadedDGenLib {}
unsafe impl Sync for LoadedDGenLib {}

#[cfg(test)]
pub(crate) fn test_loaded_dgen_lib() -> LoadedDGenLib {
    unsafe extern "C" fn silent_process(
        _inputs: *const *const f32,
        outputs: *const *mut f32,
        frame_count: u32,
        _state: *mut c_void,
        _context: *const DGenProcessContextV1,
        _host: *const DGenHostServicesV1,
    ) {
        if outputs.is_null() || frame_count == 0 {
            return;
        }
        let output = *outputs;
        if !output.is_null() {
            std::ptr::write_bytes(output, 0, frame_count as usize);
        }
    }

    LoadedDGenLib {
        process_fn: silent_process,
        _handle: std::ptr::null_mut(),
    }
}

// ── Compile result (for async compilation) ──


/// Label ext inputs from their use site: `(ext 1 @name freq)` names the
/// modulator slot ext 1 reads. The compiler accepts the attribute but keeps
/// the slot's declared name (`modN` in patcher output, which has no other
/// place to put one), so the host reads it from the source. A source that
/// does not parse leaves the manifest alone.
pub fn apply_ext_input_names(manifest: &mut DGenManifest, source: &str) {
    use eseqlisp::parser::{ASTParser, Expression, Parser};
    let Some(exprs) = Parser::new(source.to_string())
        .parse()
        .ok()
        .and_then(|tokens| ASTParser::new(tokens).parse().ok())
    else {
        return;
    };
    let mut pending: Vec<&Expression> = exprs.iter().collect();
    while let Some(expr) = pending.pop() {
        let Expression::List(items) = expr else { continue };
        pending.extend(items.iter());
        let (Some(Expression::Symbol(head)), Some(Expression::Number(ext))) = (items.first(), items.get(1)) else {
            continue;
        };
        if head != "ext" {
            continue;
        }
        let name = items.windows(2).find_map(|pair| match pair {
            [Expression::Symbol(attr), Expression::Symbol(name) | Expression::String(name)] if attr == "@name" => {
                Some(name.clone())
            }
            _ => None,
        });
        let Some(name) = name else { continue };
        for modulator in &mut manifest.modulators {
            if modulator.ext == Some(*ext as usize) {
                modulator.name = name.clone();
            }
        }
    }
}

pub fn parse_manifest(json: &str) -> Result<DGenManifest, String> {
    parse_manifest_with_base(json, &output_dir())
}

pub fn parse_manifest_with_base(json: &str, base_dir: &Path) -> Result<DGenManifest, String> {
    let v: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("Failed to parse manifest: {e}"))?;

    let default_library_name = format!("effect.{DGEN_SHARED_LIBRARY_EXTENSION}");
    let dylib_name = v["dylib"]
        .as_str()
        .unwrap_or(default_library_name.as_str());
    let dylib_path = base_dir.join(dylib_name);
    let version = v["version"].as_u64().unwrap_or(0) as u32;
    let process_abi = v["processAbi"].as_str().unwrap_or("").to_string();
    // The host only speaks DGen ABI v1 (dgen_process_v1 + single memory
    // span); a manifest naming any other ABI came from a stale/incompatible
    // compiler and must not be loaded.
    if process_abi != DGEN_PROCESS_ABI_V1 {
        if process_abi.is_empty() {
            return Err(format!(
                "manifest is missing 'processAbi' (expected \"{DGEN_PROCESS_ABI_V1}\"); \
                 recompile with the vendored DGenLisp toolchain"
            ));
        }
        return Err(format!(
            "unsupported manifest processAbi \"{process_abi}\" (this host requires \
             \"{DGEN_PROCESS_ABI_V1}\"); recompile with the vendored DGenLisp toolchain"
        ));
    }

    let params = v["params"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|p| {
                    let name = p["name"].as_str().unwrap_or("").to_string();
                    DGenParam {
                        display_name: p["displayName"]
                            .as_str()
                            .unwrap_or(name.as_str())
                            .to_string(),
                        name,
                        cell_id: p["cellId"].as_u64().unwrap_or(0) as usize,
                        cell_span: parse_dgen_param_span(p),
                        default: p["default"].as_f64().unwrap_or(0.0) as f32,
                        min: p["min"].as_f64().unwrap_or(0.0) as f32,
                        max: p["max"].as_f64().unwrap_or(1.0) as f32,
                        unit: p["unit"].as_str().map(|s| s.to_string()),
                        hidden: p["hidden"].as_bool().unwrap_or(false),
                        group: p["group"].as_str().map(|s| s.to_string()),
                        env: p["env"].as_str().map(|s| s.to_string()),
                        role: p["role"].as_str().map(|s| s.to_string()),
                        options: parse_dgen_param_options(p),
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let groups = v["groups"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|group| {
                    Some(DGenUiGroup {
                        name: group["name"].as_str()?.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let envelopes = v["envelopes"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|env| {
                    let roles = &env["roles"];
                    Some(DGenEnvelope {
                        name: env["name"].as_str()?.to_string(),
                        group: env["group"].as_str().map(|s| s.to_string()),
                        roles: DGenEnvelopeRoles {
                            attack: roles["attack"].as_str().map(|s| s.to_string()),
                            decay: roles["decay"].as_str().map(|s| s.to_string()),
                            sustain: roles["sustain"].as_str().map(|s| s.to_string()),
                            release: roles["release"].as_str().map(|s| s.to_string()),
                        },
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let inputs: Vec<DGenInput> = v["inputs"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|inp| DGenInput {
                    channel: inp["channel"].as_u64().unwrap_or(0) as usize,
                    name: inp["name"].as_str().unwrap_or("").to_string(),
                })
                .collect()
        })
        .unwrap_or_default();

    let modulators = v["modulators"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|m| DGenModulator {
                    slot: m["slot"].as_u64().unwrap_or(0) as usize,
                    input_channel: m["inputChannel"].as_u64().unwrap_or(0) as usize,
                    name: m["name"].as_str().unwrap_or("").to_string(),
                    ext: m["ext"].as_u64().map(|ext| ext as usize),
                })
                .collect()
        })
        .unwrap_or_default();

    let mod_outputs = v["modOutputs"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|m| DGenModOutput {
                    slot: m["slot"].as_u64().unwrap_or(0) as usize,
                    channel: m["channel"].as_u64().unwrap_or(0) as usize,
                    name: m["name"].as_str().unwrap_or("").to_string(),
                    range: m["range"].as_str().unwrap_or("unipolar").to_string(),
                    role: m["role"]
                        .as_str()
                        .and_then(DGenModOutputRole::parse)
                        .unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();

    let amp_output_channel = v["ampOutput"]["channel"].as_u64().map(|channel| channel as usize);

    let probes: Vec<DGenProbe> = v["probes"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|probe| {
                    let channel = probe["channel"].as_u64().map(|channel| channel as usize);
                    let cell_id = probe["cellId"].as_u64().map(|cell| cell as usize);
                    let len = probe["shape"]
                        .as_array()
                        .map(|dims| {
                            dims.iter()
                                .filter_map(|d| d.as_u64())
                                .fold(1usize, |acc, d| acc.saturating_mul(d as usize))
                        })
                        .unwrap_or(0);
                    if channel.is_none() && !(cell_id.is_some() && len > 0) {
                        return None;
                    }
                    let default_view = if cell_id.is_some() {
                        ProbeView::Bars
                    } else {
                        ProbeView::Number
                    };
                    Some(DGenProbe {
                        id: probe["id"].as_str().unwrap_or("").to_string(),
                        occurrence: probe["occurrence"].as_u64().unwrap_or(0) as u32,
                        channel,
                        cell_id,
                        len,
                        view: probe["view"]
                            .as_str()
                            .and_then(ProbeView::parse)
                            .unwrap_or(default_view),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let mod_destinations = v["modDestinations"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|m| DGenModDestination {
                    name: m["name"].as_str().unwrap_or("").to_string(),
                    param_cell_id: m["paramCellId"].as_u64().unwrap_or(0) as usize,
                    active_cell_id: m["activeCellId"].as_u64().unwrap_or(0) as usize,
                    depth_lanes: m["depthLanes"]
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .map(|lane| DGenModDepthLane {
                                    slot: lane["slot"].as_u64().unwrap_or(0) as usize,
                                    depth_cell_id: lane["depthCellId"].as_u64().unwrap_or(0)
                                        as usize,
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    mode: m["mode"].as_str().unwrap_or("").to_string(),
                    min: m["min"].as_f64().unwrap_or(0.0) as f32,
                    max: m["max"].as_f64().unwrap_or(1.0) as f32,
                    unit: m["unit"].as_str().map(|s| s.to_string()),
                    depth_min: m["depthMin"].as_f64().map(|v| v as f32),
                    depth_max: m["depthMax"].as_f64().map(|v| v as f32),
                })
                .collect()
        })
        .unwrap_or_default();

    let n_inputs = inputs.iter().map(|inp| inp.channel + 1).max().unwrap_or(1);
    // Generated code writes each output to its declared channel index, so a
    // source that skips a channel (mono audio on 1, `@amp` on 3) needs buffers
    // up to the highest channel, not one per `out` form. Probe channels are
    // written too, whether or not `outputs[]` also lists them.
    let n_outputs = v["outputs"]
        .as_array()
        .map(|outputs| {
            outputs
                .iter()
                .enumerate()
                .map(|(idx, output)| output["channel"].as_u64().map_or(idx, |c| c as usize) + 1)
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0)
        .max(probes.iter().filter_map(|probe| probe.channel.map(|ch| ch + 1)).max().unwrap_or(0))
        .max(1);

    let tensor_init_data = v["tensorInitData"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|t| TensorInit {
                    offset: t["offset"].as_u64().unwrap_or(0) as usize,
                    data: t["data"]
                        .as_array()
                        .map(|d| d.iter().map(|v| v.as_f64().unwrap_or(0.0) as f32).collect())
                        .unwrap_or_default(),
                })
                .collect()
        })
        .unwrap_or_default();

    let tensors = v["tensors"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|t| TensorMeta {
                    name: t["name"].as_str().unwrap_or("").to_string(),
                    cell_offset: t["cellOffset"].as_u64().unwrap_or(0) as usize,
                    shape: t["shape"]
                        .as_array()
                        .map(|shape| {
                            shape
                                .iter()
                                .map(|dim| dim.as_u64().unwrap_or(0) as usize)
                                .collect()
                        })
                        .unwrap_or_default(),
                    kind: t["kind"].as_str().unwrap_or("").to_string(),
                    mutable: t["mutable"].as_bool().unwrap_or(false),
                    source_file: t["sourceFile"].as_str().map(|s| s.to_string()),
                    source_sample_rate: t["sourceSampleRate"]
                        .as_f64()
                        .map(|rate| rate.round().max(1.0) as u32),
                })
                .collect()
        })
        .unwrap_or_default();

    let voice_cell_id = v["voiceCellId"].as_u64().map(|id| id as usize);

    Ok(DGenManifest {
        effect_latency_samples: super::effect_latency::parse_manifest(&v)?,
        tail_sleep: super::effect_latency::parse_tail_sleep(&v)?,
        dylib_path,
        asset_base: None,
        version,
        process_abi,
        total_memory_slots: v["totalMemorySlots"].as_u64().unwrap_or(256) as usize,
        params,
        groups,
        envelopes,
        inputs,
        modulators,
        mod_outputs,
        amp_output_channel,
        probes,
        mod_destinations,
        n_inputs,
        n_outputs,
        tensors,
        tensor_init_data,
        voice_cell_id,
        binding_shapes: parse_binding_shapes(&v),
    })
}

fn parse_dgen_param_options(param: &serde_json::Value) -> Option<DGenParamOptions> {
    let options = param.get("options")?;
    if let Some(labels) = options.get("labels").and_then(serde_json::Value::as_array) {
        let labels = labels
            .iter()
            .map(serde_json::Value::as_str)
            .collect::<Option<Vec<_>>>()?;
        return Some(DGenParamOptions::Labels(
            labels.into_iter().map(str::to_string).collect(),
        ));
    }

    Some(DGenParamOptions::Asset {
        tensor: options.get("tensor")?.as_str()?.to_string(),
        file: options.get("file")?.as_str()?.to_string(),
        key: options.get("key")?.as_str()?.to_string(),
    })
}

pub fn instrument_descriptor_from_manifest(
    name: &str,
    manifest: &DGenManifest,
) -> crate::effects::EffectDescriptor {
    let mut desc = crate::effects::EffectDescriptor::from_lisp_manifest_with_asset_base(
        name,
        &manifest.params,
        manifest.asset_base.as_deref(),
        manifest.n_inputs,
        manifest.n_outputs,
        manifest.effect_latency_samples,
    );
    desc.tensor_params = crate::effects::tensor_param_descriptors_from_manifest(
        &manifest.tensors,
        &manifest.tensor_init_data,
    );
    // The keytrack settings were added to the modulator block after projects
    // had saved this layout, so they go behind the generated lanes below: a
    // saved slot stays a prefix of the descriptor and restores by position.
    let (keytrack_params, modulator_params): (Vec<_>, Vec<_>) =
        crate::instruments::voice_modulator::ui_param_descriptors()
            .into_iter()
            .partition(|param| crate::instruments::voice_modulator::is_keytrack_param_name(&param.name));
    desc.params.extend(modulator_params);
    // A claimed slot's source param is unused (the voice modulator pins it),
    // but a fresh track should still read the source it actually gets.
    for modulator in &manifest.modulators {
        let Some(ext) = modulator.ext else { continue };
        let name = format!("mod{}_source", modulator.slot);
        if let Some(source) = desc.params.iter_mut().find(|param| param.name == name) {
            source.default = crate::instruments::voice_modulator::ext_source_value(ext);
        }
    }

    append_dgen_modulator_descriptors(&mut desc, manifest);
    append_dgen_modulation_target_params(&mut desc, manifest);
    desc.params.extend(keytrack_params);

    desc
}

/// Every modulation depth lane as the voice modulator's lease table wants it:
/// the synth node state cell holding the lane's depth.
pub fn mod_lease_lanes(manifest: &DGenManifest) -> Vec<crate::instruments::voice_modulator::ModLeaseLane> {
    let span_by_cell: std::collections::HashMap<usize, usize> =
        manifest.params.iter().map(|p| (p.cell_id, p.cell_span.max(1))).collect();
    manifest
        .mod_destinations
        .iter()
        .flat_map(|dest| &dest.depth_lanes)
        .map(|lane| crate::instruments::voice_modulator::ModLeaseLane {
            slot: lane.slot,
            state_idx: HEADER_SLOTS + lane.depth_cell_id,
            span: span_by_cell.get(&lane.depth_cell_id).copied().unwrap_or(1),
        })
        .collect()
}

pub fn effect_has_host_modulation(manifest: &DGenManifest) -> bool {
    !manifest.mod_destinations.is_empty()
}

pub(in crate::lisp_host) fn normalized_dgen_name(name: &str) -> String {
    name.chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

pub(in crate::lisp_host) fn is_named_sidechain_input(name: &str) -> bool {
    normalized_dgen_name(name).starts_with("sidechain")
}

pub(in crate::lisp_host) fn sidechain_control_name(name: &str) -> String {
    if is_named_sidechain_input(name) || name.trim().is_empty() {
        "sidechain".to_string()
    } else {
        format!("sidechain {name}")
    }
}

pub fn effect_sidechain_inputs(manifest: &DGenManifest) -> Vec<DGenSidechainInput> {
    let has_host_modulation = effect_has_host_modulation(manifest);
    let mut inputs = Vec::new();

    for input in &manifest.inputs {
        if input.channel < 2 {
            continue;
        }

        let modulator = manifest
            .modulators
            .iter()
            .find(|modulator| modulator.input_channel == input.channel);
        if let Some(modulator) = modulator {
            if !has_host_modulation {
                inputs.push(DGenSidechainInput {
                    input_channel: modulator.input_channel,
                    name: sidechain_control_name(&modulator.name),
                });
            }
            continue;
        }

        if is_named_sidechain_input(&input.name) {
            inputs.push(DGenSidechainInput {
                input_channel: input.channel,
                name: sidechain_control_name(&input.name),
            });
        }
    }

    inputs.sort_by_key(|input| input.input_channel);
    inputs
}

pub fn append_effect_host_modulation_controls(
    desc: &mut crate::effects::EffectDescriptor,
    manifest: &DGenManifest,
) {
    if !effect_has_host_modulation(manifest) {
        return;
    }
    desc.params
        .extend(crate::instruments::voice_modulator::effect_param_descriptors());
    desc.instrument_modulators = (1..=crate::instruments::voice_modulator::SLOT_COUNT)
        .map(|slot| crate::effects::InstrumentModulatorDescriptor {
            slot,
            label: crate::instruments::voice_modulator::modulator_slot_label(slot, ""),
            ext: None,
        })
        .collect();
    append_dgen_modulation_target_params(desc, manifest);
}

pub(in crate::lisp_host) fn append_dgen_modulator_descriptors(
    desc: &mut crate::effects::EffectDescriptor,
    manifest: &DGenManifest,
) {
    let mut sorted_modulators = manifest.modulators.clone();
    sorted_modulators.sort_by_key(|m| m.slot);
    desc.instrument_modulators = sorted_modulators
        .iter()
        .map(|m| crate::effects::InstrumentModulatorDescriptor {
            slot: m.slot,
            label: crate::instruments::voice_modulator::modulator_slot_label(m.slot, &m.name),
            ext: m.ext,
        })
        .collect();
}

pub(in crate::lisp_host) fn append_dgen_modulation_target_params(
    desc: &mut crate::effects::EffectDescriptor,
    manifest: &DGenManifest,
) {
    let param_by_cell: std::collections::HashMap<usize, &DGenParam> =
        manifest.params.iter().map(|p| (p.cell_id, p)).collect();
    for dest in &manifest.mod_destinations {
        let base_param_idx = desc
            .params
            .iter()
            .position(|p| p.node_param_idx == (HEADER_SLOTS + dest.param_cell_id) as u32);
        let active_param_idx = desc.params.len();
        let display_name = param_by_cell
            .get(&dest.param_cell_id)
            .map(|param| param.display_name.as_str())
            .unwrap_or(dest.name.as_str());
        let active_default = param_by_cell
            .get(&dest.active_cell_id)
            .map(|p| p.default)
            .unwrap_or(0.0);
        let active_span = param_by_cell
            .get(&dest.active_cell_id)
            .map(|p| p.cell_span as u32)
            .unwrap_or(1)
            .max(1);
        desc.params.push(crate::effects::ParamDescriptor {
            name: format!("__dgen_mod_active__{}", dest.name),
            min: 0.0,
            max: 1.0,
            default: active_default,
            kind: crate::effects::ParamKind::Boolean,
            scaling: crate::effects::ParamScaling::Linear,
            node_param_idx: (HEADER_SLOTS + dest.active_cell_id) as u32,
            node_param_span: active_span,
            percent_ratio: false,
            host_control: None,
            ui_metadata: (display_name != dest.name).then(|| crate::effects::ParamUiMetadata {
                group: None,
                env: None,
                role: None,
                tags: Vec::new(),
                asset_options: None,
                display_name: Some(format!("__dgen_mod_active__{display_name}")),
            }),
        });
        for lane in &dest.depth_lanes {
            let depth_default = param_by_cell
                .get(&lane.depth_cell_id)
                .map(|p| p.default)
                .unwrap_or(0.0);
            let depth_min = dest.depth_min.unwrap_or_else(|| {
                param_by_cell
                    .get(&lane.depth_cell_id)
                    .map(|p| p.min)
                    .unwrap_or(-1.0)
            });
            let depth_max = dest.depth_max.unwrap_or_else(|| {
                param_by_cell
                    .get(&lane.depth_cell_id)
                    .map(|p| p.max)
                    .unwrap_or(1.0)
            });
            let depth_span = param_by_cell
                .get(&lane.depth_cell_id)
                .map(|p| p.cell_span as u32)
                .unwrap_or(1)
                .max(1);
            let depth_param_idx = desc.params.len();
            desc.params.push(crate::effects::ParamDescriptor {
                name: format!("mod {} slot {} amt", dest.name, lane.slot),
                min: depth_min,
                max: depth_max,
                default: depth_default,
                kind: crate::effects::ParamKind::Continuous {
                    unit: dest.unit.clone(),
                },
                scaling: crate::effects::ParamScaling::Linear,
                node_param_idx: (HEADER_SLOTS + lane.depth_cell_id) as u32,
                node_param_span: depth_span,
                // A manifest declares no ratio flag: the range rule.
                percent_ratio: crate::effects::ParamDescriptor::percent_ratio_by_range(
                    dest.unit.as_deref(),
                    depth_min,
                    depth_max,
                ),
                host_control: None,
                ui_metadata: (display_name != dest.name).then(|| crate::effects::ParamUiMetadata {
                    group: None,
                    env: None,
                    role: None,
                    tags: Vec::new(),
                    asset_options: None,
                    display_name: Some(format!("mod {display_name} slot {} amt", lane.slot)),
                }),
            });
            if let Some(base_param_idx) = base_param_idx {
                desc.instrument_modulation_targets.push(
                    crate::effects::InstrumentModulationTarget {
                        base_param_idx,
                        source_param_idx: None,
                        modulator_slot: lane.slot,
                        depth_param_idx,
                        active_param_idx: Some(active_param_idx),
                        depth_min,
                        depth_max,
                        depth_unit: dest.unit.clone(),
                        // The compiler already knows how the destination
                        // combines its modulation; carry it through so the
                        // display can reproduce the DSP instead of assuming
                        // every lane is additive.
                        mod_mode: crate::effects::ModulationMode::from_manifest_mode(&dest.mode),
                    },
                );
            }
        }
    }

    let desc = &mut **desc;
    for target in &desc.instrument_modulation_targets {
        if let Some(active_param_idx) = target.active_param_idx {
            let active = desc
                .instrument_modulation_targets
                .iter()
                .filter(|candidate| candidate.active_param_idx == Some(active_param_idx))
                .any(|candidate| {
                    desc.params
                        .get(candidate.depth_param_idx)
                        .map(|param| crate::instruments::voice_modulator::depth_engages(param.default))
                        .unwrap_or(false)
                });
            if let Some(param) = desc.params.get_mut(active_param_idx) {
                param.default = if active { 1.0 } else { 0.0 };
            }
        }
    }
}

// ── Load dylib ──

pub fn load_dylib(path: &Path) -> Result<LoadedDGenLib, String> {
    let lib = eseq_dgen_abi::open_library(path, libc::RTLD_NOW)?;
    Ok(LoadedDGenLib {
        process_fn: lib.process,
        _handle: lib.handle,
    })
}

/// Load a compiled DGen dylib and, when it needs one, run a short warm-up
/// render on a scratch state span from the calling (control) thread. Generated
/// spectral code creates its FFT setups lazily via `host->fft_setup_create_fn`
/// on the first hop boundary it crosses — an allocation that would otherwise
/// happen inside the audio callback. Only dylibs that actually call that hook
/// are warmed (see `generated_code_uses_host_fft`): the render costs a full
/// state allocation plus 2048 frames, and every load — including cache hits on
/// the project/scene-load path — would otherwise pay it. The warm-up touches
/// only its own scratch memory (plus the dylib's internal per-call scratch),
/// never live node state.
pub fn load_dylib_prewarmed(manifest: &DGenManifest) -> Result<LoadedDGenLib, String> {
    load_dylib_prewarmed_with_host_services(manifest, dgen_host_services_v1())
}

/// Load and prewarm a dylib against an explicitly selected host-services
/// table. A generated image owns lazily initialized, function-local FFT setup
/// statics, so its first warm-up and all subsequent renders must use compatible
/// tables. Callers selecting a non-default table must therefore use a fresh
/// dylib image and pass that same table while rendering it.
pub(in crate::lisp_host) fn load_dylib_prewarmed_with_host_services(
    manifest: &DGenManifest,
    host_services: *const DGenHostServicesV1,
) -> Result<LoadedDGenLib, String> {
    if host_services.is_null() {
        return Err("DGen host-services table must not be NULL".to_string());
    }
    let lib = load_dylib(&manifest.dylib_path)?;
    if generated_code_uses_host_fft(&manifest.dylib_path) {
        prewarm_dgen_process_with_host_services(manifest, &lib, host_services);
    }
    Ok(lib)
}

/// Does this dylib's generated code call the host FFT-setup hook? DGenLisp
/// leaves the C it compiled next to the dylib (same stem) in both the cache
/// artifact dir and the scratch output dir, and a `host->fft_setup_create_fn`
/// call site is an exact signal — the manifest carries no "uses spectral ops"
/// flag. A missing or unreadable `.c` falls back to warming up, so the cost is
/// paid only when the answer is unknown.
pub(in crate::lisp_host) fn generated_code_uses_host_fft(dylib_path: &Path) -> bool {
    let c_path = dylib_path.with_extension("c");
    match std::fs::read(&c_path) {
        Ok(bytes) => bytes
            .windows(DGEN_FFT_SETUP_HOOK.len())
            .any(|window| window == DGEN_FFT_SETUP_HOOK),
        Err(_) => true,
    }
}

const DGEN_FFT_SETUP_HOOK: &[u8] = b"fft_setup_create_fn";

/// Frames of warm-up rendered by `load_dylib_prewarmed`. Covers the largest
/// STFT hop builtin generated code uses (`@hop 512`, spectral density ceiling
/// 1024 bins) so every lazily-created FFT setup exists before the node goes
/// live. A user-authored `@hop 2048` or larger crosses no boundary inside the
/// warm-up and still creates its setup on the audio thread — known gap, see
/// the impl spec.
const DGEN_PREWARM_FRAMES: usize = 2048;
const DGEN_PREWARM_BLOCK: usize = 256;

/// Runs the warm-up and returns the scratch memory span it rendered into (the
/// span is otherwise dropped; tests use it to assert the seeded init state).
pub(in crate::lisp_host) fn prewarm_dgen_process(
    manifest: &DGenManifest,
    lib: &LoadedDGenLib,
) -> Vec<f32> {
    prewarm_dgen_process_with_host_services(manifest, lib, dgen_host_services_v1())
}

pub(in crate::lisp_host) fn prewarm_dgen_process_with_host_services(
    manifest: &DGenManifest,
    lib: &LoadedDGenLib,
    host_services: *const DGenHostServicesV1,
) -> Vec<f32> {
    assert!(!host_services.is_null(), "DGen host-services table must not be NULL");
    let n_inputs = manifest.n_inputs.max(4);
    let n_outputs = manifest.n_outputs.max(2);
    let mut memory = vec![0.0f32; manifest.total_memory_slots + DGEN_STATE_REDZONE_SLOTS];
    // Seed the scratch span the way `dgenlisp_init` seeds a live node's. An
    // all-zero span both hides the spectral branch behind param gates that
    // default non-zero (mix/mode/enabled) — defeating the warm-up — and turns
    // legitimately non-zero cells into zero divisors, whose NaN/Inf results
    // reach the unguarded `memory[base + (int)expr]` sites in generated code
    // as saturated indices far outside the redzone.
    for (idx, value) in init_state_entries(manifest) {
        if idx < manifest.total_memory_slots {
            memory[idx] = value;
        }
    }
    let input_buffers = vec![vec![0.0f32; DGEN_PREWARM_BLOCK]; n_inputs];
    let mut output_buffers = vec![vec![0.0f32; DGEN_PREWARM_BLOCK]; n_outputs];
    let input_ptrs: Vec<*const f32> = input_buffers
        .iter()
        .map(|buffer| buffer.as_ptr())
        .collect();
    let output_ptrs: Vec<*mut f32> = output_buffers
        .iter_mut()
        .map(|buffer| buffer.as_mut_ptr())
        .collect();
    let context = dgen_process_context_v1(48_000.0);
    let mut frames_done = 0usize;
    while frames_done < DGEN_PREWARM_FRAMES {
        unsafe {
            (lib.process_fn)(
                input_ptrs.as_ptr(),
                output_ptrs.as_ptr(),
                DGEN_PREWARM_BLOCK as u32,
                memory.as_mut_ptr() as *mut c_void,
                &context,
                host_services,
            );
        }
        frames_done += DGEN_PREWARM_BLOCK;
    }
    memory
}

// ── Build initial state message (compact) ──

/// Non-zero (memory index, value) pairs a fresh node's memory span starts
/// from: param defaults and tensor init payloads. Shared by the init-message
/// builders (which ship them to the audio thread as sparse pairs) and by the
/// warm-up render (which writes them straight into its scratch span), so a
/// warmed-up dylib sees the same state a live node does.
pub fn init_state_entries(manifest: &DGenManifest) -> Vec<(usize, f32)> {
    let mut entries: Vec<(usize, f32)> = Vec::new();

    for param in &manifest.params {
        if param.cell_id < manifest.total_memory_slots && param.default != 0.0 {
            for lane in 0..param.cell_span {
                let idx = param.cell_id + lane;
                if idx < manifest.total_memory_slots {
                    entries.push((idx, param.default));
                }
            }
        }
    }

    for tensor in &manifest.tensor_init_data {
        for (i, &val) in tensor.data.iter().enumerate() {
            let idx = tensor.offset + i;
            if idx < manifest.total_memory_slots && val != 0.0 {
                entries.push((idx, val));
            }
        }
    }

    entries
}

/// Build a compact init message:
/// [slot_id, total_memory_slots, canary, declared_input_count, enabled,
///  process_fn_chunk0..3, num_entries, idx0, val0, ...]
/// The engine zeroes state; init only needs to set non-zero values.
pub(in crate::lisp_host) fn build_init_message(
    slot_id: usize,
    manifest: &DGenManifest,
    process_fn: Option<DGenProcessFn>,
) -> Vec<f32> {
    let mut entries = init_state_entries(manifest);
    if let Some(tail_sleep) = manifest.tail_sleep {
        // The opt-in and hold live in the host's trailer after the redzone,
        // encoded as a declared hold in seconds or the span-fallback sentinel.
        let cell = match tail_sleep {
            super::effect_latency::TailSleep::Hold(seconds) => seconds,
            super::effect_latency::TailSleep::SpanFallback => DGEN_TAIL_HOLD_FALLBACK,
        };
        entries.push((dgen_tail_slot(manifest.total_memory_slots, DGEN_TAIL_OPT_IN), cell));
    }
    encode_init_message(slot_id, manifest, process_fn, &entries)
}

/// [`build_init_message`] over caller-assembled `entries`.
pub(in crate::lisp_host) fn encode_init_message(
    slot_id: usize,
    manifest: &DGenManifest,
    process_fn: Option<DGenProcessFn>,
    entries: &[(usize, f32)],
) -> Vec<f32> {
    // Header (10) + pairs (2 * N)
    let mut msg = Vec::with_capacity(10 + entries.len() * 2);
    msg.push(slot_id as f32);
    msg.push(manifest.total_memory_slots as f32);
    msg.push(HEADER_CANARY);
    msg.push(manifest.n_inputs as f32);
    msg.push(1.0);
    let process_fn_chunks = process_fn
        .map(process_fn_pointer_chunks)
        .unwrap_or([0.0; DGEN_PROCESS_FN_CHUNKS]);
    msg.extend(process_fn_chunks);
    msg.push(entries.len() as f32);
    for (idx, val) in entries {
        msg.push(*idx as f32);
        msg.push(*val);
    }
    msg
}

// ── Add effect to track's audio chain ──
