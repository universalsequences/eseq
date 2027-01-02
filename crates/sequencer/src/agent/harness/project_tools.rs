//! Tools that read and change the user's project for mixing: render it
//! offline and measure it, read the mixer, and add, remove and set mix
//! effects and faders. They never touch an instrument.
//!
//! Reads and edits are [`ProjectAction`]s the running app serves on its UI
//! thread, as ordinary undoable edits. A render is slower: the app only
//! writes a snapshot of the project, and this (turn) thread runs the export
//! worker on it in its own process and waits.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::audio_tools::report_value;
use super::live::{self, LiveAction, LiveContext, MixTarget, ProjectAction, RenderSection};
use super::{lock, ToolResult};
use crate::effects::{EffectDescriptor, EffectDescriptorData, ParamKind};
use crate::mix_analysis::analyze_file;

pub const MIX_GUIDE_TOOL: &str = "mix_guide";
pub const MODULATION_GUIDE_TOOL: &str = "modulation_guide";
pub const RENDER_MIX_TOOL: &str = "render_mix";
pub const RENDER_BANDS_TOOL: &str = "render_bands";
pub const LIST_MIXER_TOOL: &str = "list_mixer";
pub const EFFECT_PARAMS_TOOL: &str = "effect_params";
pub const DESCRIBE_EFFECT_TOOL: &str = "describe_effect";
pub const ADD_EFFECT_TOOL: &str = "add_effect";
pub const REMOVE_EFFECT_TOOL: &str = "remove_effect";
pub const SET_EFFECT_PARAMS_TOOL: &str = "set_effect_params";
pub const SET_VOLUME_TOOL: &str = "set_volume";
pub const COPY_TO_ALL_SCENES_TOOL: &str = "copy_effect_to_all_scenes";
pub const TRANSPOSE_TOOL: &str = "transpose_track";
pub const INSTRUMENT_PARAMS_TOOL: &str = "instrument_params";
pub const MODULATION_MAP_TOOL: &str = "modulation_map";
pub const READ_PATTERN_TOOL: &str = "read_pattern";
pub const WRITE_PATTERN_TOOL: &str = "write_pattern";
pub const ADD_MODULATOR_TRACK_TOOL: &str = "add_modulator_track";
pub const PATCH_CABLE_TOOL: &str = "patch_cable";
pub const SET_INSTRUMENT_PARAMS_TOOL: &str = "set_instrument_params";

/// How far the user lets the agent reach into the project, least to most:
/// "suggest" changes nothing, "mix" may edit the mixer and its effects,
/// "sound" may also change how a track sounds (its tuning, its instrument's
/// settings, modulation cables), and "parts" may also write patterns and
/// add tracks.
pub const REACHES: &[&str] = &["suggest", "mix", "sound", "parts"];
pub const DEFAULT_REACH: &str = "mix";

/// The tools that edit the mixer: they need the "mix" reach.
const MIX_EDIT_TOOLS: [&str; 5] =
    [ADD_EFFECT_TOOL, REMOVE_EFFECT_TOOL, SET_EFFECT_PARAMS_TOOL, SET_VOLUME_TOOL, COPY_TO_ALL_SCENES_TOOL];

/// Why `tool` may not run at `reach`, when it may not.
fn refused(tool: &str, reach: &str) -> Option<String> {
    let needs = if tool == WRITE_PATTERN_TOOL || tool == ADD_MODULATOR_TRACK_TOOL {
        "parts"
    } else if tool == TRANSPOSE_TOOL || tool == SET_INSTRUMENT_PARAMS_TOOL || tool == PATCH_CABLE_TOOL {
        "sound"
    } else if MIX_EDIT_TOOLS.contains(&tool) {
        "mix"
    } else {
        return None;
    };
    refused_at(reach, needs)
}

/// Why a tool that needs reach `needs` may not run at `reach`, when it may
/// not. "read" needs nothing; a need that is no known reach is held to the
/// most there is.
pub fn refused_at(reach: &str, needs: &str) -> Option<String> {
    if needs == "read" {
        return None;
    }
    let level = |reach: &str| REACHES.iter().position(|known| *known == reach);
    let needs = if level(needs).is_some() { needs } else { REACHES[REACHES.len() - 1] };
    let level = |reach: &str| level(reach).unwrap_or(0);
    (level(reach) < level(needs)).then(|| match (reach, needs) {
        ("suggest", _) => "The user has set this pane to suggest only: you may measure and read, and change nothing. \
            Tell them exactly what you would change, on which track or bus, from what value to what value."
            .to_string(),
        (_, "parts") => "The user has not allowed this pane to write patterns or add tracks. Tell them what you would \
            write, step by step, and why; they can allow it under the model menu (Mix, sound and parts)."
            .to_string(),
        _ => "The user has set this pane to change the mix only, not the sounds. Tell them what you would change \
            and why, with the number you measured; they can allow it under the model menu (Mix and sound)."
            .to_string(),
    })
}

/// What the agent may change, said in words at the top of the guide.
fn reach_line(reach: &str) -> &'static str {
    match reach {
        "suggest" => "The user has set this pane to SUGGEST ONLY. Measure and read freely; change nothing. \
            Your answer is the list of changes you would make, each with from and to values.",
        "parts" => "The user has set this pane to MIX, SOUND AND PARTS. Besides the mixer and the sounds \
            (`transpose_track`, `set_instrument_params`, `patch_cable`) you may write a track's pattern \
            (`write_pattern`) and add a Modulator track (`add_modulator_track`).",
        "sound" => "The user has set this pane to MIX AND SOUND. Besides the mixer you may retune a track \
            (`transpose_track`) and set an instrument's own parameters (`set_instrument_params`) when the \
            measurements, or what the user asked for, call for a change to the sound itself.",
        _ => "The user has set this pane to MIX. You may edit the mixer and its effects. You may not change a \
            sound: when a track's tuning is the difference, say so with the numbers and what you would set.",
    }
}

const TOOLS: [&str; 20] = [
    MODULATION_GUIDE_TOOL,
    READ_PATTERN_TOOL,
    WRITE_PATTERN_TOOL,
    ADD_MODULATOR_TRACK_TOOL,
    PATCH_CABLE_TOOL,
    MODULATION_MAP_TOOL,
    TRANSPOSE_TOOL,
    INSTRUMENT_PARAMS_TOOL,
    SET_INSTRUMENT_PARAMS_TOOL,
    MIX_GUIDE_TOOL,
    RENDER_MIX_TOOL,
    RENDER_BANDS_TOOL,
    LIST_MIXER_TOOL,
    EFFECT_PARAMS_TOOL,
    DESCRIBE_EFFECT_TOOL,
    ADD_EFFECT_TOOL,
    REMOVE_EFFECT_TOOL,
    SET_EFFECT_PARAMS_TOOL,
    SET_VOLUME_TOOL,
    COPY_TO_ALL_SCENES_TOOL,
];

/// The playbook for matching a mix to a reference.
const MIX_GUIDE: &str = include_str!("../prompts/mix-matching.md");

/// The playbook for wiring modulation.
const MODULATION_GUIDE: &str = include_str!("../prompts/modulation.md");

/// Bars of the current scene a render plays when none are asked for.
pub const DEFAULT_SCENE_BARS: f64 = 8.0;
/// Seconds rendered past the end, for reverb and delay tails.
const TAIL_SECONDS: f64 = 2.0;
const RENDER_SAMPLE_RATE: u32 = 48_000;

/// A mix the agent rendered, for the pane to list and play.
#[derive(Clone, Debug, PartialEq)]
pub struct Render {
    pub label: String,
    pub wav: PathBuf,
    pub integrated_lufs: f64,
}

pub fn is_project_tool(name: &str) -> bool {
    TOOLS.contains(&name)
}

fn target_properties() -> Value {
    json!({
        "track": {"type": "integer", "description": "The track, from 1 (as list_mixer numbers them)"},
        "bus": {"type": "integer", "description": "Or the bus, from 1"}
    })
}

fn with_target(mut properties: Value) -> Value {
    let all = properties.as_object_mut().expect("properties are an object");
    for (key, value) in target_properties().as_object().expect("an object") {
        all.insert(key.clone(), value.clone());
    }
    properties
}

/// The project tools' Messages API definitions.
pub fn tools() -> Vec<Value> {
    vec![
        json!({
            "name": MIX_GUIDE_TOOL,
            "description": "How to match the user's mix to a reference track, or fix a balance problem by \
                measurement: the steps, what the numbers mean, when to stop. Read it before the first \
                render_mix or mix edit of a conversation.",
            "input_schema": {"type": "object", "properties": {}}
        }),
        json!({
            "name": MODULATION_GUIDE_TOOL,
            "description": "How to add movement to a sound with modulation: choosing parameters, modulation \
                inside a track against a Modulator track with its own pattern, pattern lengths that do not \
                repeat every bar, depths, and what you can and cannot check. Read it before wiring any \
                modulation or writing a Modulator's pattern.",
            "input_schema": {"type": "object", "properties": {}}
        }),
        json!({
            "name": RENDER_MIX_TOOL,
            "description": "Render the user's project offline, as it is now, and measure it: the master \
                (as analyze_audio reports a file) and every track and bus where it leaves for the mix, \
                with each one's level per region and `share_pct`, its share of all tracks' energy in \
                that region, which is how you find the tracks that own an excess. The master, and each track \
                and bus with real low end, also carry `low_end`: how the 20-140 Hz range behaves in time \
                (hits a second, how long they hold, their notes, how even they are, how far the level \
                falls between them). A bus is measured after its effects and a track after its own, so \
                a track against the bus it feeds shows what the bus's processing does. `dynamics` \
                is what every Compressor and OTT actually did during the render, read from the same \
                meters the user sees: a Compressor's `reduction` (`typical_db` and `max_db` of gain \
                reduction while it was working, and `active_pct`, the share of the time it was), and \
                for each OTT band its `cut` (downward compression) and `lift` (upward compression \
                raising quiet signal) in the same terms. Set thresholds and ratios from these, not by \
                guessing. Returns the \
                rendered file's path as `wav` for compare_audio. `section`: \"arrangement\" (optionally \
                `from_beat`..`to_beat`), \"scene\" (the current scene looped for `bars`, default 8), \
                or leave it out to use the arrangement when it has clips and the scene otherwise. \
                It takes from a few seconds to a minute and changes nothing in the project.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "section": {"type": "string", "enum": ["arrangement", "scene"]},
                    "from_beat": {"type": "number", "description": "Arrangement only: first beat to render"},
                    "to_beat": {"type": "number", "description": "Arrangement only: beat to stop at"},
                    "bars": {"type": "number", "description": "Scene only: how many bars to play"},
                    "label": {"type": "string", "description": "What to call this render in the pane, e.g. \"before\" or \"after EQ\""},
                    "bands_for": {"type": "array", "items": {"type": "integer"}, "description": "Tracks (from 1) to include third-octave bands for"}
                }
            }
        }),
        json!({
            "name": RENDER_BANDS_TOOL,
            "description": "The 31 third-octave bands of one track or bus as a render already measured it, \
                for placing an EQ on it, with its `low_end`. Nothing is rendered again. `render` is the \
                render's label; the latest when omitted.",
            "input_schema": {
                "type": "object",
                "properties": with_target(json!({"render": {"type": "string", "description": "A render's label"}}))
            }
        }),
        json!({
            "name": LIST_MIXER_TOOL,
            "description": "The user's mixer as it is now: every track and bus with its fader (dB), pan, \
                mute, where it is routed, its sends, and its effects by slot. Use effect_params for an \
                effect's settings. It changes nothing.",
            "input_schema": {"type": "object", "properties": {}}
        }),
        json!({
            "name": EFFECT_PARAMS_TOOL,
            "description": "The parameters of one effect on a track or bus, each with its value, range and \
                unit (a choice lists its `options`). It changes nothing.",
            "input_schema": {
                "type": "object",
                "properties": with_target(json!({"slot": {"type": "integer", "description": "The effect's slot, from 1"}})),
                "required": ["slot"]
            }
        }),
        json!({
            "name": DESCRIBE_EFFECT_TOOL,
            "description": "A built-in effect's parameters with their ranges and defaults, before adding \
                it. Without `name`: the built-in effects that can be added. With the name of a custom \
                effect on a track or bus (one list_mixer shows that is not a built-in): its DSP source \
                and its README when it has one, which is the only place a stepped parameter's values \
                (a ratio of 0, 1 or 2) and what the effect does to the signal are written down. Read \
                it before changing a custom effect's settings. It changes nothing.",
            "input_schema": {
                "type": "object",
                "properties": {"name": {"type": "string", "description": "e.g. \"EQ8\", \"Filter\", \"Compressor\""}}
            }
        }),
        json!({
            "name": ADD_EFFECT_TOOL,
            "description": "Add a built-in effect at the end of a track's or bus's chain, at its defaults \
                (an EQ8 added this way changes nothing until a band is set). Returns its slot and \
                parameters. One undo step for the user. Only when they asked for a mix change.",
            "input_schema": {
                "type": "object",
                "properties": with_target(json!({"name": {"type": "string", "description": "A name describe_effect lists"}})),
                "required": ["name"]
            }
        }),
        json!({
            "name": REMOVE_EFFECT_TOOL,
            "description": "Remove the effect in a slot of a track or bus: for taking back one you added. \
                One undo step for the user. Never remove an effect the user made unless they ask.",
            "input_schema": {
                "type": "object",
                "properties": with_target(json!({"slot": {"type": "integer", "description": "The effect's slot, from 1"}})),
                "required": ["slot"]
            }
        }),
        json!({
            "name": SET_EFFECT_PARAMS_TOOL,
            "description": "Set parameters of one effect on a track or bus, by name: a number in the \
                parameter's own unit and range (effect_params shows them), or for a choice its option \
                label. Returns each parameter's old value as `was`, so a change can be taken back by \
                setting it again. An effect with an `enabled` parameter is bypassed by setting it false: \
                bypass, render_mix, and set it back is how to measure what an effect contributes. \
                The user hears it at once and can undo it. Values are stored for the \
                current scene (see copy_effect_to_all_scenes). Only when they asked for a mix change.",
            "input_schema": {
                "type": "object",
                "properties": with_target(json!({
                    "slot": {"type": "integer", "description": "The effect's slot, from 1"},
                    "params": {"type": "object", "description": "Parameter name to value, e.g. {\"b1 enabled\": 1, \"b1 type\": \"bell\", \"b1 freq\": 60, \"b1 gain\": -4}"}
                })),
                "required": ["slot", "params"]
            }
        }),
        json!({
            "name": SET_VOLUME_TOOL,
            "description": "Set a track's or bus's fader, in dB (0 is unity, -60 to +6). Returns the old \
                level as `was`. Undoable. Only when the user asked for a mix change.",
            "input_schema": {
                "type": "object",
                "properties": with_target(json!({"db": {"type": "number"}})),
                "required": ["db"]
            }
        }),
        json!({
            "name": TRANSPOSE_TOOL,
            "description": "Move every note a track plays by a number of semitones (-48 to 48, 0 is as \
                written; fractions allowed): the track's base note. list_mixer shows the current value as \
                `transpose_semitones`. This changes the sound, not the mix: use it when `low_end.pitches` \
                shows a kick or bass sitting well away from where the reference's does, and say what you \
                measured. A semitone is about 6% in frequency: from 104 Hz to 55 Hz is -11. Returns the \
                old value as `was`; undoable; stored for the current scene. On a rack track it tunes one \
                pad's instrument (`pad`, or the only one). Only when the user allows sound changes.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "track": {"type": "integer", "description": "The track, from 1"},
                    "pad": {"type": "integer", "description": "On a rack track, which pad's instrument, from 1 (list_mixer shows `rack_pads`); not needed when the rack has one"},
                    "semitones": {"type": "number", "description": "The new offset from the written notes, not a change from the current one"}
                },
                "required": ["track", "semitones"]
            }
        }),
        json!({
            "name": MODULATION_MAP_TOOL,
            "description": "Everything that modulates something in the current scene, in one read: for each track \
                and bus, the modulation slots in use on its instrument and effects (each slot's source and that \
                source's settings), what each slot moves and by how much, the cables arriving at its ext1 to ext4 \
                inputs and which track each comes from, and which tracks are Modulators. Read this before judging \
                or changing an effect or instrument that shows as disabled or behaves oddly: it may be switched or \
                swept by a modulator (a DJ Mixer whose `enabled` is moved by ext1, for one). It changes nothing.",
            "input_schema": {"type": "object", "properties": {}}
        }),
        json!({
            "name": READ_PATTERN_TOOL,
            "description": "A track's pattern in the current scene: how many steps it has, its step rate, how long \
                one pass is in beats and bars, and the steps that are on, each with its `note` (semitones from the \
                track's base note: 0 is the base, 12 an octave up), `velocity` (0 to 1) and `length` (in steps), and \
                `locks`: the instrument settings that step holds its own value for, by name. \
                On a rack track the locks are those of one pad's instrument (`pad`, or the only one). \
                It changes nothing.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "track": {"type": "integer", "description": "The track, from 1"},
                    "pad": {"type": "integer", "description": "On a rack track, which pad's instrument, from 1 (list_mixer shows `rack_pads`); not needed when the rack has one"}
                },
                "required": ["track"]
            }
        }),
        json!({
            "name": WRITE_PATTERN_TOOL,
            "description": "Write steps of a track's pattern in the current scene: a rhythm, a melody, or the \
                steps that fire a Modulator. `notes` lists the steps to set, each `{step, note?, velocity?, \
                length?, on?, locks?}`: step counts from 1; a step given a note, velocity, length or lock is \
                switched on; `locks` holds instrument settings for that step alone, by the names \
                instrument_params shows, as `{name: value}` (a choice by its label; null removes a lock): the \
                step plays with those values and the others with the track's own. On a Modulator that makes \
                each step a different shape: `{\"mode\": \"lfo\"}` on one step and `{\"mode\": \"adsr\", \
                \"attack\": 5}` on another; \
                `on: false` switches one off; steps not listed are left as they are unless `clear` is true, \
                which empties the pattern first. `steps` sets the pattern's length (1 to 256) and `step_rate` \
                what one step lasts: 16 is sixteenth notes, 8 eighths, 4 quarters, with T for triplets (16T). \
                A length that does not fill whole bars makes the pattern drift against the others: 13 or 7 \
                steps at 16 against a 16-step part only lines up again after 13 or 7 bars. That is a good way \
                to keep modulation from repeating every bar. Each change is undoable. Returns the pattern as \
                read_pattern does, with what it was. Only when the user allows writing parts.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "track": {"type": "integer", "description": "The track, from 1"},
                    "pad": {"type": "integer", "description": "On a rack track, which pad's instrument, from 1 (list_mixer shows `rack_pads`); not needed when the rack has one"},
                    "steps": {"type": "integer", "description": "The pattern's length in steps"},
                    "step_rate": {"type": "string", "description": "What one step lasts: 1, 2, 4, 8, 16, 32, 64, or with T for triplets"},
                    "clear": {"type": "boolean", "description": "Empty the pattern before writing"},
                    "notes": {"type": "array", "items": {"type": "object"}, "description": "The steps to set: {step, note?, velocity?, length?, on?, locks?: {instrument parameter: value}}"}
                },
                "required": ["track"]
            }
        }),
        json!({
            "name": ADD_MODULATOR_TRACK_TOOL,
            "description": "Add a Modulator track at the end of the project: a track that makes a control signal \
                and no sound. Its `mode` (simple, adsr, curve, lfo) and shape are its instrument parameters \
                (instrument_params, set_instrument_params); in the stepped modes each step that is on in its \
                pattern fires it, with the step's velocity as the level. Returns its track number. Undoable. Only \
                when the user allows writing parts.",
            "input_schema": {"type": "object", "properties": {}}
        }),
        json!({
            "name": PATCH_CABLE_TOOL,
            "description": "Patch a modulation cable from a Modulator track's output into ext input 1 to 4 of a \
                track or bus, or with `remove` true take it out. The cable only delivers the signal: for it to \
                move anything, a modulation slot on the destination's instrument or one of its effects must have \
                that ext input as its source (the slot's `mod1_source` parameter set to ext1, say) and a depth \
                on the parameter to move (modulation_map shows the names). Cables belong to the current scene. \
                Undoable. Only when the user allows sound changes.",
            "input_schema": {
                "type": "object",
                "properties": with_target(json!({
                    "from_track": {"type": "integer", "description": "The Modulator track, from 1"},
                    "ext": {"type": "integer", "description": "The destination's input, 1 to 4"},
                    "remove": {"type": "boolean"}
                })),
                "required": ["from_track", "ext"]
            }
        }),
        json!({
            "name": INSTRUMENT_PARAMS_TOOL,
            "description": "The parameters of the instrument on a track, each with its value, range and unit, \
                and the instrument's id. With `source` true, also its DSP source and README when they can be \
                found: read them to learn what a parameter does to the sound and what a stepped one's values \
                mean, rather than guessing from its name. Also its `transpose_semitones`. A rack track keeps its \
                instruments on pads: this reads the pad's instrument (`pad`, or the only one). Drum kits are \
                racks, so a kick or a hat is usually a pad. It changes nothing.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "track": {"type": "integer", "description": "The track, from 1"},
                    "pad": {"type": "integer", "description": "On a rack track, which pad's instrument, from 1 (list_mixer shows `rack_pads`); not needed when the rack has one"},
                    "source": {"type": "boolean", "description": "Include the instrument's DSP source and README"}
                },
                "required": ["track"]
            }
        }),
        json!({
            "name": SET_INSTRUMENT_PARAMS_TOOL,
            "description": "Set parameters of the instrument on a track, by name, as set_effect_params does for \
                an effect: numbers in the parameter's own unit and range, or a choice's label. Returns each \
                old value as `was`. This changes the sound itself, so it is not a mix move: use it for what \
                the mixer cannot do (a kick's decay or tone, a pitch envelope) when a measurement shows the \
                need or the user asked for a change of sound. Change few parameters by modest amounts, \
                render_mix, and check the number you meant to move. Read the source first when a \
                parameter's effect is not obvious. These are base values for the current scene: a step's own \
                locked value, a macro or modulation may still override one. Undoable. Only when the user \
                allows sound changes.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "track": {"type": "integer", "description": "The track, from 1"},
                    "pad": {"type": "integer", "description": "On a rack track, which pad's instrument, from 1 (list_mixer shows `rack_pads`); not needed when the rack has one"},
                    "params": {"type": "object", "description": "Parameter name to value"}
                },
                "required": ["track", "params"]
            }
        }),
        json!({
            "name": COPY_TO_ALL_SCENES_TOOL,
            "description": "Copy one effect's values, as they are in the current scene, to every scene of \
                the project: effect settings are stored per scene, so without this a change is heard in \
                the current scene only. This step is not undoable and reaches scenes you have not measured: ask the user before \
                calling it, and only once the values are settled.",
            "input_schema": {
                "type": "object",
                "properties": with_target(json!({"slot": {"type": "integer", "description": "The effect's slot, from 1"}})),
                "required": ["slot"]
            }
        }),
    ]
}

/// The channel `input` names with `track` or `bus` (from 1).
fn target_arg(input: &Value) -> Result<MixTarget, String> {
    let index = |key: &str| match input[key].as_u64() {
        Some(0) => Err(format!("`{key}` counts from 1")),
        Some(number) => Ok(Some(number as usize - 1)),
        None => Ok(None),
    };
    match (index("track")?, index("bus")?) {
        (Some(track), None) => Ok(MixTarget::Track(track)),
        (None, Some(bus)) => Ok(MixTarget::Bus(bus)),
        (Some(_), Some(_)) => Err("give `track` or `bus`, not both".to_string()),
        (None, None) => Err("`track` or `bus` is required".to_string()),
    }
}

/// The rack pad `input` names with `pad` (from 1), if it names one.
fn pad_arg(input: &Value) -> Result<Option<usize>, String> {
    match input["pad"].as_u64() {
        Some(0) => Err("`pad` counts from 1".to_string()),
        Some(pad) => Ok(Some(pad as usize - 1)),
        None => Ok(None),
    }
}

fn slot_arg(input: &Value) -> Result<usize, String> {
    match input["slot"].as_u64() {
        Some(0) => Err("`slot` counts from 1".to_string()),
        Some(slot) => Ok(slot as usize - 1),
        None => Err("`slot` is required".to_string()),
    }
}

/// One parameter of `descriptor` as the agent reads it; `value` is its
/// current setting, or its default when describing an effect not yet added.
pub fn param_row(descriptor: &EffectDescriptorData, index: usize, value: Option<f32>) -> Value {
    let param = &descriptor.params[index];
    let number = |value: f32| json!((value as f64 * 10_000.0).round() / 10_000.0);
    let mut row = Map::new();
    row.insert("name".into(), json!(param.name));
    match &param.kind {
        ParamKind::Enum { labels } => {
            let shown = value.unwrap_or(param.default).round().max(0.0) as usize;
            row.insert("value".into(), json!(labels.get(shown).cloned().unwrap_or_else(|| shown.to_string())));
            row.insert("options".into(), json!(labels));
        }
        ParamKind::Boolean => {
            row.insert("value".into(), json!(value.unwrap_or(param.default) >= 0.5));
        }
        ParamKind::Continuous { unit } => {
            row.insert("value".into(), number(value.unwrap_or(param.default)));
            row.insert("min".into(), number(param.min));
            row.insert("max".into(), number(param.max));
            if let Some(unit) = unit {
                // A % stored as a ratio is set as the ratio.
                row.insert("unit".into(), json!(if param.percent_ratio { "ratio (shown as %)" } else { unit.as_str() }));
            }
        }
    }
    if value.is_some() {
        row.insert("default".into(), number(param.default));
    }
    Value::Object(row)
}

/// Every parameter of `descriptor` a mix tool may set, with `values` when
/// the effect exists. Parameters the host wires itself (a sidechain source)
/// are left out.
pub fn param_rows(descriptor: &EffectDescriptorData, values: Option<&[f32]>) -> Vec<Value> {
    (0..descriptor.params.len())
        .filter(|&index| descriptor.params[index].host_control.is_none())
        .map(|index| param_row(descriptor, index, values.map(|values| values.get(index).copied().unwrap_or(descriptor.params[index].default))))
        .collect()
}

fn describe_effect(input: &Value) -> Result<Value, String> {
    let Some(name) = input["name"].as_str().filter(|name| !name.trim().is_empty()) else {
        return Ok(json!({ "effects": crate::effects::builtin_effect_names() }));
    };
    // A built-in written in DGenLisp describes itself by its source, as a
    // custom effect does; unlike one, add_effect can add it.
    if let Some(builtin) = crate::effects::builtin_effect_names()
        .into_iter()
        .find(|known| known.eq_ignore_ascii_case(name.trim()))
        .and_then(crate::effects::dgen_builtin::find)
    {
        return Ok(json!({
            "name": builtin.name,
            "note": "A built-in written in DGenLisp: each (param ...) is a setting, and the code says what \
                its values do. add_effect adds it; effect_params then shows the settings with their ranges.",
            "dsp": builtin.source,
        }));
    }
    let Some(descriptor) = EffectDescriptor::builtin_insert(name.trim()).filter(|descriptor| !EffectDescriptor::is_retired_builtin_insert_name(&descriptor.name)) else {
        return custom_effect_source(name.trim(), &crate::app_paths::app_paths().effect_dirs()).ok_or_else(|| {
            format!(
                "no built-in or custom effect named `{name}`; the built-ins are: {}",
                crate::effects::builtin_effect_names().join(", ")
            )
        });
    };
    Ok(json!({ "name": descriptor.name, "params": param_rows(&descriptor, None) }))
}

/// The folder of the instrument with id `id` ("factory:Drums/808 Kick@1",
/// "user:granu-aqua") in one of `roots`: its path under a root, or failing
/// that a folder of its name up to three levels down.
fn instrument_folder(id: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    let relative = id.rsplit_once(':').map_or(id, |(_, rest)| rest);
    let relative = relative.split_once('@').map_or(relative, |(path, _)| path);
    if relative.is_empty() || relative.split('/').any(|part| part.is_empty() || part.starts_with('.')) {
        return None;
    }
    let has_source = |folder: &Path| folder.join("dsp.lisp").is_file();
    if let Some(found) = roots.iter().rev().map(|root| root.join(relative)).find(|folder| has_source(folder)) {
        return Some(found);
    }
    let name = relative.rsplit('/').next()?;
    fn search(folder: &Path, name: &str, depth: usize, has_source: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
        let entries = std::fs::read_dir(folder).ok()?;
        let folders: Vec<PathBuf> = entries.filter_map(Result::ok).map(|entry| entry.path()).filter(|path| path.is_dir()).collect();
        if let Some(found) = folders.iter().find(|path| path.file_name().is_some_and(|file| file == name) && has_source(path)) {
            return Some(found.clone());
        }
        (depth > 0).then(|| folders.iter().find_map(|path| search(path, name, depth - 1, has_source))).flatten()
    }
    roots.iter().rev().find_map(|root| search(root, name, 2, &has_source))
}

/// Add the instrument's own source to the answer of an instrument_params
/// call that asked for it.
fn with_instrument_source(mut answer: Value, roots: &[PathBuf]) -> Value {
    let folder = answer["instrument"].as_str().and_then(|id| instrument_folder(id, roots));
    match folder.and_then(|folder| Some((read_source(folder.join("dsp.lisp"))?, read_source(folder.join("README.md"))))) {
        Some((dsp, readme)) => {
            answer["dsp"] = json!(dsp);
            if let Some(readme) = readme {
                answer["readme"] = json!(readme);
            }
        }
        None => answer["source"] = json!("not found: this instrument's DSP is not in a folder the app can read"),
    }
    answer
}

/// A source file's text, cut to what a result may carry.
fn read_source(path: PathBuf) -> Option<String> {
    let mut text = std::fs::read_to_string(path).ok()?;
    if text.len() > SOURCE_LIMIT {
        let mut end = SOURCE_LIMIT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n[cut short]");
    }
    Some(text)
}

/// The most of one source file a result carries.
const SOURCE_LIMIT: usize = 40_000;

/// A custom effect's own description of itself: its DSP source and README
/// from its folder in one of `roots` (supporting subfolder paths like
/// `Analog/Tape` and unique leaf lookup). Not addable by add_effect.
fn custom_effect_source(name: &str, roots: &[PathBuf]) -> Option<Value> {
    if name.contains('\\') {
        return None;
    }
    let folder = instrument_folder(name.trim_end_matches('/'), roots)?;
    let dsp = read_source(folder.join("dsp.lisp"))?;
    let mut out = json!({
        "name": name,
        "custom": true,
        "note": "A custom effect, written in DGenLisp. Each (param ...) is a setting effect_params shows; \
            read how the code uses it to learn what its values mean. add_effect cannot add it.",
        "dsp": dsp,
    });
    if let Some(readme) = read_source(folder.join("README.md")) {
        out["readme"] = json!(readme);
    }
    Some(out)
}

fn section_arg(input: &Value) -> Result<RenderSection, String> {
    let positive = |key: &str| match input[key].as_f64() {
        Some(value) if value.is_finite() && value >= 0.0 => Ok(Some(value)),
        Some(_) => Err(format!("`{key}` must be a positive number")),
        None => Ok(None),
    };
    match input["section"].as_str() {
        Some("scene") => Ok(RenderSection::Scene { bars: positive("bars")?.filter(|bars| *bars > 0.0).unwrap_or(DEFAULT_SCENE_BARS) }),
        Some("arrangement") => Ok(RenderSection::Arrangement { from_beat: positive("from_beat")?, to_beat: positive("to_beat")? }),
        Some(other) => Err(format!("`section` is \"arrangement\" or \"scene\", not \"{other}\"")),
        None if input["from_beat"].is_number() || input["to_beat"].is_number() => {
            Ok(RenderSection::Arrangement { from_beat: positive("from_beat")?, to_beat: positive("to_beat")? })
        }
        None if input["bars"].is_number() => {
            Ok(RenderSection::Scene { bars: positive("bars")?.filter(|bars| *bars > 0.0).unwrap_or(DEFAULT_SCENE_BARS) })
        }
        None => Ok(RenderSection::Auto),
    }
}

/// The text of a live answer, or its text as the error.
fn answer_text(result: ToolResult) -> Result<String, String> {
    let text = result.content.first().and_then(|block| block["text"].as_str()).unwrap_or_default().to_string();
    if result.is_error {
        Err(text)
    } else {
        Ok(text)
    }
}

fn ask(context: &dyn LiveContext, action: ProjectAction) -> ToolResult {
    live::ask_as(context.host(), context.cancel(), context.client(), LiveAction::Project(action))
}

/// The last lines of the worker's log: why a render failed.
fn log_tail(path: &Path) -> String {
    let log = std::fs::read_to_string(path).unwrap_or_default();
    let lines: Vec<&str> = log.lines().filter(|line| !line.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(6)..].join("\n")
}

/// Run the export worker on the snapshot in `dir` and wait for it, stopping
/// it when the turn is cancelled.
fn run_worker(context: &dyn LiveContext, dir: &Path, snapshot: &Value) -> Result<(PathBuf, PathBuf), String> {
    let executable = std::env::current_exe().map_err(|error| format!("cannot find the app's executable: {error}"))?;
    let project = snapshot["project"].as_str().ok_or("the app did not say where it wrote the project")?;
    let (wav, stems, cancel, log_path) = (dir.join("mix.wav"), dir.join("stems.json"), dir.join("cancel"), dir.join("worker.log"));
    let log = std::fs::File::create(&log_path).map_err(|error| error.to_string())?;
    let mut command = Command::new(executable);
    command
        .arg("export-worker")
        .arg("--project")
        .arg(project)
        .arg("--out")
        .arg(&wav)
        .arg("--sample-rate")
        .arg(snapshot["sample_rate"].as_u64().map_or(RENDER_SAMPLE_RATE, |rate| rate as u32).to_string())
        .arg("--tail")
        .arg(TAIL_SECONDS.to_string())
        .arg("--analysis-file")
        .arg(&stems)
        .arg("--cancel-file")
        .arg(&cancel)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|error| error.to_string())?)
        .stderr(log);
    if let (Some(from), Some(to)) = (snapshot["from_beat"].as_f64(), snapshot["to_beat"].as_f64()) {
        command.arg("--start-beat").arg(from.to_string()).arg("--end-beat").arg(to.to_string());
    }
    let mut child = command.spawn().map_err(|error| format!("could not start the render: {error}"))?;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => return Err(format!("lost the render: {error}")),
        }
        if context.cancel().load(Ordering::Relaxed) {
            // The worker removes its unfinished file when it sees this.
            let _ = std::fs::File::create(&cancel);
            let _ = child.wait();
            return Err("Stopped.".to_string());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if !status.success() {
        return Err(format!("the render failed:\n{}", log_tail(&log_path)));
    }
    Ok((wav, stems))
}

/// The stems of a render as rows for the agent: each track's level per
/// region with its share of all tracks' energy there, and the buses' levels.
fn stem_rows(stems: &Value, bands_for: &[u64]) -> (Vec<Value>, Vec<Value>, Vec<String>) {
    let rows = stems["stems"].as_array().cloned().unwrap_or_default();
    let audible = |row: &Value| row["report"]["sample_peak_dbfs"].as_f64().is_some_and(|peak| peak > -90.0);
    let region_power = |row: &Value, region: usize| {
        row["report"]["groups"][region]["db"].as_f64().map_or(0.0, |db| 10f64.powf(db / 10.0))
    };
    let regions = rows.first().and_then(|row| row["report"]["groups"].as_array()).map_or(0, Vec::len);
    let totals: Vec<f64> = (0..regions)
        .map(|region| rows.iter().filter(|row| row["kind"] == "track" && audible(row)).map(|row| region_power(row, region)).sum())
        .collect();
    let (mut tracks, mut buses, mut silent) = (Vec::new(), Vec::new(), Vec::new());
    for row in &rows {
        let is_track = row["kind"] == "track";
        let number = row["index"].as_u64().unwrap_or(0) + 1;
        let name = row["name"].as_str().unwrap_or_default();
        if !audible(row) {
            if is_track {
                silent.push(format!("{number} {name}"));
            }
            continue;
        }
        let mut by_region = Map::new();
        for region in 0..regions {
            let group = &row["report"]["groups"][region];
            let mut cell = json!({ "db": group["db"], "side_pct": group["side_pct"] });
            if is_track && totals[region] > 0.0 {
                cell["share_pct"] = json!((1000.0 * region_power(row, region) / totals[region]).round() / 10.0);
            }
            by_region.insert(group["name"].as_str().unwrap_or_default().to_string(), cell);
        }
        let mut entry = json!({
            if is_track { "track" } else { "bus" }: number,
            "name": name,
            "integrated_lufs": row["report"]["integrated_lufs"],
            "peak_dbfs": row["report"]["sample_peak_dbfs"],
            "regions": by_region,
        });
        if is_track && bands_for.contains(&number) {
            entry["bands"] = row["report"]["bands"].clone();
        }
        if !row["report"]["low_end"].is_null() {
            entry["low_end"] = row["report"]["low_end"].clone();
        }
        if is_track { &mut tracks } else { &mut buses }.push(entry);
    }
    (tracks, buses, silent)
}

fn read_stems(path: &Path) -> Result<Value, String> {
    std::fs::read(path)
        .map_err(|error| error.to_string())
        .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|error| error.to_string()))
        .map_err(|error| format!("the render's track measurements could not be read: {error}"))
}

/// One stem's bands out of the measurements a render left beside its file.
fn render_bands(context: &dyn LiveContext, input: &Value) -> Result<Value, String> {
    let (kind, index) = match target_arg(input)? {
        MixTarget::Track(track) => ("track", track),
        MixTarget::Bus(bus) => ("bus", bus),
    };
    let wanted = input["render"].as_str().map(str::trim).filter(|label| !label.is_empty());
    let render = {
        let renders = lock(&context.host().renders);
        let found = match wanted {
            Some(label) => renders.iter().rev().find(|render| render.label.eq_ignore_ascii_case(label)),
            None => renders.last(),
        };
        found.cloned().ok_or_else(|| match wanted {
            Some(label) => format!(
                "no render labelled `{label}`; there are: {}",
                renders.iter().map(|render| render.label.as_str()).collect::<Vec<_>>().join(", ")
            ),
            None => "nothing has been rendered yet: render_mix first".to_string(),
        })?
    };
    let stems = read_stems(&render.wav.with_file_name("stems.json"))?;
    let row = stems["stems"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["kind"] == kind && row["index"].as_u64() == Some(index as u64)))
        .ok_or_else(|| format!("render `{}` has no {kind} {}", render.label, index + 1))?;
    let mut out = json!({
        "render": render.label,
        kind: index + 1,
        "name": row["name"],
        "integrated_lufs": row["report"]["integrated_lufs"],
        "bands": row["report"]["bands"],
    });
    if !row["report"]["low_end"].is_null() {
        out["low_end"] = row["report"]["low_end"].clone();
    }
    Ok(out)
}

/// What the render's dynamics effects did, addressed as the mix tools
/// address an effect: track or bus from 1, slot from 1.
fn dynamics_rows(stems: &Value) -> Vec<Value> {
    let rows = stems["dynamics"].as_array().cloned().unwrap_or_default();
    rows.into_iter()
        .filter_map(|mut row| {
            let kind = row["kind"].as_str()?.to_string();
            let (index, slot) = (row["index"].as_u64()?, row["slot"].as_u64()?);
            let fields = row.as_object_mut()?;
            fields.remove("kind");
            fields.remove("index");
            fields.insert(kind, json!(index + 1));
            fields.insert("slot".to_string(), json!(slot + 1));
            Some(row)
        })
        .collect()
}

/// Render the mix: `snapshot` has the app write the project into a folder,
/// and the export worker, started here, renders it.
fn render_mix(context: &dyn LiveContext, input: &Value, snapshot: &dyn Fn(&Path) -> ToolResult) -> Result<Value, String> {
    section_arg(input)?;
    let number = lock(&context.host().renders).len() + 1;
    let label = input["label"].as_str().map(str::trim).filter(|label| !label.is_empty()).map_or_else(|| format!("render {number}"), str::to_string);
    let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_millis());
    let dir = context.renders_dir().join(format!("{millis}-{number}"));
    std::fs::create_dir_all(&dir).map_err(|error| format!("cannot make {}: {error}", dir.display()))?;
    let snapshot: Value = serde_json::from_str(&answer_text(snapshot(&dir))?)
        .map_err(|error| format!("the app's snapshot could not be read: {error}"))?;
    let (wav, stems_path) = run_worker(context, &dir, &snapshot)?;
    let master = analyze_file(&wav, None)?;
    let stems = read_stems(&stems_path)?;
    let bands_for: Vec<u64> = input["bands_for"].as_array().map(|tracks| tracks.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
    let (tracks, buses, silent) = stem_rows(&stems, &bands_for);
    lock(&context.host().renders).push(Render { label: label.clone(), wav: wav.clone(), integrated_lufs: master.integrated_lufs });
    context.changed();
    let mut section = snapshot.clone();
    section.as_object_mut().map(|section| section.remove("project"));
    Ok(json!({
        "label": label,
        "wav": wav,
        "rendered": section,
        "master": report_value(&master, false),
        "tracks": tracks,
        "buses": buses,
        "dynamics": dynamics_rows(&stems),
        "silent_tracks": silent,
    }))
}

/// The app's side of a render that its caller runs: not one of [`TOOLS`], so
/// no agent is offered it.
pub const SNAPSHOT_TOOL: &str = "project_snapshot";

/// Write the project as it is now into the folder `dir` of `input`, for the
/// section `render_mix`'s arguments in `input` name, and say what was written.
pub(super) fn snapshot(context: &dyn LiveContext, input: &Value) -> ToolResult {
    let Some(dir) = input["dir"].as_str().map(PathBuf::from).filter(|dir| dir.is_absolute()) else {
        return ToolResult::error("`dir` is required: the absolute path of an existing folder");
    };
    match section_arg(input) {
        Ok(section) => ask(context, ProjectAction::Snapshot { dir, section }),
        Err(why) => ToolResult::error(why),
    }
}

/// A tool's value, or why not, as its result.
fn result_of(outcome: Result<Value, String>) -> ToolResult {
    match outcome {
        Ok(Value::String(text)) => ToolResult::ok(text),
        Ok(value) => ToolResult::ok(value.to_string()),
        Err(why) => ToolResult::error(why),
    }
}

/// `render_mix` or `render_bands` for a caller outside the app, which runs
/// the export worker itself and keeps its renders on `context`'s host:
/// `snapshot` has the app write the project into a folder ([`SNAPSHOT_TOOL`]).
/// None when `name` is neither.
pub fn call_render(context: &dyn LiveContext, name: &str, input: &Value, snapshot: &dyn Fn(&Path) -> ToolResult) -> Option<ToolResult> {
    match name {
        RENDER_MIX_TOOL => Some(result_of(render_mix(context, input, snapshot))),
        RENDER_BANDS_TOOL => Some(result_of(render_bands(context, input))),
        _ => None,
    }
}

pub(super) fn call(context: &dyn LiveContext, name: &str, input: &Value) -> ToolResult {
    let action = || -> Result<ProjectAction, String> {
        Ok(match name {
            LIST_MIXER_TOOL => ProjectAction::Mixer,
            EFFECT_PARAMS_TOOL => ProjectAction::EffectParams { target: target_arg(input)?, slot: slot_arg(input)? },
            ADD_EFFECT_TOOL => {
                let name = input["name"].as_str().map(str::trim).filter(|name| !name.is_empty()).ok_or("`name` is required")?;
                ProjectAction::AddEffect { target: target_arg(input)?, name: name.to_string() }
            }
            REMOVE_EFFECT_TOOL => ProjectAction::RemoveEffect { target: target_arg(input)?, slot: slot_arg(input)? },
            SET_EFFECT_PARAMS_TOOL => {
                let params: Vec<(String, Value)> = input["params"]
                    .as_object()
                    .map(|params| params.iter().map(|(name, value)| (name.clone(), value.clone())).collect())
                    .unwrap_or_default();
                if params.is_empty() {
                    return Err("`params` needs at least one name and value".to_string());
                }
                ProjectAction::SetEffectParams { target: target_arg(input)?, slot: slot_arg(input)?, params }
            }
            SET_VOLUME_TOOL => {
                let db = input["db"].as_f64().filter(|db| db.is_finite()).ok_or("`db` is required")?;
                ProjectAction::SetVolume { target: target_arg(input)?, db }
            }
            COPY_TO_ALL_SCENES_TOOL => ProjectAction::CopyToAllScenes { target: target_arg(input)?, slot: slot_arg(input)? },
            MODULATION_MAP_TOOL => ProjectAction::ModulationMap,
            ADD_MODULATOR_TRACK_TOOL => ProjectAction::AddModulatorTrack,
            READ_PATTERN_TOOL | WRITE_PATTERN_TOOL => {
                let MixTarget::Track(track) = target_arg(&json!({ "track": input["track"] }))? else { unreachable!("a track was asked for") };
                let pad = pad_arg(input)?;
                if name == READ_PATTERN_TOOL {
                    ProjectAction::ReadPattern { track, pad }
                } else {
                    let notes = input["notes"].as_array().cloned().unwrap_or_default();
                    let steps = input["steps"].as_u64().map(|steps| steps as usize);
                    let rate = input["step_rate"].as_str().map(str::to_string).or_else(|| input["step_rate"].as_u64().map(|rate| rate.to_string()));
                    let clear = input["clear"].as_bool() == Some(true);
                    if notes.is_empty() && steps.is_none() && rate.is_none() && !clear {
                        return Err("nothing to write: give `notes`, `steps`, `step_rate` or `clear`".to_string());
                    }
                    ProjectAction::WritePattern { track, steps, rate, clear, notes, pad }
                }
            }
            PATCH_CABLE_TOOL => {
                let MixTarget::Track(from_track) = target_arg(&json!({ "track": input["from_track"] })).map_err(|_| "`from_track` is required, from 1".to_string())? else {
                    unreachable!("a track was asked for")
                };
                let input_number = match input["ext"].as_u64() {
                    Some(ext @ 1..=4) => ext as usize - 1,
                    _ => return Err("`ext` is 1 to 4".to_string()),
                };
                ProjectAction::PatchCable { from_track, to: target_arg(input)?, input: input_number, remove: input["remove"].as_bool() == Some(true) }
            }
            INSTRUMENT_PARAMS_TOOL | SET_INSTRUMENT_PARAMS_TOOL => {
                let MixTarget::Track(track) = target_arg(&json!({ "track": input["track"] }))? else { unreachable!("a track was asked for") };
                let pad = pad_arg(input)?;
                if name == INSTRUMENT_PARAMS_TOOL {
                    ProjectAction::InstrumentParams { track, pad }
                } else {
                    let params: Vec<(String, Value)> = input["params"]
                        .as_object()
                        .map(|params| params.iter().map(|(name, value)| (name.clone(), value.clone())).collect())
                        .unwrap_or_default();
                    if params.is_empty() {
                        return Err("`params` needs at least one name and value".to_string());
                    }
                    ProjectAction::SetInstrumentParams { track, pad, params }
                }
            }
            TRANSPOSE_TOOL => {
                let MixTarget::Track(track) = target_arg(&json!({ "track": input["track"] }))? else { unreachable!("a track was asked for") };
                let semitones = input["semitones"].as_f64().filter(|value| value.is_finite()).ok_or("`semitones` is required")?;
                ProjectAction::Transpose { track, pad: pad_arg(input)?, semitones }
            }
            _ => return Err(format!("`{name}` is not a project tool")),
        })
    };
    let reach = lock(&context.host().reach).clone();
    if let Some(why) = refused(name, &reach) {
        return ToolResult::error(why);
    }
    let local = match name {
        MIX_GUIDE_TOOL => Some(Ok(Value::String(format!("{}\n\n{MIX_GUIDE}", reach_line(&reach))))),
        MODULATION_GUIDE_TOOL => Some(Ok(Value::String(format!("{}\n\n{MODULATION_GUIDE}", reach_line(&reach))))),
        DESCRIBE_EFFECT_TOOL => Some(describe_effect(input)),
        RENDER_MIX_TOOL => Some(render_mix(context, input, &|dir| match section_arg(input) {
            Ok(section) => ask(context, ProjectAction::Snapshot { dir: dir.to_path_buf(), section }),
            Err(why) => ToolResult::error(why),
        })),
        RENDER_BANDS_TOOL => Some(render_bands(context, input)),
        _ => None,
    };
    match local {
        Some(outcome) => result_of(outcome),
        None => match action() {
            Ok(action) => {
                let result = ask(context, action);
                if !result.is_error {
                    let answer = result.content.first().and_then(|block| block["text"].as_str()).and_then(|text| serde_json::from_str::<Value>(text).ok());
                    if name == INSTRUMENT_PARAMS_TOOL && input["source"].as_bool() == Some(true) {
                        if let Some(answer) = answer {
                            return ToolResult::ok(with_instrument_source(answer, &crate::app_paths::app_paths().instrument_dirs()).to_string());
                        }
                        return result;
                    }
                    if answer.is_some_and(|answer| context.host().record_change(context.client(), name, input, &answer)) {
                        context.changed();
                    }
                }
                result
            }
            Err(why) => ToolResult::error(why),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_channel_is_named_by_track_or_bus_from_one() {
        assert_eq!(target_arg(&json!({ "track": 3 })), Ok(MixTarget::Track(2)));
        assert_eq!(target_arg(&json!({ "bus": 1 })), Ok(MixTarget::Bus(0)));
        assert!(target_arg(&json!({ "track": 0 })).is_err());
        assert!(target_arg(&json!({ "track": 1, "bus": 1 })).is_err());
        assert!(target_arg(&json!({})).is_err());
        assert_eq!(slot_arg(&json!({ "slot": 1 })), Ok(0));
        assert!(slot_arg(&json!({ "slot": 0 })).is_err());
    }

    #[test]
    fn the_section_defaults_to_whatever_the_project_has() {
        assert_eq!(section_arg(&json!({})), Ok(RenderSection::Auto));
        assert_eq!(section_arg(&json!({ "section": "scene" })), Ok(RenderSection::Scene { bars: DEFAULT_SCENE_BARS }));
        assert_eq!(section_arg(&json!({ "bars": 4 })), Ok(RenderSection::Scene { bars: 4.0 }));
        assert_eq!(
            section_arg(&json!({ "from_beat": 16, "to_beat": 48 })),
            Ok(RenderSection::Arrangement { from_beat: Some(16.0), to_beat: Some(48.0) })
        );
        assert_eq!(
            section_arg(&json!({ "section": "arrangement" })),
            Ok(RenderSection::Arrangement { from_beat: None, to_beat: None })
        );
        assert!(section_arg(&json!({ "section": "chorus" })).is_err());
    }

    #[test]
    fn describe_effect_lists_the_built_ins_and_one_effects_parameters() {
        let all = describe_effect(&json!({})).unwrap();
        let names: Vec<&str> = all["effects"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert!(names.contains(&"EQ8") && names.contains(&"Filter"));
        let eq = describe_effect(&json!({ "name": "EQ8" })).unwrap();
        let params = eq["params"].as_array().unwrap();
        let kind = params.iter().find(|param| param["name"] == "b1 type").unwrap();
        assert_eq!(kind["options"], json!(["lowshelf", "bell", "highshelf"]));
        assert!(kind["value"].is_string(), "a choice reads as its label: {kind}");
        let freq = params.iter().find(|param| param["name"] == "b1 freq").unwrap();
        assert_eq!(freq["value"], 80.0);
        assert!(freq["min"].as_f64().unwrap() < freq["max"].as_f64().unwrap());
        assert!(describe_effect(&json!({ "name": "Nope" })).unwrap_err().contains("EQ8"));
        // The compiled built-ins are offered too, and describe themselves by source.
        assert!(names.contains(&"ES Compressor"));
        let es = describe_effect(&json!({ "name": "es compressor" })).unwrap();
        assert!(es["dsp"].as_str().unwrap().contains("glue-ratio"));
        // A retired built-in is neither listed nor described.
        assert!(!names.contains(&"Glue Compressor") && !names.contains(&"444 Compressor"));
        assert!(describe_effect(&json!({ "name": "Glue Compressor" })).is_err());
    }

    #[test]
    fn a_custom_effect_describes_itself_by_its_source() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("my-comp");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("dsp.lisp"), "(param ratio @min 0 @max 2 @default 1)\n; 0 = 2:1, 1 = 4:1, 2 = 10:1\n").unwrap();
        let roots = vec![root.path().to_path_buf()];
        let described = custom_effect_source("my-comp", &roots).unwrap();
        assert_eq!(described["custom"], true);
        assert!(described["dsp"].as_str().unwrap().contains("1 = 4:1"));
        assert!(described.get("readme").is_none());
        std::fs::write(folder.join("README.md"), "A bus compressor.").unwrap();
        assert_eq!(custom_effect_source("my-comp", &roots).unwrap()["readme"], "A bus compressor.");
        let nested = root.path().join("Analog").join("tape-sat");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("dsp.lisp"), "(param drive @min 0 @max 1 @default 0.5)\n").unwrap();
        assert!(custom_effect_source("Analog/tape-sat", &roots).is_some());
        assert!(custom_effect_source("tape-sat", &roots).is_some());
        // A name is a folder path in the effects roots and nothing else.
        assert_eq!(custom_effect_source("nope", &roots), None);
        assert_eq!(custom_effect_source("../my-comp", &roots), None);
        assert_eq!(custom_effect_source("", &roots), None);
    }

    #[test]
    fn an_instruments_source_is_found_by_its_id() {
        let root = tempfile::tempdir().unwrap();
        let kick = root.path().join("Drums").join("808 Kick");
        std::fs::create_dir_all(&kick).unwrap();
        std::fs::write(kick.join("dsp.lisp"), "(param tune @min -12 @max 12)").unwrap();
        let roots = vec![root.path().to_path_buf()];
        assert_eq!(instrument_folder("factory:Drums/808 Kick@1", &roots), Some(kick.clone()));
        // An id that is only the name is found by looking for the folder.
        assert_eq!(instrument_folder("user:808 Kick", &roots), Some(kick.clone()));
        assert_eq!(instrument_folder("user:nope", &roots), None);
        assert_eq!(instrument_folder("user:../Drums/808 Kick", &roots), None);

        let with = with_instrument_source(json!({ "instrument": "factory:Drums/808 Kick@1", "params": [] }), &roots);
        assert!(with["dsp"].as_str().unwrap().contains("tune"));
        assert!(with.get("readme").is_none());
        let without = with_instrument_source(json!({ "instrument": "user:nope" }), &roots);
        assert!(without["source"].as_str().unwrap().starts_with("not found"));
    }

    #[test]
    fn stems_become_track_rows_with_each_ones_share_of_a_region() {
        let stem = |kind: &str, index: u64, name: &str, sub_db: f64, peak: f64| {
            json!({
                "kind": kind, "index": index, "name": name,
                "report": {
                    "integrated_lufs": -20.0, "sample_peak_dbfs": peak,
                    "groups": [{ "name": "sub", "db": sub_db, "side_pct": 0.0 }, { "name": "bass", "db": -30.0, "side_pct": 2.0 }],
                    "bands": [{ "hz": 20.0, "db": -40.0, "side_pct": 0.0 }],
                }
            })
        };
        let stems = json!({ "stems": [
            stem("track", 0, "Kick", -20.0, -3.0),
            stem("track", 1, "Bass", -10.0, -6.0),
            stem("track", 2, "Empty", -120.0, -120.0),
            stem("bus", 0, "Drums", -20.0, -3.0),
        ]});
        let (tracks, buses, silent) = stem_rows(&stems, &[2]);
        assert_eq!(tracks.len(), 2);
        // 10 dB apart: the bass holds ten elevenths of the sub.
        assert_eq!(tracks[0]["regions"]["sub"]["share_pct"], 9.1);
        assert_eq!(tracks[1]["regions"]["sub"]["share_pct"], 90.9);
        assert_eq!(tracks[1]["track"], 2);
        assert!(tracks[0].get("bands").is_none() && tracks[1].get("bands").is_some());
        assert_eq!(buses.len(), 1);
        assert!(buses[0]["regions"]["sub"].get("share_pct").is_none(), "a bus repeats its tracks");
        assert_eq!(silent, vec!["3 Empty"]);
    }

    #[test]
    fn dynamics_are_addressed_like_the_effects_they_came_from() {
        let stems = json!({ "dynamics": [
            { "kind": "bus", "index": 3, "slot": 1, "effect": "Compressor", "reduction": { "active_pct": 40.0, "typical_db": 2.5, "max_db": 6.0 } },
        ]});
        let rows = dynamics_rows(&stems);
        assert_eq!(rows[0]["bus"], 4);
        assert_eq!(rows[0]["slot"], 2);
        assert_eq!(rows[0]["reduction"]["max_db"], 6.0);
        assert!(rows[0].get("kind").is_none() && rows[0].get("index").is_none());
        assert!(dynamics_rows(&json!({})).is_empty());
    }

    /// A caller with its own host, counting the redraws it is asked for.
    struct Caller {
        host: live::LiveHost,
        cancel: std::sync::atomic::AtomicBool,
        changed: std::sync::atomic::AtomicUsize,
    }

    impl LiveContext for Caller {
        fn host(&self) -> &live::LiveHost {
            &self.host
        }
        fn cancel(&self) -> &std::sync::atomic::AtomicBool {
            &self.cancel
        }
        fn renders_dir(&self) -> PathBuf {
            std::env::temp_dir()
        }
        fn changed(&self) {
            self.changed.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn a_call_reads_its_reach_from_the_host_and_records_its_change_there() {
        let caller = std::sync::Arc::new(Caller {
            host: live::LiveHost::new(),
            cancel: std::sync::atomic::AtomicBool::new(false),
            changed: std::sync::atomic::AtomicUsize::new(0),
        });
        assert_eq!(*lock(&caller.host.reach), DEFAULT_REACH);
        let input = json!({ "track": 4, "db": -9.7 });

        *lock(&caller.host.reach) = "suggest".to_string();
        let refusal = call(&*caller, SET_VOLUME_TOOL, &input);
        assert!(refusal.is_error && refusal.text().contains("suggest only"), "{}", refusal.text());
        assert!(caller.host.take_requests().is_empty(), "a refused call is not queued");

        *lock(&caller.host.reach) = "mix".to_string();
        let app = {
            let caller = std::sync::Arc::clone(&caller);
            std::thread::spawn(move || loop {
                if let Some(request) = caller.host.take_requests().pop() {
                    assert!(matches!(request.action, LiveAction::Project(ProjectAction::SetVolume { .. })));
                    assert!(!request.abandoned());
                    request.reply(Ok(json!({ "on": "track 4 (Latent Kick)", "volume_db": -9.7, "was": -15.7 }).to_string()));
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            })
        };
        let result = call(&*caller, SET_VOLUME_TOOL, &input);
        app.join().unwrap();
        assert!(!result.is_error, "{}", result.text());
        assert_eq!(lock(&caller.host.mix_changes).list().len(), 1);
        assert_eq!(caller.changed.load(Ordering::Relaxed), 1, "the caller redraws its list of changes");
    }

    #[test]
    fn a_tool_is_refused_when_the_user_has_not_allowed_its_reach() {
        for tool in [RENDER_MIX_TOOL, LIST_MIXER_TOOL, EFFECT_PARAMS_TOOL, RENDER_BANDS_TOOL, MIX_GUIDE_TOOL] {
            assert_eq!(refused(tool, "suggest"), None, "{tool} only reads");
        }
        for tool in MIX_EDIT_TOOLS {
            assert!(refused(tool, "suggest").unwrap().contains("suggest only"));
            assert_eq!(refused(tool, "mix"), None);
            assert_eq!(refused(tool, "sound"), None);
        }
        assert!(refused(TRANSPOSE_TOOL, "suggest").is_some());
        assert!(refused(TRANSPOSE_TOOL, "mix").unwrap().contains("Mix and sound"));
        assert!(refused(SET_INSTRUMENT_PARAMS_TOOL, "mix").is_some());
        assert_eq!(refused(SET_INSTRUMENT_PARAMS_TOOL, "sound"), None);
        assert_eq!(refused(INSTRUMENT_PARAMS_TOOL, "suggest"), None, "reading an instrument changes nothing");
        // Cables are a sound change; patterns and new tracks are parts.
        assert!(refused(PATCH_CABLE_TOOL, "mix").is_some());
        assert_eq!(refused(PATCH_CABLE_TOOL, "sound"), None);
        for tool in [WRITE_PATTERN_TOOL, ADD_MODULATOR_TRACK_TOOL] {
            assert!(refused(tool, "sound").unwrap().contains("parts"), "{tool}");
            assert_eq!(refused(tool, "parts"), None);
        }
        assert_eq!(refused(TRANSPOSE_TOOL, "sound"), None);
        assert!(REACHES.contains(&DEFAULT_REACH));
        // Every tool that changes the project is covered by one of the two lists.
        for tool in TOOLS {
            let reads = [MODULATION_GUIDE_TOOL, MIX_GUIDE_TOOL, RENDER_MIX_TOOL, RENDER_BANDS_TOOL, LIST_MIXER_TOOL, EFFECT_PARAMS_TOOL, DESCRIBE_EFFECT_TOOL, INSTRUMENT_PARAMS_TOOL, MODULATION_MAP_TOOL, READ_PATTERN_TOOL];
            assert!(reads.contains(&tool) || refused(tool, "suggest").is_some(), "{tool} is neither a read nor gated");
        }
    }

    #[test]
    fn the_modulation_guide_names_the_tools_it_tells_the_agent_to_use() {
        for tool in [MODULATION_MAP_TOOL, INSTRUMENT_PARAMS_TOOL, SET_INSTRUMENT_PARAMS_TOOL, READ_PATTERN_TOOL, WRITE_PATTERN_TOOL, ADD_MODULATOR_TRACK_TOOL, PATCH_CABLE_TOOL, RENDER_MIX_TOOL] {
            assert!(MODULATION_GUIDE.contains(tool), "{tool}");
        }
    }

    #[test]
    fn the_guide_names_the_tools_it_tells_the_agent_to_use() {
        for tool in [RENDER_MIX_TOOL, RENDER_BANDS_TOOL, LIST_MIXER_TOOL, EFFECT_PARAMS_TOOL, DESCRIBE_EFFECT_TOOL, ADD_EFFECT_TOOL, COPY_TO_ALL_SCENES_TOOL, "analyze_audio", "compare_audio"] {
            assert!(MIX_GUIDE.contains(tool), "{tool}");
        }
    }
}
