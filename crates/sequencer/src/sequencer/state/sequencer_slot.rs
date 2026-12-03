//! Pre-instrument sequencer device slots (`docs/sequencer-devices-spec.md`).
//!
//! Each track holds an ordered chain `Vec<SequencerSlotSnapshot>` ahead of its
//! instrument or rack. The slot carries the device identity (`SequencerDeviceKind`,
//! extensible to future event/control-logic devices such as chord sequencers),
//! its chain composition mode, its auto-wired (and user-overridable) output
//! routes, and an `EffectSlotSnapshot` for full parameter, step p-lock, and
//! Rack Macro integration.

use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::effects::{EffectDescriptor, EffectSlotSnapshot};
use crate::lisp_host::{DGenManifest, DGenModOutput, DGenModOutputRole};
use crate::sequencer::{EXT_MOD_INPUT_COUNT, MAX_STEPS, RACK_MACRO_COUNT};

static NEXT_SEQUENCER_SLOT_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_sequencer_slot_id() -> u64 {
    NEXT_SEQUENCER_SLOT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Which runtime executes a sequencer slot.
///
/// Modeled as an enum so future polyphonic / event-domain sequencer devices
/// (e.g. chord voicers, eseqlisp control-logic scripts) plug into the exact
/// same `Vec<SequencerSlotSnapshot>` chain alongside DGenLisp DSP devices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SequencerDeviceKind {
    /// Compiled DGenLisp DSP patch running as a persistent monophonic node
    /// in the audio thread's pre-dispatch sequencer stage.
    DGen { name: String },
}

impl SequencerDeviceKind {
    pub fn display_name(&self) -> &str {
        match self {
            Self::DGen { name } => {
                let unqualified = name.split_once(':').map_or(name.as_str(), |(_, rest)| rest);
                let trimmed = unqualified.trim_end_matches('/');
                let unpinned = match trimmed.rsplit_once('@') {
                    Some((base, release))
                        if !release.is_empty()
                            && release.chars().all(|c| c.is_ascii_digit()) =>
                    {
                        base
                    }
                    _ => trimmed,
                };
                unpinned.rsplit('/').next().unwrap_or(unpinned)
            }
        }
    }

    pub fn dgen_name(&self) -> Option<&str> {
        match self {
            Self::DGen { name } => Some(name.as_str()),
        }
    }
}

/// How a sequencer slot composes with incoming events on the track.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SequencerChainMode {
    /// Incoming events excite the device & update the latch, and are consumed;
    /// only the device's emitted triggers continue downstream.
    #[default]
    Transform,
    /// Incoming events pass through downstream AND excite the device;
    /// device triggers merge into the stream sorted by frame offset.
    Layer,
    /// Incoming events pass through untouched while still exciting the device;
    /// only continuous modulation outputs act.
    ModOnly,
    /// Slot is bypassed: events pass through untouched, no triggers fire, and
    /// continuous mod outputs read as 0.
    Bypass,
}

impl SequencerChainMode {
    pub const ALL: [Self; 4] = [Self::Transform, Self::Layer, Self::ModOnly, Self::Bypass];

    pub fn label(self) -> &'static str {
        match self {
            Self::Transform => "Transform",
            Self::Layer => "Layer",
            Self::ModOnly => "Mod Only",
            Self::Bypass => "Bypass",
        }
    }

    pub fn from_label(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "transform" | "latch" => Some(Self::Transform),
            "layer" | "add" | "play" => Some(Self::Layer),
            "mod_only" | "mod-only" | "mod only" | "mod" => Some(Self::ModOnly),
            "bypass" | "off" => Some(Self::Bypass),
            _ => None,
        }
    }
}

/// How a `@role note` semitone output combines with the track's latched step pitch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteCombineMode {
    /// Add the output's semitones to the latched step's transpose (shifts a
    /// latched chord in parallel).
    #[default]
    Add,
    /// Replace the latched step's transpose with the output's semitones (from C4).
    Replace,
    /// Index into the latched/held chord's notes (wrapping across octaves) to
    /// pick one chord tone at a time. Falls back to `Add` when only one note is held.
    ChordTone,
}

impl NoteCombineMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Add => "Add",
            Self::Replace => "Replace",
            Self::ChordTone => "Chord Tone",
        }
    }

    pub fn from_label(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "add" | "+" | "relative" => Some(Self::Add),
            "replace" | "=" | "absolute" => Some(Self::Replace),
            "chord_tone" | "chord-tone" | "chord tone" | "chord" => Some(Self::ChordTone),
            _ => None,
        }
    }
}

/// How continuous DSP `@role note` floats are quantized before dispatch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SequencerPitchQuantize {
    /// Round DSP note output to the nearest integer semitone (default —
    /// prevents accidental microtonal detuning; still flows through Track FTS).
    #[default]
    Semitone,
    /// Pass continuous unrounded floats directly (microtonal / raw).
    Raw,
}

impl SequencerPitchQuantize {
    pub const ALL: [Self; 2] = [Self::Semitone, Self::Raw];

    pub fn label(self) -> &'static str {
        match self {
            Self::Semitone => "Semitone",
            Self::Raw => "Raw",
        }
    }

    pub fn from_label(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "semitone" | "semi" | "round" | "chromatic" => Some(Self::Semitone),
            "raw" | "microtonal" | "off" | "free" => Some(Self::Raw),
            _ => None,
        }
    }
}

/// When a sequencer device's DSP memory (`history` / shift registers /
/// oscillators) resets deterministically. Applies ONLY to Sequencer Devices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SequencerResetMode {
    /// Reset DSP memory on transport Play/Stop (default — deterministic playback).
    #[default]
    Play,
    /// Reset on transport Play/Stop AND every track pattern loop wrap.
    Loop,
    /// Reset on transport Play/Stop AND every bar boundary.
    Bar,
    /// Never auto-reset DSP memory (free-running evolution across Play/Stop).
    Free,
}

impl SequencerResetMode {
    pub const ALL: [Self; 4] = [Self::Play, Self::Loop, Self::Bar, Self::Free];

    pub fn label(self) -> &'static str {
        match self {
            Self::Play => "Play",
            Self::Loop => "Loop",
            Self::Bar => "Bar",
            Self::Free => "Free",
        }
    }

    pub fn from_label(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "play" | "transport" => Some(Self::Play),
            "loop" | "pattern" => Some(Self::Loop),
            "bar" => Some(Self::Bar),
            "free" | "off" | "never" => Some(Self::Free),
            _ => None,
        }
    }
}

/// Where one `@modulator` output of a sequencer device routes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SequencerOutputTarget {
    #[default]
    Off,
    /// Rising edge fires a note (replaying latch or track defaults).
    Trigger,
    /// Rising edge fires a note-on; falling edge emits a note-off.
    Gate,
    /// Sample-and-held velocity (`0..1`) at trigger/gate rising edge.
    Velocity,
    /// Sample-and-held duration in raw steps at trigger rising edge.
    Duration,
    /// Sample-and-held pitch offset in raw semitones at trigger/gate rising edge.
    Note {
        #[serde(default)]
        mode: NoteCombineMode,
    },
    /// Continuous audio-rate modulation into track mod input lane `0..4` (`mod1..4`).
    ModLane { lane: u8 },
    /// Continuous modulation driving Rack Macro `0..8`.
    RackMacro { macro_id: u8 },
}

impl SequencerOutputTarget {
    pub fn normalized(self) -> Self {
        match self {
            Self::ModLane { lane } if (lane as usize) >= EXT_MOD_INPUT_COUNT => Self::Off,
            Self::RackMacro { macro_id } if (macro_id as usize) >= RACK_MACRO_COUNT => Self::Off,
            other => other,
        }
    }

    pub fn is_trigger_or_gate(self) -> bool {
        matches!(self, Self::Trigger | Self::Gate)
    }

    pub fn label(self) -> String {
        match self {
            Self::Off => "Off".to_string(),
            Self::Trigger => "Trigger".to_string(),
            Self::Gate => "Gate".to_string(),
            Self::Velocity => "Velocity".to_string(),
            Self::Duration => "Duration".to_string(),
            Self::Note { mode: NoteCombineMode::Add } => "Note (+step)".to_string(),
            Self::Note { mode: NoteCombineMode::Replace } => "Note (abs)".to_string(),
            Self::Note { mode: NoteCombineMode::ChordTone } => "Chord Tone".to_string(),
            Self::ModLane { lane } => format!("Mod {}", lane + 1),
            Self::RackMacro { macro_id } => format!("Macro {}", macro_id + 1),
        }
    }
}

/// One output of a sequencer device, carrying both its manifest-declared
/// metadata and its active (user-overridable) routing target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SequencerOutputRoute {
    /// 1-based `@modulator` slot index from `DGenManifest::mod_outputs`.
    pub mod_slot: usize,
    /// 0-based DSP output channel index.
    pub channel: usize,
    /// Author-declared output name (e.g. `"trig"`, `"note"`).
    pub name: String,
    /// Declared `@role` from the manifest.
    #[serde(default)]
    pub declared_role: DGenModOutputRole,
    /// Active routing target.
    pub target: SequencerOutputTarget,
}

/// Compute default chain mode and auto-wired output routes from a manifest's
/// `@modulator` outputs (`docs/sequencer-devices-spec.md` §3.2).
pub fn auto_wire_sequencer_outputs(
    mod_outputs: &[DGenModOutput],
) -> (SequencerChainMode, Vec<SequencerOutputRoute>) {
    let mut next_mod_lane: u8 = 0;
    let mut routes = Vec::with_capacity(mod_outputs.len());

    for output in mod_outputs {
        let target = match output.role {
            DGenModOutputRole::Trigger => SequencerOutputTarget::Trigger,
            DGenModOutputRole::Gate => SequencerOutputTarget::Gate,
            DGenModOutputRole::Velocity => SequencerOutputTarget::Velocity,
            DGenModOutputRole::Duration => SequencerOutputTarget::Duration,
            DGenModOutputRole::Note => SequencerOutputTarget::Note {
                mode: NoteCombineMode::Add,
            },
            DGenModOutputRole::Mod => {
                if (next_mod_lane as usize) < EXT_MOD_INPUT_COUNT {
                    let lane = next_mod_lane;
                    next_mod_lane += 1;
                    SequencerOutputTarget::ModLane { lane }
                } else {
                    SequencerOutputTarget::Off
                }
            }
        };
        routes.push(SequencerOutputRoute {
            mod_slot: output.slot,
            channel: output.channel,
            name: output.name.clone(),
            declared_role: output.role,
            target,
        });
    }

    let mode = if routes.iter().any(|route| route.target.is_trigger_or_gate()) {
        SequencerChainMode::Transform
    } else {
        SequencerChainMode::ModOnly
    };
    (mode, routes)
}

/// Persistent snapshot of one sequencer slot in a track's pre-instrument chain.
#[derive(Clone, Debug)]
pub struct SequencerSlotSnapshot {
    pub id: u64,
    pub kind: SequencerDeviceKind,
    pub mode: SequencerChainMode,
    pub quantize: SequencerPitchQuantize,
    pub reset_mode: SequencerResetMode,
    pub enabled: bool,
    pub output_routes: Vec<SequencerOutputRoute>,
    pub params: EffectSlotSnapshot,
    pub descriptor: EffectDescriptor,
}

impl SequencerSlotSnapshot {
    /// Build a fresh DGenLisp sequencer slot with auto-wired routes and default
    /// parameters derived from `manifest` and `descriptor`.
    pub fn new_dgen(
        name: String,
        manifest: &DGenManifest,
        descriptor: EffectDescriptor,
    ) -> Self {
        let (mode, output_routes) = auto_wire_sequencer_outputs(&manifest.mod_outputs);
        let params = EffectSlotSnapshot::new_default(&descriptor, 0);
        Self {
            id: next_sequencer_slot_id(),
            kind: SequencerDeviceKind::DGen { name },
            mode,
            quantize: SequencerPitchQuantize::Semitone,
            reset_mode: SequencerResetMode::Play,
            enabled: true,
            output_routes,
            params,
            descriptor,
        }
    }

    /// Reconcile this slot against a freshly compiled manifest (e.g. after live
    /// code editing or project load): preserves user route overrides matched by
    /// `mod_slot` and parameter defaults/p-locks matched by parameter name,
    /// while auto-wiring any newly added outputs.
    pub fn reconcile_manifest(
        &mut self,
        manifest: &DGenManifest,
        descriptor: EffectDescriptor,
    ) {
        let (_auto_mode, auto_routes) = auto_wire_sequencer_outputs(&manifest.mod_outputs);
        let previous_routes = std::mem::take(&mut self.output_routes);
        let mut reconciled = Vec::with_capacity(auto_routes.len());
        for mut route in auto_routes {
            if let Some(prev) = previous_routes
                .iter()
                .find(|prev| prev.mod_slot == route.mod_slot)
            {
                route.target = prev.target.normalized();
            }
            reconciled.push(route);
        }
        self.output_routes = reconciled;

        // Reconcile params by parameter name so reordering or adding params in
        // a patch keeps user values and step p-locks intact.
        let old_desc = &self.descriptor;
        let old_params = &self.params;
        let mut new_params = EffectSlotSnapshot::new_default(&descriptor, 0);
        for (new_idx, param) in descriptor.params.iter().enumerate() {
            if let Some(old_idx) = old_desc
                .params
                .iter()
                .position(|old| old.name == param.name)
            {
                if let Some(&val) = old_params.defaults.get(old_idx) {
                    if let Some(dst) = new_params.defaults.get_mut(new_idx) {
                        *dst = param.clamp(val);
                    }
                }
                for step in 0..MAX_STEPS {
                    if let Some(&locked) = old_params.plocks.cell(step, old_idx) {
                        new_params.plocks.set(step, new_idx, Some(param.clamp(locked)));
                    }
                }
            }
        }
        self.params = new_params;
        self.descriptor = descriptor;
    }

    pub fn is_active(&self) -> bool {
        self.enabled && self.mode != SequencerChainMode::Bypass
    }

    pub fn has_trigger_or_gate_route(&self) -> bool {
        self.output_routes
            .iter()
            .any(|route| route.target.is_trigger_or_gate())
    }

    pub fn param_default(&self, param_idx: usize) -> f32 {
        self.params
            .defaults
            .get(param_idx)
            .copied()
            .or_else(|| self.descriptor.params.get(param_idx).map(|p| p.default))
            .unwrap_or(0.0)
    }

    pub fn param_value_at_step(&self, param_idx: usize, step: usize) -> f32 {
        self.params
            .plocks
            .cell(step, param_idx)
            .copied()
            .unwrap_or_else(|| self.param_default(param_idx))
    }

    pub fn step_has_plocks(&self, step: usize) -> bool {
        (0..self.params.num_params as usize)
            .any(|param_idx| self.params.plocks.cell(step, param_idx).is_some())
    }

    pub fn clear_step_plocks(&mut self, step: usize) {
        if step >= MAX_STEPS {
            return;
        }
        self.params.plocks.clear_step(step);
    }

    pub fn clear_all_plocks(&mut self) {
        self.params.plocks.clear();
    }

    pub fn set_output_route(&mut self, mod_slot: usize, target: SequencerOutputTarget) -> bool {
        let target = target.normalized();
        if let Some(route) = self
            .output_routes
            .iter_mut()
            .find(|route| route.mod_slot == mod_slot)
        {
            route.target = target;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mod_out(slot: usize, channel: usize, name: &str, role: DGenModOutputRole) -> DGenModOutput {
        DGenModOutput {
            slot,
            channel,
            name: name.to_string(),
            range: "unipolar".to_string(),
            role,
        }
    }

    #[test]
    fn auto_wire_maps_declared_roles_and_assigns_sequential_mod_lanes() {
        let outputs = vec![
            mod_out(1, 0, "trig", DGenModOutputRole::Trigger),
            mod_out(2, 1, "vel", DGenModOutputRole::Velocity),
            mod_out(3, 2, "note", DGenModOutputRole::Note),
            mod_out(4, 3, "dur", DGenModOutputRole::Duration),
            mod_out(5, 4, "x", DGenModOutputRole::Mod),
            mod_out(6, 5, "y", DGenModOutputRole::Mod),
            mod_out(7, 6, "z", DGenModOutputRole::Mod),
            mod_out(8, 7, "w", DGenModOutputRole::Mod),
            mod_out(9, 8, "extra", DGenModOutputRole::Mod),
        ];

        let (mode, routes) = auto_wire_sequencer_outputs(&outputs);
        assert_eq!(mode, SequencerChainMode::Transform);
        let targets: Vec<_> = routes.iter().map(|r| r.target).collect();
        assert_eq!(
            targets,
            vec![
                SequencerOutputTarget::Trigger,
                SequencerOutputTarget::Velocity,
                SequencerOutputTarget::Note { mode: NoteCombineMode::Add },
                SequencerOutputTarget::Duration,
                SequencerOutputTarget::ModLane { lane: 0 },
                SequencerOutputTarget::ModLane { lane: 1 },
                SequencerOutputTarget::ModLane { lane: 2 },
                SequencerOutputTarget::ModLane { lane: 3 },
                SequencerOutputTarget::Off,
            ]
        );
    }

    #[test]
    fn auto_wire_defaults_to_mod_only_when_no_trigger_or_gate_output() {
        let outputs = vec![
            mod_out(1, 0, "lfo_a", DGenModOutputRole::Mod),
            mod_out(2, 1, "lfo_b", DGenModOutputRole::Mod),
        ];

        let (mode, routes) = auto_wire_sequencer_outputs(&outputs);
        assert_eq!(mode, SequencerChainMode::ModOnly);
        assert_eq!(routes[0].target, SequencerOutputTarget::ModLane { lane: 0 });
        assert_eq!(routes[1].target, SequencerOutputTarget::ModLane { lane: 1 });
    }

    #[test]
    fn display_name_handles_trailing_slashes_tiers_and_release_pins() {
        for (raw, expected) in [
            ("Sequencers/Logistic Map", "Logistic Map"),
            ("Sequencers/Logistic Map/", "Logistic Map"),
            ("factory:Sequencers/Logistic Map/", "Logistic Map"),
            ("user:Sequencers/My Seq@2/", "My Seq"),
            ("user:Sequencers/My Seq@2", "My Seq"),
            ("Bounce", "Bounce"),
        ] {
            let kind = SequencerDeviceKind::DGen {
                name: raw.to_string(),
            };
            assert_eq!(kind.display_name(), expected, "raw={raw:?}");
        }
    }
}
