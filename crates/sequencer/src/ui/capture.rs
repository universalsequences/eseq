// The capture render entry point is macOS-only (Metal PNG path); these
// imports only feed its body.
#[cfg(target_os = "macos")]
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, AtomicUsize};
#[cfg(target_os = "macos")]
use std::sync::{Arc, Mutex};
#[cfg(target_os = "macos")]
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
#[cfg(target_os = "macos")]
use eseqlisp::frame::build_render_frame;
use eseqlisp::parser::{Expr, ExprKind, Expression, Parser, SpannedASTParser};

use super::*;

const DEFAULT_CAPTURE_WIDTH: u32 = 2000;
const DEFAULT_CAPTURE_HEIGHT: u32 = 600;
const DEFAULT_CAPTURE_BUFFER: &str = "*fx*";
const DEFAULT_CAPTURE_OUTPUT: &str = "/tmp/metal-seq-capture.png";

#[derive(Debug, Clone)]
pub(crate) struct CaptureArgs {
    script: PathBuf,
    project: Option<PathBuf>,
    buffer: String,
    track: usize,
    width: u32,
    height: u32,
    out: PathBuf,
    key: Option<String>,
    padding: u32,
    list_keys: bool,
    hide_status: bool,
    scroll_frames: usize,
    scroll_x: f32,
    scroll_y: f32,
    all_panels: bool,
    /// Timed edit replay: each frame calls the script's `(capture-edit i)`
    /// (a document write, as a widget's on-change makes) then builds and
    /// renders the frame; reports per-frame timings.
    edit_frames: usize,
    /// `--noui`: load the bare `-noui` root (`ui/noui.lisp`) instead of the
    /// DAW, so a `metal_seq noui` view file renders as it does there.
    noui: bool,
    /// `--type TEXT` and `--keys "DOWN*3 RET"`, in argument order:
    /// keystrokes sent to the editor after the script settles, before the
    /// frame (palette and minibuffer states can only be reached by typing).
    keystrokes: Vec<KeyEvent>,
    /// `--compile-patch PATH`: compile the visible patcher editing PATH the
    /// way the live preview does, and publish its cable shapes and failed
    /// node (docs/patcher-tensor-cables-spec.md §4) before the frame.
    compile_patch: Option<PathBuf>,
    /// `--window-chrome ROWS,COLS`: pretend a native titlebar band of ROWS
    /// cells whose window buttons take COLS cells, as the macOS window does.
    window_chrome: Option<(f32, f32)>,
}

/// `--synthetic-audio`: scopes and spectrograms draw a made-up signal
/// (`eseqlisp::ui::capture::publish_synthetic_live_audio`) instead of the
/// silence a capture, having no audio device, would show.
static SYNTHETIC_AUDIO: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl CaptureArgs {
    pub(crate) fn parse_env() -> Result<Option<Self>, String> {
        let mut args = std::env::args().skip(1);
        let Some(command) = args.next() else {
            return Ok(None);
        };
        if command != "capture" {
            return Ok(None);
        }

        let cwd = std::env::current_dir()
            .map_err(|error| format!("failed to read the current directory: {error}"))?;
        let mut script = None;
        let mut project = None;
        let mut buffer = DEFAULT_CAPTURE_BUFFER.to_string();
        let mut track = 0usize;
        let mut width = DEFAULT_CAPTURE_WIDTH;
        let mut height = DEFAULT_CAPTURE_HEIGHT;
        let mut out = PathBuf::from(DEFAULT_CAPTURE_OUTPUT);
        let mut key = None;
        let mut padding = 0;
        let mut list_keys = false;
        let mut hide_status = false;
        let mut scroll_frames = 0;
        let mut scroll_x = 0.0;
        let mut scroll_y = 0.0;
        let mut all_panels = false;
        let mut edit_frames = 0;
        let mut noui = false;
        let mut keystrokes = Vec::new();
        let mut compile_patch = None;
        let mut window_chrome = None;

        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--script" => script = Some(PathBuf::from(next_arg(&mut args, "--script")?)),
                "--project" => project = Some(absolute_path(&cwd, PathBuf::from(next_arg(&mut args, "--project")?))),
                "--buffer" => buffer = normalize_buffer_name(&next_arg(&mut args, "--buffer")?),
                "--track" => track = parse_usize_arg(&mut args, "--track")?,
                "--width" => width = parse_dimension_arg(&mut args, "--width")?,
                "--height" => height = parse_dimension_arg(&mut args, "--height")?,
                "--out" => out = PathBuf::from(next_arg(&mut args, "--out")?),
                "--key" => key = Some(next_arg(&mut args, "--key")?),
                "--padding" => padding = next_arg(&mut args, "--padding")?.parse::<u32>()
                    .map_err(|_| "--padding expects a non-negative pixel count".to_string())?,
                "--list-keys" => list_keys = true,
                "--hide-status" => hide_status = true,
                "--scroll-frames" => scroll_frames = parse_usize_arg(&mut args, "--scroll-frames")?,
                "--scroll-x" | "--scroll-y" => {
                    let value = next_arg(&mut args, &arg)?.parse::<f32>()
                        .map_err(|_| format!("{arg} expects a finite non-negative cell offset"))?;
                    if !value.is_finite() || value < 0.0 {
                        return Err(format!("{arg} expects a finite non-negative cell offset"));
                    }
                    if arg == "--scroll-x" { scroll_x = value; } else { scroll_y = value; }
                }
                "--all-panels" => all_panels = true,
                "--synthetic-audio" => SYNTHETIC_AUDIO.store(true, std::sync::atomic::Ordering::Relaxed),
                "--edit-frames" => edit_frames = parse_usize_arg(&mut args, "--edit-frames")?,
                "--noui" => noui = true,
                "--type" => keystrokes.extend(
                    next_arg(&mut args, "--type")?
                        .chars()
                        .map(|ch| KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE)),
                ),
                "--keys" => keystrokes.extend(parse_capture_keys(&next_arg(&mut args, "--keys")?)?),
                "--window-chrome" => {
                    let value = next_arg(&mut args, "--window-chrome")?;
                    let parsed = value
                        .split_once(',')
                        .and_then(|(rows, cols)| Some((rows.trim().parse::<f32>().ok()?, cols.trim().parse::<f32>().ok()?)))
                        .filter(|(rows, cols)| rows.is_finite() && cols.is_finite() && *rows >= 0.0 && *cols >= 0.0);
                    window_chrome = Some(parsed.ok_or_else(|| {
                        "--window-chrome expects ROWS,COLS in cells, e.g. 2.2,5.5".to_string()
                    })?);
                }
                "--compile-patch" => compile_patch =
                    Some(absolute_path(&cwd, PathBuf::from(next_arg(&mut args, "--compile-patch")?))),
                "-h" | "--help" => return Err(Self::usage()),
                other => {
                    return Err(format!(
                        "unknown capture argument {other}\n{}",
                        Self::usage()
                    ));
                }
            }
        }

        let script = script.ok_or_else(Self::usage)?;
        if padding != 0 && key.is_none() {
            return Err("--padding requires --key".to_string());
        }
        let script = absolute_path(&cwd, script);
        let out = absolute_path(&cwd, out);
        Ok(Some(Self {
            script,
            project,
            buffer,
            track,
            width,
            height,
            out,
            key,
            padding,
            list_keys,
            hide_status,
            scroll_frames,
            scroll_x,
            scroll_y,
            all_panels,
            edit_frames,
            noui,
            keystrokes,
            compile_patch,
            window_chrome,
        }))
    }

    fn usage() -> String {
        "usage: metal_seq capture --script PATH [--project SAVED_PROJECT_JSON] [--buffer '*fx*'] [--track N] [--width PX] [--height PX] [--key KEY] [--padding PX] [--list-keys] [--hide-status] [--out PATH] [--scroll-frames N --scroll-x CELLS --scroll-y CELLS] [--all-panels] [--synthetic-audio] [--edit-frames N] [--noui] [--type TEXT] [--keys 'DOWN*3 RET'] [--compile-patch PATCH_PATH] [--window-chrome ROWS,COLS]"
            .to_string()
    }
}

/// `--keys`: space-separated key spellings as bindings write them
/// (`DOWN`, `RET`, `S-s-p`, `PageDown`, `SPC`), each with an optional `*N`
/// repeat (`DOWN*12`).
fn parse_capture_keys(spec: &str) -> Result<Vec<KeyEvent>, String> {
    let mut keys = Vec::new();
    for token in spec.split_whitespace() {
        let (name, repeat) = match token.rsplit_once('*') {
            Some((name, count)) if !name.is_empty() => {
                (name, count.parse::<usize>().map_err(|_| format!("--keys: bad repeat in {token}"))?)
            }
            _ => (token, 1),
        };
        let key = eseqlisp::editor::parse_key_str(name).ok_or_else(|| format!("--keys: unknown key {name}"))?;
        keys.extend(std::iter::repeat_n(key, repeat));
    }
    Ok(keys)
}

fn next_arg(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("{flag} requires a value"))
}

fn parse_usize_arg(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<usize, String> {
    let value = next_arg(args, flag)?;
    value
        .parse::<usize>()
        .map_err(|_| format!("{flag} expects a non-negative integer, got {value:?}"))
}

fn parse_dimension_arg(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<u32, String> {
    let value = next_arg(args, flag)?;
    let parsed = value
        .parse::<u32>()
        .map_err(|_| format!("{flag} expects a positive integer, got {value:?}"))?;
    if parsed == 0 {
        return Err(format!("{flag} expects a positive integer"));
    }
    Ok(parsed)
}

fn normalize_buffer_name(name: &str) -> String {
    let name = name.trim();
    if name.starts_with('*') && name.ends_with('*') {
        name.to_string()
    } else {
        format!("*{name}*")
    }
}

fn absolute_path(cwd: &Path, path: PathBuf) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        cwd.join(path)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CaptureTrackKind {
    Empty,
    Sampler,
    Instrument(String),
    Modulator,
    LayerRack,
    /// An audio track; its `:samples` become regions laid end to end from
    /// beat 0 (docs/audio-tracks-spec.md §7).
    Audio,
}

#[derive(Debug, Clone, PartialEq)]
struct CaptureTrackSpec {
    kind: CaptureTrackKind,
    display_name: Option<String>,
    solo: bool,
    num_steps: Option<usize>,
    /// `:loop-start`: the pattern's loop start (clip-edit-target §5.2).
    loop_start: Option<usize>,
    /// `:loop-end`: the pattern's loop end, inside its length.
    loop_end: Option<usize>,
    /// `(step, transpose)` pairs authored via `:steps (0 (4 12) 8 ...)`;
    /// applied to the live pattern and persisted into the scene's pattern
    /// pool so pool-derived read surfaces (song lane previews) see them.
    steps: Vec<(usize, f32)>,
    step_params: Vec<(usize, StepParam, f32)>,
    instrument_locks: Vec<(usize, String, f32)>,
    samples: Vec<String>,
    /// `:recording BEATS` on an audio track: show it mid-take, that many
    /// beats in, after its samples.
    recording: Option<usize>,
    instruments: Vec<String>,
    sequencers: Vec<String>,
    midi_fx: Vec<String>,
    audio_fx: Vec<String>,
    rack_slot_audio_fx: Vec<String>,
    /// Open the Filter Table response editor on this track's Filter Table
    /// slot after effects install (eseq-dtx.8 visual review).
    filter_table_editor: bool,
    /// `:scale "Just Major"`: the track's fit-to-scale scale by name.
    scale: Option<usize>,
    /// `:scale-offsets ((2 -14) (4 20))`: `(degree cents)` detunes.
    scale_offsets: Vec<(usize, f32)>,
}

#[derive(Debug, Clone, PartialEq)]
struct CaptureProjectSpec {
    groups: Vec<Vec<usize>>,
    /// `(drum-rack TRACK...)`: a drum rack whose pads are these tracks, on
    /// consecutive pad notes from C1 (the rack's home note).
    drum_racks: Vec<Vec<usize>>,
    tracks: Vec<CaptureTrackSpec>,
    rack_slot_macros: Vec<(usize, sequencer::sequencer::RackMacroId, sequencer::sequencer::RackMacroMapping)>,
    /// Source track, destination track, zero-based external modulation input.
    mod_routes: Vec<(usize, usize, usize)>,
    /// How many scenes the project should have. The headless capture project
    /// starts with one; `(scenes N)` clones the first N-1 more so a fixture
    /// can define a song that actually CHANGES scene.
    scenes: usize,
}

pub(crate) struct ParsedCaptureScript {
    project: CaptureProjectSpec,
    executable_source: String,
}

fn parse_capture_script(path: &Path) -> Result<ParsedCaptureScript, String> {
    let source = std::fs::read_to_string(path)
        .map_err(|error| format!("failed to read capture script {}: {error}", path.display()))?;
    let mut parsed = parse_capture_source(&source)
        .map_err(|error| format!("invalid capture script {}: {error}", path.display()))?;
    let cwd = std::env::current_dir()
        .map_err(|error| format!("failed to resolve capture working directory: {error}"))?;
    let script_dir = path.parent().unwrap_or_else(|| Path::new("."));
    for track in &mut parsed.project.tracks {
        for sample in &mut track.samples {
            let sample_path = Path::new(sample);
            *sample = absolute_path(&cwd, script_dir.join(sample_path))
                .to_string_lossy()
                .into_owned();
        }
    }
    Ok(parsed)
}

pub(crate) fn parse_capture_source(source: &str) -> Result<ParsedCaptureScript, String> {
    let tokens = Parser::new(source.to_string())
        .parse_spanned()
        .map_err(|error| format!("tokenization failed: {error:?}"))?;
    let expressions = SpannedASTParser::new(tokens)
        .parse()
        .map_err(|error| format!("parse failed: {error:?}"))?;

    let project_forms = expressions
        .iter()
        .filter(|expression| expression_head(expression) == Some("capture-project"))
        .collect::<Vec<_>>();
    let project_form = match project_forms.as_slice() {
        [] => return Err("missing top-level (capture-project ...) form".to_string()),
        [form] => *form,
        _ => {
            return Err(
                "capture scripts must contain exactly one capture-project form".to_string(),
            );
        }
    };
    let project = parse_capture_project(&project_form.to_legacy())?;

    let span = &project_form.origin.primary_span;
    let hidden = source
        .get(span.start_byte..span.end_byte)
        .ok_or_else(|| "capture-project source span is invalid".to_string())?
        .chars()
        .map(|ch| if ch == '\n' { '\n' } else { ' ' })
        .collect::<String>();
    let executable_source = format!(
        "{}{}{}",
        &source[..span.start_byte],
        hidden,
        &source[span.end_byte..]
    );
    Ok(ParsedCaptureScript {
        project,
        executable_source,
    })
}

fn expression_head(expression: &Expr) -> Option<&str> {
    let ExprKind::List(items) = &expression.kind else {
        return None;
    };
    let first = items.first()?;
    match &first.kind {
        ExprKind::Symbol(name) => Some(name.as_str()),
        _ => None,
    }
}

fn parse_capture_project(expression: &Expression) -> Result<CaptureProjectSpec, String> {
    let Expression::List(items) = expression else {
        return Err("capture-project must be a list".to_string());
    };
    let mut tracks = Vec::new();
    let mut groups = Vec::new();
    let mut drum_racks = Vec::new();
    let mut rack_slot_macros = Vec::new();
    let mut mod_routes = Vec::new();
    let mut scenes = 1usize;
    for (index, expression) in items.iter().skip(1).enumerate() {
        if expression_name(expression_head_item(expression)) == Some("group") {
            let Expression::List(items) = expression else { unreachable!() };
            let members = items.iter().skip(1).map(|item| match item {
                Expression::Number(value) if value.is_finite() && *value >= 0.0 && value.fract() == 0.0 => Some(*value as usize),
                _ => None,
            })
                .collect::<Option<Vec<_>>>().ok_or("(group TRACK...) expects zero-based track indices")?;
            if members.len() < 2 { return Err("a capture group needs at least two tracks".into()); }
            groups.push(members);
            continue;
        }

        if expression_name(expression_head_item(expression)) == Some("drum-rack") {
            let Expression::List(items) = expression else { unreachable!() };
            let members = items.iter().skip(1).map(|item| match item {
                Expression::Number(value) if value.is_finite() && *value >= 0.0 && value.fract() == 0.0 => Some(*value as usize),
                _ => None,
            })
                .collect::<Option<Vec<_>>>().ok_or("(drum-rack TRACK...) expects zero-based track indices")?;
            if members.is_empty() { return Err("a capture drum rack needs at least one track".into()); }
            drum_racks.push(members);
            continue;
        }
        if expression_name(expression_head_item(expression)) == Some("rack-slot-macro") {
            use sequencer::sequencer::{RackMacroCurve, RackMacroId, RackMacroMapping, RackMacroTarget, RackSlotParam};
            let Expression::List(items) = expression else { unreachable!() };
            let error = "(rack-slot-macro TRACK MACRO SLOT PARAM MIN MAX) expects zero-based indices, a slot parameter name, and a finite range";
            if items.len() != 7 {
                return Err(error.to_string());
            }
            let mut indices = [0; 3];
            for (index, item) in items.iter().skip(1).take(3).enumerate() {
                let Expression::Number(value) = item else { return Err(error.to_string()) };
                if !value.is_finite() || *value < 0.0 || value.fract() != 0.0
                    || *value >= usize::MAX as f64 {
                    return Err(error.to_string());
                }
                indices[index] = *value as usize;
            }
            let id = RackMacroId::from_index(indices[1]).ok_or_else(|| error.to_string())?;
            let param = expression_name(items.get(4)).and_then(RackSlotParam::from_name)
                .ok_or_else(|| error.to_string())?;
            let range_min = expression_f32(&items[5]).filter(|value| value.is_finite())
                .ok_or_else(|| error.to_string())?;
            let range_max = expression_f32(&items[6]).filter(|value| value.is_finite())
                .ok_or_else(|| error.to_string())?;
            rack_slot_macros.push((indices[0], id, RackMacroMapping {
                target: RackMacroTarget::SlotParam { slot: indices[2], param: param.name().to_string() },
                range_min,
                range_max,
                curve: RackMacroCurve::Linear,
            }));
            continue;
        }
        if expression_name(expression_head_item(expression)) == Some("mod-route") {
            let Expression::List(items) = expression else { unreachable!() };
            let error = "(mod-route SOURCE TRACK INPUT) expects three non-negative integers";
            if items.len() != 4 {
                return Err(error.to_string());
            }
            let mut indices = [0; 3];
            for (index, item) in items.iter().skip(1).enumerate() {
                let Expression::Number(value) = item else { return Err(error.to_string()) };
                if !value.is_finite() || *value < 0.0 || value.fract() != 0.0
                    || *value >= usize::MAX as f64 {
                    return Err(error.to_string());
                }
                indices[index] = *value as usize;
            }
            mod_routes.push((indices[0], indices[1], indices[2]));
            continue;
        }
        if expression_name(expression_head_item(expression)) == Some("scenes") {
            let Expression::List(items) = expression else {
                unreachable!("head matched, so this is a list");
            };
            scenes = items
                .get(1)
                .and_then(expression_usize)
                .filter(|count| *count >= 1)
                .ok_or_else(|| "(scenes N) expects a positive integer".to_string())?;
            continue;
        }
        tracks.push(
            parse_capture_track(expression)
                .map_err(|error| format!("capture-project track {}: {error}", index + 1))?,
        );
    }
    for &(source, dest, input) in &mod_routes {
        if source >= tracks.len() || dest >= tracks.len() || source == dest
            || input >= sequencer::sequencer::EXT_MOD_INPUT_COUNT {
            return Err(format!("invalid modulation route {source} -> {dest} input {input}"));
        }
    }
    for (track, _, mapping) in &rack_slot_macros {
        let sequencer::sequencer::RackMacroTarget::SlotParam { slot, .. } = mapping.target else { unreachable!() };
        if !tracks.get(*track).is_some_and(|track| {
            track.kind == CaptureTrackKind::LayerRack && slot < track.samples.len()
        }) {
            return Err(format!("rack-slot-macro requires a populated layer at track {track} slot {slot}"));
        }
    }
    let mut grouped = std::collections::HashSet::new();
    for track in groups.iter().chain(drum_racks.iter()).flatten() {
        if *track >= tracks.len() || !grouped.insert(*track) {
            return Err("capture groups require distinct existing track indices".into());
        }
    }
    Ok(CaptureProjectSpec { tracks, groups, drum_racks, rack_slot_macros, mod_routes, scenes })
}

/// The head item of a list expression, for dispatching `capture-project`
/// entries that are not tracks.
fn expression_head_item(expression: &Expression) -> Option<&Expression> {
    match expression {
        Expression::List(items) => items.first(),
        _ => None,
    }
}

fn parse_capture_track(expression: &Expression) -> Result<CaptureTrackSpec, String> {
    let Expression::List(items) = expression else {
        return Err(
            "expected (track :sampler), (track :instrument \"name\"), or another track form"
                .to_string(),
        );
    };
    if expression_name(items.first()) != Some("track") {
        return Err("project entries must begin with track".to_string());
    }
    let kind_name =
        expression_name(items.get(1)).ok_or_else(|| "track is missing its kind".to_string())?;
    let mut cursor = 2;
    let kind = match kind_name {
        "empty" => CaptureTrackKind::Empty,
        "sampler" => CaptureTrackKind::Sampler,
        "instrument" => {
            let name = expression_string(items.get(cursor))
                .ok_or_else(|| "instrument tracks require a saved instrument name".to_string())?;
            cursor += 1;
            CaptureTrackKind::Instrument(name.to_string())
        }
        "modulator" => CaptureTrackKind::Modulator,
        "layer-rack" => CaptureTrackKind::LayerRack,
        "audio" => CaptureTrackKind::Audio,
        other => return Err(format!("unsupported track kind {other:?}")),
    };

    let mut display_name = None;
    let mut solo = false;
    let mut num_steps = None;
    let mut loop_start = None;
    let mut loop_end = None;
    let mut steps = Vec::new();
    let mut step_params = Vec::new();
    let mut instrument_locks = Vec::new();
    let mut samples = Vec::new();
    let mut recording = None;
    let mut instruments = Vec::new();
    let mut sequencers = Vec::new();
    let mut midi_fx = Vec::new();
    let mut audio_fx = Vec::new();
    let mut rack_slot_audio_fx = Vec::new();
    let mut filter_table_editor = false;
    let mut scale = None;
    let mut scale_offsets = Vec::new();
    while cursor < items.len() {
        let option = expression_name(items.get(cursor))
            .ok_or_else(|| format!("expected a track option at item {}", cursor + 1))?;
        let value = items
            .get(cursor + 1)
            .ok_or_else(|| format!("track option :{option} requires a value"))?;
        match option {
            "name" => {
                display_name = Some(
                    expression_string(Some(value))
                        .ok_or_else(|| ":name expects a string".to_string())?
                        .to_string(),
                );
            }
            "solo" => {
                solo = expression_bool(value)
                    .ok_or_else(|| ":solo expects true or false".to_string())?;
            }
            "num-steps" => {
                let steps = expression_usize(value)
                    .ok_or_else(|| ":num-steps expects a positive integer".to_string())?;
                if !(1..=MAX_STEPS).contains(&steps) {
                    return Err(format!(
                        ":num-steps must be between 1 and {MAX_STEPS}, got {steps}"
                    ));
                }
                num_steps = Some(steps);
            }
            "loop-start" => {
                let start = expression_usize(value)
                    .ok_or_else(|| ":loop-start expects a step index".to_string())?;
                if start >= MAX_STEPS {
                    return Err(format!(":loop-start must be below {MAX_STEPS}, got {start}"));
                }
                loop_start = Some(start);
            }
            "loop-end" => {
                let end = expression_usize(value)
                    .ok_or_else(|| ":loop-end expects a step count".to_string())?;
                if !(1..=MAX_STEPS).contains(&end) {
                    return Err(format!(":loop-end must be between 1 and {MAX_STEPS}, got {end}"));
                }
                loop_end = Some(end);
            }
            "steps" => steps = parse_capture_steps(value)?,
            "step-params" => {
                step_params = parse_capture_param_values(value, ":step-params")?.into_iter()
                    .map(|(step, name, value)| {
                        let param = StepParam::ALL.into_iter().find(|param|
                            param.label().to_lowercase().replace(' ', "-") == name)
                            .ok_or_else(|| format!("unknown step parameter {name:?}"))?;
                        if !(param.min()..=param.max()).contains(&value) {
                            return Err(format!("step parameter {name:?} value {value} is out of range"));
                        }
                        Ok((step, param, value))
                    }).collect::<Result<_, String>>()?;
            }
            "instrument-locks" => instrument_locks = parse_capture_param_values(value, ":instrument-locks")?,
            "samples" => samples = expression_string_list(value, ":samples")?,
            "recording" => {
                recording =
                    Some(expression_usize(value).ok_or_else(|| ":recording expects a number of beats".to_string())?);
            }
            "instruments" => instruments = expression_string_list(value, ":instruments")?,
            "midi-fx" => midi_fx = expression_string_list(value, ":midi-fx")?,
            "audio-fx" => audio_fx = expression_string_list(value, ":audio-fx")?,
            "rack-slot-audio-fx" => {
                rack_slot_audio_fx = expression_string_list(value, ":rack-slot-audio-fx")?
            }
            "sequencers" => sequencers = expression_string_list(value, ":sequencers")?,
            "filter-table-editor" => {
                filter_table_editor = expression_bool(value)
                    .ok_or_else(|| ":filter-table-editor expects true or false".to_string())?;
            }
            "scale" => {
                let name = expression_string(Some(value))
                    .ok_or_else(|| ":scale expects a scale name".to_string())?;
                scale = Some(
                    sequencer::scale::SCALES
                        .iter()
                        .position(|scale| scale.name.eq_ignore_ascii_case(name))
                        .ok_or_else(|| format!("unknown scale {name:?}"))?,
                );
            }
            "scale-offsets" => {
                scale_offsets = parse_capture_steps(value)
                    .map_err(|_| ":scale-offsets expects (degree cents) pairs".to_string())?;
                if let Some((degree, _)) = scale_offsets
                    .iter()
                    .find(|(degree, _)| *degree >= sequencer::scale::MAX_SCALE_DEGREES)
                {
                    return Err(format!(":scale-offsets degree {degree} is out of range"));
                }
            }
            other => return Err(format!("unsupported track option :{other}")),
        }
        cursor += 2;
    }

    if !samples.is_empty() && !matches!(kind, CaptureTrackKind::LayerRack | CaptureTrackKind::Audio) {
        return Err(":samples is only supported for :layer-rack and :audio tracks".to_string());
    }
    if !instruments.is_empty() && kind != CaptureTrackKind::LayerRack {
        return Err(":instruments is only supported for :layer-rack tracks".to_string());
    }
    if !instrument_locks.is_empty() && !matches!(kind, CaptureTrackKind::Instrument(_)) {
        return Err(":instrument-locks requires an :instrument track".to_string());
    }

    Ok(CaptureTrackSpec {
        kind,
        display_name,
        solo,
        num_steps,
        loop_start,
        loop_end,
        steps,
        step_params,
        instrument_locks,
        samples,
        recording,
        instruments,
        sequencers,
        midi_fx,
        audio_fx,
        rack_slot_audio_fx,
        filter_table_editor,
        scale,
        scale_offsets,
    })
}

fn expression_step_index(expression: &Expression) -> Option<usize> {
    match expression {
        Expression::Number(value)
            if value.is_finite() && *value >= 0.0 && value.fract() == 0.0 =>
        {
            let step = usize::try_from(*value as u64).ok()?;
            (step < MAX_STEPS).then_some(step)
        }
        _ => None,
    }
}

fn expression_f32(expression: &Expression) -> Option<f32> {
    match expression {
        Expression::Number(value) if value.is_finite() && (*value as f32).is_finite() => Some(*value as f32),
        _ => None,
    }
}

/// Authored values use parameter names, never unstable descriptor indices.
fn parse_capture_param_values(value: &Expression, option: &str) -> Result<Vec<(usize, String, f32)>, String> {
    let items = match value {
        Expression::List(items) | Expression::QuoteList(items) => items,
        _ => return Err(format!("{option} expects ((step parameter value) ...)")),
    };
    items.iter().map(|item| {
        if let Expression::List(parts) | Expression::QuoteList(parts) = item {
            if let [step, name, value] = parts.as_slice() {
                if let (Some(step), Some(name), Some(value)) = (
                    expression_step_index(step), expression_name(Some(name)), expression_f32(value),
                ) {
                    return Ok((step, name.to_string(), value));
                }
            }
        }
        Err(format!("{option} expects a valid (step parameter finite-value) entry"))
    }).collect()
}

/// `:steps` entries are either a bare step index or a `(step transpose)` pair.
fn parse_capture_steps(value: &Expression) -> Result<Vec<(usize, f32)>, String> {
    let items = match value {
        Expression::List(items) | Expression::QuoteList(items) => items,
        _ => {
            return Err(
                ":steps expects a list of step indices or (step transpose) pairs".to_string()
            );
        }
    };
    items
        .iter()
        .map(|item| {
            if let Some(step) = expression_step_index(item) {
                return Ok((step, 0.0));
            }
            if let Expression::List(pair) | Expression::QuoteList(pair) = item {
                if let [step, transpose] = pair.as_slice() {
                    if let (Some(step), Some(transpose)) =
                        (expression_step_index(step), expression_f32(transpose))
                    {
                        return Ok((step, transpose));
                    }
                }
            }
            Err(":steps entries must be a step index or a (step transpose) pair".to_string())
        })
        .collect()
}

fn expression_name(expression: Option<&Expression>) -> Option<&str> {
    match expression? {
        Expression::Symbol(value) | Expression::Keyword(value) | Expression::String(value) => {
            Some(value.trim_start_matches(':'))
        }
        _ => None,
    }
}

fn expression_string(expression: Option<&Expression>) -> Option<&str> {
    match expression? {
        Expression::String(value) | Expression::Symbol(value) => Some(value),
        _ => None,
    }
}

fn expression_usize(expression: &Expression) -> Option<usize> {
    match expression {
        Expression::Number(value) if value.is_finite() && *value >= 1.0 && value.fract() == 0.0 => {
            usize::try_from(*value as u64).ok()
        }
        _ => None,
    }
}

fn expression_bool(expression: &Expression) -> Option<bool> {
    match expression_name(Some(expression))? {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn expression_string_list(expression: &Expression, option: &str) -> Result<Vec<String>, String> {
    let items = match expression {
        Expression::List(items) | Expression::QuoteList(items) => items,
        _ => return Err(format!("{option} expects a list of names")),
    };
    items
        .iter()
        .map(|item| {
            expression_string(Some(item))
                .map(str::to_string)
                .ok_or_else(|| format!("{option} expects only string or symbol names"))
        })
        .collect()
}

fn apply_capture_project(app: &mut app::App, project: &CaptureProjectSpec) -> Result<(), String> {
    for (spec_index, spec) in project.tracks.iter().enumerate() {
        let track = match &spec.kind {
            CaptureTrackKind::Empty => app.graph_controller().add_empty_track(),
            CaptureTrackKind::Sampler => app.graph_controller().add_blank_sampler_track(),
            CaptureTrackKind::Instrument(name) => app.add_saved_instrument_track_sync(name),
            CaptureTrackKind::Modulator => app.graph_controller().add_modulator_track(),
            CaptureTrackKind::LayerRack => app.graph_controller().add_empty_layer_rack_track(),
            CaptureTrackKind::Audio => {
                // Captures never write into the user's audio store.
                app.set_audio_store_dir(std::env::temp_dir().join("eseq-capture-audio"));
                app.add_audio_track()
            }
        }
        .map_err(|error| format!("failed to create track {}: {error}", spec_index + 1))?;
        if spec.kind == CaptureTrackKind::Audio && !spec.samples.is_empty() {
            let paths: Vec<std::path::PathBuf> = spec.samples.iter().map(std::path::PathBuf::from).collect();
            app.audio_regions_drop(track, 0.0, &paths)
                .map_err(|error| format!("failed to drop samples on audio track {}: {error}", track + 1))?;
            app.sync_audio_track_playback();
        }
        if let (CaptureTrackKind::Audio, Some(beats)) = (&spec.kind, spec.recording) {
            let start = app.state.with_committed_arrangement(|arrangement| {
                arrangement
                    .and_then(|arrangement| arrangement.audio_lane(track).last().map(|region| region.end_beat.ceil()))
                    .unwrap_or(0.0)
            });
            app.stage_audio_take(track, start, beats as f64)
                .map_err(|error| format!("failed to stage a take on audio track {}: {error}", track + 1))?;
        }

        if let Some(name) = &spec.display_name {
            app.tracks[track] = name.clone();
        }
        app.state.pattern.track_params[track].set_solo(spec.solo);
        if let Some(num_steps) = spec.num_steps {
            app.state.pattern.track_params[track].set_num_steps(num_steps);
        }
        if let Some(loop_start) = spec.loop_start {
            app.state.pattern.track_params[track].set_loop_start(loop_start);
        }
        if let Some(loop_end) = spec.loop_end {
            app.state.pattern.track_params[track].set_loop_end(loop_end);
        }
        if let Some(scale_idx) = spec.scale {
            let params = &app.state.pattern.track_params[track];
            let mut tuning = params.tuning().for_scale(scale_idx);
            for &(degree, cents) in &spec.scale_offsets {
                tuning.offsets[degree] = cents;
            }
            params.set_fts_scale(scale_idx);
            params.set_tuning(tuning);
        }
        for &(step, transpose) in &spec.steps {
            app.state.pattern.patterns[track].set_step_active(step, true);
            app.state.pattern.step_data[track].set(step, StepParam::Transpose, transpose);
        }
        for sample in spec.samples.iter().filter(|_| spec.kind != CaptureTrackKind::Audio) {
            let result = match spec.kind {
                CaptureTrackKind::LayerRack => app
                    .graph_controller()
                    .add_sampler_slot_to_rack(track, Path::new(sample)),
                _ => unreachable!("sample-bearing capture track kind was validated"),
            };
            result.map_err(|error| {
                format!(
                    "failed to add sample {sample:?} to rack track {}: {error}",
                    track + 1
                )
            })?;
        }
        for instrument in &spec.instruments {
            app.add_saved_instrument_slot_to_rack_sync(track, instrument)
                .map_err(|error| format!("failed to add instrument {instrument:?} to rack: {error}"))?;
        }
        for effect in &spec.midi_fx {
            app.add_midi_fx_to_track_sync(track, effect)
                .map_err(|error| {
                    format!(
                        "failed to add MIDI FX {effect:?} to track {}: {error}",
                        track + 1
                    )
                })?;
        }
        for effect in &spec.audio_fx {
            let result = if sequencer::effects::is_builtin_effect(effect) {
                app.add_builtin_effect_sync(track, effect)
            } else {
                app.add_saved_effect_sync(track, effect)
            };
            result.map_err(|error| {
                format!(
                    "failed to add audio FX {effect:?} to track {}: {error}",
                    track + 1
                )
            })?;
        }
        for effect in &spec.rack_slot_audio_fx {
            if spec.kind != CaptureTrackKind::LayerRack || spec.samples.is_empty() {
                return Err(format!(
                    "track {} needs a populated layer rack for :rack-slot-audio-fx",
                    spec_index + 1
                ));
            }
            app.add_builtin_rack_slot_effect_sync(track, 0, effect)
                .map_err(|error| {
                    format!(
                        "failed to add rack-slot Audio FX {effect:?} to track {}: {error}",
                        track + 1
                    )
                })?;
        }
        for seq_name in &spec.sequencers {
            app.add_dgen_sequencer_device_sync(track, seq_name)
                .map_err(|error| {
                    format!(
                        "failed to add sequencer device {seq_name:?} to track {}: {error}",
                        track + 1
                    )
                })?;
        }
        if spec.filter_table_editor {
            use sequencer::effects::filter_table_editor::{
                EditOp, EditorTarget, ParametricKind,
            };
            let slot = app
                .graph
                .effect_descriptors
                .get(track)
                .and_then(|descs| {
                    descs
                        .iter()
                        .position(|desc| desc.name == sequencer::effects::filter_table::NAME)
                })
                .ok_or_else(|| {
                    format!(
                        ":filter-table-editor on track {} needs \"Filter Table\" in :audio-fx",
                        track + 1
                    )
                })?;
            app.open_filter_table_editor(EditorTarget::Track { track, slot })
                .map_err(|error| format!("failed to open Filter Table editor: {error}"))?;
            // A visible session for review: one parametric node (renders as
            // the draggable band) over a gently tilted table, on frame 12.
            app.filter_table_editor_apply_op(
                EditOp::Tilt {
                    frame_start: 0,
                    frame_end: 63,
                    db_per_octave: -3.0,
                },
                false,
            )
            .map_err(|error| format!("failed to seed Filter Table editor op: {error}"))?;
            app.filter_table_editor_apply_op(
                EditOp::Parametric {
                    frame_start: 0,
                    frame_end: 63,
                    node: ParametricKind::Peak.default_node(),
                },
                false,
            )
            .map_err(|error| format!("failed to seed Filter Table editor node: {error}"))?;
            app.filter_table_editor_select_frame(12)
                .map_err(|error| format!("failed to select Filter Table editor frame: {error}"))?;
        }
    }
    for (track, id, mapping) in &project.rack_slot_macros {
        app.map_rack_macro(*track, *id, mapping.clone())
            .map_err(|error| format!("failed to map rack slot macro on track {track}: {error}"))?;
    }

    for (track, spec) in project.tracks.iter().enumerate() {
        for &(step, param, value) in &spec.step_params {
            app::try_apply_command(app, app::AppCommand::SetStepParam { track, step, param, value })
                .map_err(|error| format!("capture step parameter: {error:?}"))?;
        }
        for (step, name, value) in &spec.instrument_locks {
            let descriptor = app.graph.instrument_descriptors.get(track)
                .ok_or_else(|| format!("track {track} has no instrument descriptor"))?;
            let param_idx = descriptor.params.iter().position(|param| &param.name == name)
                .ok_or_else(|| format!("track {track} has no instrument parameter {name:?}"))?;
            let param = &descriptor.params[param_idx];
            if *value < param.min || *value > param.max {
                return Err(format!("instrument parameter {name:?} value {value} is out of range"));
            }
            app::try_apply_command(app, app::AppCommand::SetInstrumentPlock {
                track, step: *step, param_idx, value: *value,
            }).map_err(|error| format!("capture instrument lock: {error:?}"))?;
        }
    }

    for members in &project.groups {
        app.group_tracks_recorded(members.clone())?;
    }
    for members in &project.drum_racks {
        let (group_id, _) = app.create_drum_rack_recorded(None)?;
        for (pad, track) in members.iter().enumerate() {
            app.assign_rack_pad_track_recorded(
                group_id,
                sequencer::sequencer::DRUM_RACK_FIRST_PAD_NOTE + pad as i32,
                *track,
            )?;
        }
    }

    // :steps write the live pattern; persist them into the scene's pattern
    // pool through the production scene-launch path (capture current
    // snapshot, save, relaunch the same scene) so pool-derived read surfaces
    // (song lane previews) observe them.
    if project.tracks.iter().any(|spec|
        !spec.steps.is_empty() || !spec.step_params.is_empty() || !spec.instrument_locks.is_empty()) {
        let scene = app.state.current_scene_index();
        app.state
            .launch_scene(
                scene,
                app.tracks.len(),
                &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates,
                &app.tracks,
                &app.graph.track_instrument_types,
            )
            .ok_or_else(|| {
                format!("failed to persist :steps into scene {} pattern pool", scene + 1)
            })?;
    }
    // Extra scenes, cloned from the first exactly as the "clone-pattern" host
    // command does, so every scene has a full cell set for every track.
    for _ in 1..project.scenes {
        app.state.clone_pattern(
            app.tracks.len(),
            &app.graph.track_buffer_ids,
            &app.graph.track_sample_rates,
            &app.tracks,
            &app.graph.track_instrument_types,
        );
    }
    if project.scenes > 1 {
        app.state.launch_scene(
            0,
            app.tracks.len(),
            &app.graph.track_buffer_ids,
            &app.graph.track_sample_rates,
            &app.tracks,
            &app.graph.track_instrument_types,
        );
    }
    for &(source, dest, input) in &project.mod_routes {
        app.graph_controller().set_mod_route_to_destination(
            source, 0, sequencer::sequencer::ModDestination::Track(dest), input,
        ).map_err(|error| format!("capture modulation route {source} -> {dest}: {error}"))?;
    }
    Ok(())
}

struct HeadlessGraphGuard {
    graph: *mut sequencer::audiograph::LiveGraph,
}

impl Drop for HeadlessGraphGuard {
    fn drop(&mut self) {
        unsafe {
            sequencer::audiograph::clear_os_workgroup();
            sequencer::audiograph::engine_stop_workers();
            sequencer::audiograph::destroy_live_graph(self.graph);
        }
    }
}

/// `enter-edit-instrument` / `enter-edit-effect` in a capture: the patch
/// editor opened on the saved instrument or effect `name`, as the event loop's
/// handler presents it (the patcher buffer on the real source, the patch
/// layout, the toolbar's title / mode / release and the macro sidebar). A
/// capture has no edit session behind it: nothing previews, compiles or
/// saves, so the editor shows the saved patch untouched.
fn open_capture_editor_session(
    editor: &mut Editor,
    app: &app::App,
    command: &str,
    payload: &Value,
) -> Result<(), String> {
    let name = crate::host_commands::payload_name(payload)
    .ok_or_else(|| format!("capture setup {command}: payload has no :name: {payload:?}"))?;
    let instrument = command == "enter-edit-instrument";
    let path = if instrument {
        sequencer::lisp_host::instrument_source_path(&name)
            .map_err(|error| format!("capture setup {command}: {error}"))?
    } else {
        sequencer::lisp_host::effect_source_path(&name)
    };
    let source = std::fs::read_to_string(&path)
        .map_err(|error| format!("capture setup {command}: cannot read '{}': {error}", path.display()))?;
    let intent = if instrument {
        eseqlisp::widget_render::patcher::PatcherIntent::Instrument
    } else {
        eseqlisp::widget_render::patcher::PatcherIntent::Effect
    };
    let surface = editor_surface_for_existing(&path, &source, intent);
    let buffer = match (surface, instrument) {
        (EditorSurface::Patch, true) => format!("*instrument-patcher:{name}*"),
        (EditorSurface::Patch, false) => format!("*effect-patcher:{name}*"),
        (EditorSurface::Code, true) => instrument_code_buffer_name(&name),
        (EditorSurface::Code, false) => effect_code_buffer_name(&name),
    };
    editor.remove_buffer_by_name(&buffer);
    match surface {
        EditorSurface::Patch => {
            editor.create_scratch_buffer(&buffer, "", BufferMode::ESeqLisp);
            let patcher_source = if instrument {
                instrument_patcher_buffer_source(&buffer, &path)
            } else {
                effect_patcher_buffer_source(&buffer, &path)
            };
            editor
                .runtime_mut()
                .eval_str(&patcher_source)
                .map_err(|error| format!("capture setup {command}: patch editor: {error:?}"))?;
            if instrument {
                reset_instrument_patcher_state(&path);
            } else {
                reset_effect_patcher_state(&path);
            }
        }
        EditorSurface::Code => {
            editor.create_scratch_buffer(&buffer, &source, BufferMode::DGenLisp);
        }
    }
    editor
        .runtime_mut()
        .eval_str(&show_instrument_patcher_layout_source(&buffer))
        .map_err(|error| format!("capture setup {command}: patch layout: {error:?}"))?;
    editor.refresh_runtime_side_effects();
    let run_mode = if instrument {
        Some(
            sequencer::lisp_host::load_instrument_run_mode(&name)
                .map_err(|error| format!("capture setup {command}: run mode: {error}"))?,
        )
    } else {
        None
    };
    let mode = if instrument { "edit-instrument" } else { "edit-effect" };
    {
        let rt = editor.runtime_mut();
        present_editor_open(rt, mode, &buffer, run_mode, surface);
        present_editor_save_access(rt, &path);
        if instrument {
            present_editor_saved(rt, &display_instrument_name(&name), crate::host_commands::editor_release_of(&name), false);
            present_editor_releases(rt, crate::host_commands::instrument_release_listing(app, &name));
        } else {
            present_editor_saved(rt, &name, 0, false);
        }
    }
    super::reactive_tick::present_editor_macro_sidebar(editor, Some(&source), Some(&path));
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    Ok(())
}

fn apply_capture_macro_host_commands(
    editor: &mut Editor,
    app: &mut app::App,
    state: &SequencerState,
    current_track: usize,
) -> Result<bool, String> {
    apply_capture_host_commands(editor, app, state, current_track).map(|(applied, _)| applied)
}

/// [`apply_capture_macro_host_commands`], also returning the commands it has
/// no headless handler for.
fn apply_capture_host_commands(
    editor: &mut Editor,
    app: &mut app::App,
    state: &SequencerState,
    current_track: usize,
) -> Result<(bool, Vec<String>), String> {
    let mut dropped: Vec<String> = Vec::new();
    let mut applied = false;
    let mut explorer_state = crate::explorer::ExplorerSessionState::default();
    let mut explorer_dirty = false;
    for command in editor.drain_host_commands() {
        let HostCommand::Custom { name, payload } = command else {
            continue;
        };
        if crate::host_commands::apply_explorer_role_command(
            &name,
            &payload,
            &mut explorer_state,
        ) {
            explorer_dirty = true;
            applied = true;
            continue;
        }
        // An instrument param edit on the capture track, so a fixture can
        // show a panel in a state other than its defaults (a mode, a shape).
        if name == "set-instrument-param" {
            let number = |key: &str| match &payload {
                Value::Map(map) => map.get(key).and_then(|cell| match &*cell.borrow() {
                    Value::Number(n) => Some(*n),
                    _ => None,
                }),
                _ => None,
            };
            let (Some(param_idx), Some(value)) = (number("param-idx"), number("value")) else {
                return Err(format!("capture setup emitted invalid {name} payload: {payload:?}"));
            };
            let param_idx = param_idx as usize;
            let desc = app
                .graph
                .instrument_descriptors
                .get(current_track)
                .and_then(|desc| desc.params.get(param_idx))
                .cloned()
                .ok_or_else(|| format!("capture setup {name}: track has no instrument param {param_idx}"))?;
            let value = desc.clamp(desc.user_input_to_stored(value as f32));
            app::try_apply_command(
                app,
                app::AppCommand::SetInstrumentParam { track: current_track, param_idx, value },
            )
            .map_err(|error| format!("capture setup {name} failed: {error:?}"))?;
            applied = true;
            continue;
        }
        // The patch editor on a saved instrument or effect, so a fixture can
        // show the editor as a session presents it (see
        // `open_capture_editor_session`).
        if matches!(name.as_str(), "enter-edit-instrument" | "enter-edit-effect") {
            open_capture_editor_session(editor, app, &name, &payload)?;
            applied = true;
            continue;
        }
        if matches!(name.as_str(), "add-bus" | "set-bus-output") {
            crate::host_commands::apply_bus_routing_command(&name, &payload, app)?;
            applied = true;
            continue;
        }
        // Song/arrangement editing primitives (def-song lowers to
        // arrangement-replace) so arrangement fixtures can commit a song
        // during capture setup.
        // Audio-region edits, so a fixture can show a trimmed, pitched or
        // looping region (docs/audio-tracks-spec.md).
        if let Some(result) = crate::host_commands::apply_audio_track_command(&name, &payload, app) {
            result.map_err(|error| format!("capture setup {name} failed: {error}"))?;
            applied = true;
            continue;
        }
        // Session audio clips (and their decodes), for the Clip View.
        if let Some(result) = crate::host_commands::audio_clips::apply_capture_command(&name, &payload, app) {
            result.map_err(|error| format!("capture setup {name} failed: {error}"))?;
            applied = true;
            continue;
        }
        if let Some(result) = crate::host_commands::apply_song_edit_command(&name, &payload, app) {
            result.map_err(|error| format!("capture setup {name} failed: {error}"))?;
            applied = true;
            continue;
        }
        // Bar transpose (Cirklon bar XPOSE), so a fixture can show the page
        // row's transpose pickers carrying real pattern values.
        if name == "set-bar-transpose" {
            let Value::Map(ref map) = payload else {
                return Err("capture setup set-bar-transpose payload must be a map".to_string());
            };
            let number = |field: &str| {
                map.get(field).and_then(|cell| match &*cell.borrow() {
                    Value::Number(value) => Some(*value),
                    _ => None,
                })
            };
            let (Some(track), Some(bar), Some(value)) =
                (number("track"), number("bar"), number("value"))
            else {
                return Err("capture setup set-bar-transpose is missing a field".to_string());
            };
            app::edit::apply_bar_transpose_edit(app, track as usize, bar as usize, value as f32)
                .map_err(|error| format!("capture setup set-bar-transpose failed: {error:?}"))?;
            applied = true;
            continue;
        }
        // Instance lifecycle (instance-kinds spec §5), so a fixture that
        // imports a kind's module can show its instances (Packages tab rows,
        // badges) and render their views: the same path as the live host
        // command (records, view buffers, tabs, `:on-create`). A failure is
        // the setup's failure.
        if name.starts_with("instance-") {
            if name != "instance-open" {
                let created_before = crate::host_commands::instances::instance_ids(app);
                crate::host_commands::instances::apply_instance_command(&name, &payload, app)
                    .map_err(|error| format!("capture setup {name} failed: {error}"))?;
                crate::host_commands::instances::after_instance_command(
                    &name, &created_before, app, editor,
                );
                applied = true;
            } else {
                crate::host_commands::instances::apply_on_editor(&name, payload, app, editor);
            }
            continue;
        }
        if crate::host_commands::voice_pool::COMMANDS.contains(&name.as_str()) {
            crate::host_commands::voice_pool::apply_voice_pool_command(&name, &payload, app)
                .map_err(|error| format!("capture setup {name} failed: {error}"))?;
            applied = true;
            continue;
        }
        // The rack kinds' setters (`set-pad`, `set-rack-clip`, `set-groove`,
        // `set-pool-groove`), so a fixture lays a rack out and tags pads as
        // the views do (`(set! p.note …)`, `(set! p.role …)`).
        if let Some(result) = crate::host_commands::rack_kinds::apply_command(&name, &payload, app) {
            result.map_err(|error| format!("capture setup {name} failed: {error}"))?;
            applied = true;
            continue;
        }
        // Rack grooves (extract / pick / amounts), so a fixture can show the
        // drum rack panel's Groove section with a real extracted groove.
        if let Some(result) = crate::host_commands::apply_rack_groove_command(&name, &payload, app) {
            result.map_err(|error| format!("capture setup {name} failed: {error}"))?;
            applied = true;
            continue;
        }
        // The arrangement kinds' selection setters (song.bound-clip, the
        // region), so a fixture can drive the arrangement view's gestures.
        if let Some(result) =
            crate::host_commands::apply_capture_selection_command(&name, &payload, app)
        {
            result.map_err(|error| format!("capture setup {name} failed: {error}"))?;
            applied = true;
            continue;
        }
        // A graph node's process setters (`edit-process` by id), so a fixture
        // can cable a node patch it just built.
        if let Some(result) =
            crate::host_commands::apply_capture_process_command(&name, &payload, app)
        {
            result.map_err(|error| format!("capture setup {name} failed: {error}"))?;
            applied = true;
            continue;
        }
        // Mixer edits (track mute, solo, volume; bus mute) and step toggles,
        // so `(set! t.muted true)`, `(set! s.active true)` or a click on a
        // mute button or a step lands as in the live loop.
        let history_edit = match name.as_str() {
            "toggle-step" => {
                Some(crate::history_commands::apply_toggle_step_host_command(app, &payload).map(|_| ()))
            }
            "slice3-history-action" => {
                Some(crate::history_commands::apply_slice3_history_host_command(app, &payload).map(|_| ()))
            }
            "bus-mixer-history-action" => {
                Some(crate::history_commands::apply_bus_mixer_history_host_command(app, &payload).map(|_| ()))
            }
            _ => None,
        };
        if let Some(result) = history_edit {
            result.map_err(|error| format!("capture setup {name} failed: {error}"))?;
            applied = true;
            continue;
        }
        // Kit and cell edits through the live handlers' own model halves, so
        // a fixture can show a clip-bearing kit, a kit switched off in the
        // playing scene's bank, and a track the current scene gives no cell
        // (the mixer's dimmed clip stop).
        let kit_or_cell_edit = match name.as_str() {
            "clear-scene-cell" => Some(
                crate::host_commands::clear_scene_cell_command(app, payload.clone()).map(|_| ()),
            ),
            _ => crate::host_commands::apply_kit_command(&name, &payload, app),
        };
        if let Some(result) = kit_or_cell_edit {
            result.map_err(|error| format!("capture setup {name} failed: {error}"))?;
            applied = true;
            continue;
        }
        // Sound-palette open/close so fixtures can capture the palette modal.
        if let Some(result) =
            crate::host_commands::apply_sound_palette_view_command(&name, &payload, app)
        {
            result.map_err(|error| format!("capture setup {name} failed: {error}"))?;
            applied = true;
            continue;
        }
        match handle_macro_host_command(&name, &payload, app, state, current_track) {
            MacroHostCommandOutcome::Applied => applied = true,
            MacroHostCommandOutcome::Ignored => {
                return Err(format!(
                    "capture setup emitted invalid {name} payload: {payload:?}"
                ));
            }
            MacroHostCommandOutcome::NotMacro => {
                if !dropped.contains(&name) {
                    dropped.push(name);
                }
            }
        }
    }
    if explorer_dirty {
        crate::explorer::sync_roles_to_view(editor, &explorer_state);
    }
    Ok((applied, dropped))
}

/// Optional standalone delta-glyph gallery feed. Entries sharing an
/// instrument form a cohort; the first entry is its reference. Thin source
/// metadata degrades exactly as the spec requires: linear taper, one group.
fn publish_capture_sound_glyphs(editor: &mut Editor) -> Result<(), String> {
    use eseqlisp::vm::Value;
    use sequencer::delta_glyph::{
        DeltaGlyphCohort, IdentityBranch, ParamGroup, ParamKind, ParamSchema, ParamTaper,
    };

    let Ok(Some(Value::List(entries))) = editor.runtime_mut().eval_str("capture-sound-glyphs") else {
        return Ok(());
    };
    let get_string = |map: &std::collections::HashMap<String, std::rc::Rc<std::cell::RefCell<Value>>>, key: &str| {
        map.get(key).and_then(|value| match &*value.borrow() {
            Value::String(value) => Some(value.clone()),
            _ => None,
        })
    };
    struct Captured {
        key: String,
        instrument: String,
        schema: Vec<ParamSchema>,
        values: Vec<f32>,
        identity: Vec<IdentityBranch>,
    }
    let mut captured = Vec::new();
    for entry in &entries {
        let entry = entry.borrow();
        let Value::Map(map) = &*entry else { return Err("capture-sound-glyphs expects dict entries".to_string()) };
        let key = get_string(map, "key").ok_or("capture-sound-glyphs entry missing :key")?;
        let instrument = get_string(map, "instrument").ok_or("capture-sound-glyphs entry missing :instrument")?;
        let source = sequencer::lisp_host::load_instrument_source(&instrument)
            .map_err(|error| format!("capture-sound-glyphs: load {instrument}: {error}"))?;
        let specs = sequencer::sound_glyph::param_specs(&source);
        let mut schema = specs.iter().enumerate().map(|(order, (name, spec))| {
            let lower = name.to_ascii_lowercase();
            let group = if lower.contains("osc") || lower.contains("wave") || lower.contains("pitch") {
                ParamGroup::Osc
            } else if lower.contains("filter") || lower.contains("cutoff") || lower.contains("reson") {
                ParamGroup::Filter
            } else if lower.contains("env") || lower.contains("attack") || lower.contains("decay") || lower.contains("release") {
                ParamGroup::Env
            } else if lower.contains("mod") || lower.contains("lfo") {
                ParamGroup::Mod
            } else if lower.contains("delay") || lower.contains("reverb") || lower.contains("fx") {
                ParamGroup::Fx
            } else if lower.contains("level") || lower.contains("gain") || lower.contains("pan") || lower.contains("mix") {
                ParamGroup::Mix
            } else {
                ParamGroup::Other("other".to_string())
            };
            ParamSchema {
            id: name.clone(), kind: ParamKind::Continuous, range: (spec.min, spec.max),
            taper: ParamTaper::Linear, group,
            order, link: None, visible: true, audio: true, default: spec.default, weight: 1.0,
        }}).collect::<Vec<_>>();
        schema.sort_by(|a, b| a.id.cmp(&b.id));
        let mut values = schema.iter().map(|param| param.default).collect::<Vec<_>>();
        if let Some(params) = map.get("params") {
            if let Value::Map(params) = &*params.borrow() {
                for (name, value) in params {
                    if let (Some(index), Value::Number(number)) = (
                        schema.iter().position(|param| &param.id == name), &*value.borrow()
                    ) { values[index] = *number as f32; }
                }
            }
        }
        // Identity tier (spec §5.1a): an all-identical fixture cohort still
        // renders the instrument's AST silhouette instead of a void.
        let identity = sequencer::sound_glyph::identity_branches(
            &sequencer::sound_glyph::extract_skeleton(&source).skeleton,
        );
        captured.push(Captured { key, instrument, schema, values, identity });
    }
    for item in &captured {
        let cohort = captured.iter().filter(|other| other.instrument == item.instrument)
            .map(|other| other.values.clone()).collect::<Vec<_>>();
        let reference = cohort.first().cloned().unwrap_or_default();
        let delta =
            DeltaGlyphCohort::new_with_identity(&item.schema, &cohort, &reference, &item.identity)
                .build(&item.values, item.values == reference);
        eseqlisp::sound_glyph_data::publish_sound_glyph_frame(item.key.clone(), eseqlisp::sound_glyph_data::SoundGlyphFrame {
            revision: 1, cols: delta.cols, rows: delta.rows,
            substrate: delta.substrate,
            pieces: delta.pieces.into_iter().map(|piece| eseqlisp::sound_glyph_data::SoundGlyphPiece {
                slot: piece.slot, piece: piece.piece, hue: piece.hue,
                magnitude: piece.magnitude, mirror: piece.mirror, negative: piece.negative,
            }).collect(),
            anchor: delta.anchor,
            incompatible: false,
        });
    }
    Ok(())
}

/// Optional `(def capture-click-widgets (list "dropdown"))` in a capture
/// script: after the first layout, synthesize a left click on the center of
/// the first widget of each named type. This lets fixtures capture state that
/// only opens through input, such as a dropdown's menu overlay. Returns true
/// if any click was dispatched (the frame must then be rebuilt).
/// A left click (press and release) at cell `(col, row)` of a
/// `columns`x`rows` layout, through the editor's own mouse path.
fn click_cell(editor: &mut Editor, columns: usize, rows: usize, (col, row): (f32, f32)) {
    for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
        let event = MouseEvent {
            kind,
            column: col.floor() as u16,
            row: row.floor() as u16,
            modifiers: KeyModifiers::NONE,
        };
        editor.handle_mouse_precise(event, 0, 0, columns as u16, rows as u16, col, row);
    }
}

fn apply_capture_click_widgets(
    editor: &mut Editor,
    columns: usize,
    rows: usize,
) -> Result<bool, String> {
    fn find_widget_of_type<'a>(
        node: &'a eseqlisp::layout::LayoutNode,
        widget_type: &str,
    ) -> Option<&'a eseqlisp::layout::LayoutNode> {
        if node.widget_type == widget_type {
            return Some(node);
        }
        node.children
            .iter()
            .find_map(|child| find_widget_of_type(child, widget_type))
    }

    let Ok(Some(eseqlisp::vm::Value::List(entries))) =
        editor.runtime_mut().eval_str("capture-click-widgets")
    else {
        return Ok(false);
    };
    let names = entries
        .iter()
        .map(|entry| match &*entry.borrow() {
            eseqlisp::vm::Value::String(name) => Ok(name.clone()),
            other => Err(format!(
                "capture-click-widgets expects widget-type strings, got {other:?}"
            )),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if names.is_empty() {
        return Ok(false);
    }
    for name in names {
        let layout = editor
            .widget_layout()
            .ok_or("capture-click-widgets requires a widget layout")?;
        let node = find_widget_of_type(&layout, &name)
            .ok_or_else(|| format!("capture-click-widgets: no {name:?} widget in the layout"))?;
        let col = node.rect.col + node.rect.width * 0.5;
        let row = node.rect.row + node.rect.height * 0.5;
        click_cell(editor, columns, rows, (col, row));
        editor.refresh_runtime_side_effects();
    }
    Ok(true)
}

/// Offscreen PNG capture renders through the Metal backend's
/// `render_frame_to_png`; the wgpu backend has no offscreen frame path yet.
#[cfg(not(target_os = "macos"))]
pub(crate) fn run(_args: CaptureArgs) -> Result<(), Box<dyn std::error::Error>> {
    Err("metal_seq capture rendering is macOS-only for now (needs the Metal PNG path)".into())
}
/// A headless app: engine, project, UI runtime and editor booted the way
/// `metal_seq capture` boots them, kept alive so a caller can evaluate Lisp,
/// apply the host commands it queues and render frames repeatedly (the
/// `metal_seq mcp` agent tools).
#[cfg(target_os = "macos")]
pub(crate) struct HeadlessSession {
    pub(crate) editor: Editor,
    app: app::App,
    track: usize,
    sample_browser: Rc<RefCell<DebouncedSampleBrowser>>,
    menu_state: application_menu::SharedMenuState,
    sound_palette_frame: SoundPaletteFrameState,
    host_kinds: super::host_kinds::HostKinds,
    kinds_handles: super::host_kinds::KindsHandles,
    /// Made on the first `render_png` and kept: its window initialization
    /// creates the process's one event loop, so a second backend cannot.
    capture_backend: Option<AppBackend>,
    // Last: the graph outlives the app and editor that reference it.
    _graph_guard: HeadlessGraphGuard,
}

/// Push the host kinds (eseq.kinds) into the runtime, as the live loop does
/// every tick; whether the sync pushed anything.
#[cfg(target_os = "macos")]
fn sync_host_kinds(
    host_kinds: &mut super::host_kinds::HostKinds,
    editor: &mut Editor,
    app: &app::App,
    handles: &super::host_kinds::KindsHandles,
) -> bool {
    let changed = host_kinds.sync_with(app, editor.runtime_mut(), handles, &Default::default());
    if changed {
        editor.refresh_runtime_side_effects();
    }
    changed
}

#[cfg(target_os = "macos")]
impl HeadlessSession {
    /// Boot from a parsed capture script: its `(capture-project …)` (or a
    /// saved `project`) and the Lisp after it, through `capture-after-sync`.
    pub(crate) fn boot(
        script: &Path,
        parsed: &ParsedCaptureScript,
        project: Option<&Path>,
        track: usize,
        noui: bool,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let engine = engine::init_headless_engine(44_100, 2)?;
        let state = Arc::clone(&engine.state);
        let graph = engine.lg_ptr.0;
        let _graph_guard = HeadlessGraphGuard { graph };
        let master_recorder = Arc::clone(&engine.master_recorder);
        let mut app = app::App::new(
            Arc::clone(&state),
            engine.lg_ptr,
            engine.sample_rate,
            engine.buses,
            engine.master_recorder,
            engine.keyboard_tx,
        );
        if let Some(project) = &project {
            if !parsed.project.tracks.is_empty() {
                return Err("--project requires an empty (capture-project) declaration in the setup script".into());
            }
            app.queue_project_load_from_path("capture", project)?;
            while app.has_pending_project_load() { app.advance_pending_project_load()?; }
        } else {
            apply_capture_project(&mut app, &parsed.project)
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
        }
        if !app.tracks.is_empty() && track >= app.tracks.len() {
            return Err(format!(
                "capture track {} is out of range for a {}-track project",
                track,
                app.tracks.len()
            )
            .into());
        }

        let mut track_names = app.tracks.clone();
        let track_pan_ids = Arc::new(Mutex::new(
            app.graph
                .track_node_ids
                .iter()
                .map(|node| node.pan_id)
                .collect(),
        ));
        let track_collapsed = Arc::new(Mutex::new(app.track_collapsed.clone()));
        let bus_state = Arc::new(Mutex::new(app.buses.clone()));
        let bus_node_ids = Arc::new(Mutex::new(app.graph.bus_node_ids.clone()));
        let current_track = Arc::new(AtomicUsize::new(track));
        let selected_tracks = Arc::new(Mutex::new(if track < app.tracks.len() {
            HashSet::from([track])
        } else {
            HashSet::new()
        }));
        let track_groups = Arc::new(Mutex::new(app.groups.clone()));
        let selected_steps = Arc::new(Mutex::new(HashSet::new()));
        let selected_neural_neurons: sequencer::lisp_host::SharedSelectedNeuralNeurons =
            Arc::new(Mutex::new(BTreeSet::new()));
        let piano_roll_selection = Arc::new(Mutex::new(HashSet::new()));
        let piano_roll_move_state = Arc::new(Mutex::new(None));
        let recording = Arc::new(AtomicBool::new(false));
        let master_recording = Arc::new(AtomicBool::new(false));
        let record_armed = Arc::new(Mutex::new(vec![false; app.tracks.len()]));
        let armed_rack: Arc<Mutex<Option<u64>>> = Arc::new(Mutex::new(None));
        let ui_epoch = Arc::new(AtomicUsize::new(0));
        let fx_epoch = Arc::new(AtomicUsize::new(0));
        let ui_invalidations = Arc::new(UiInvalidationQueue::new());
        let active_delete_target = Arc::new(Mutex::new(None));
        let active_delete_target_version = Arc::new(AtomicUsize::new(0));
        let auto_follow_override_until = Arc::new(Mutex::new(None::<Instant>));

        let RuntimeInit {
            menu_state,
            runtime,
            accumulator_names,
            midi_fx_names: _,
            sample_browser,
            piano_roll_clipboard: _,
            process_authoring: _,
        } = init_runtime(
            &app,
            Arc::clone(&state),
            Arc::clone(&track_pan_ids),
            Arc::clone(&track_collapsed),
            Arc::clone(&bus_state),
            Arc::clone(&bus_node_ids),
            Arc::clone(&current_track),
            Arc::clone(&selected_tracks),
            track_groups,
            Arc::clone(&selected_steps),
            Arc::clone(&piano_roll_selection),
            piano_roll_move_state,
            new_shared_piano_roll_focus(),
            Arc::clone(&recording),
            Arc::clone(&master_recording),
            master_recorder,
            Arc::clone(&record_armed),
            Arc::clone(&armed_rack),
            Arc::clone(&ui_epoch),
            Arc::clone(&fx_epoch),
            Arc::clone(&ui_invalidations),
            Arc::clone(&selected_neural_neurons),
            Arc::clone(&active_delete_target),
            Arc::clone(&active_delete_target_version),
            Arc::clone(&auto_follow_override_until),
            graph,
        );
        // Host kinds (eseq.kinds) read these; the live loop syncs them every
        // tick, capture at each step below.
        let kinds_handles = super::host_kinds::KindsHandles {
            state: Arc::clone(&state),
            current_track: Arc::clone(&current_track),
            selected_steps: Arc::clone(&selected_steps),
            active_delete_target,
            active_delete_target_version,
            record_armed: Arc::clone(&record_armed),
            recording,
            master_recording,
            selected_tracks: Arc::clone(&selected_tracks),
            track_collapsed: Arc::clone(&track_collapsed),
            ui_epoch: Arc::clone(&ui_epoch),
            fx_epoch,
            ui_invalidations,
            step_print: Arc::new(Mutex::new(StepPrintState::default())),
            auto_follow_override_until,
            armed_rack,
            bus_state: Arc::clone(&bus_state),
            selected_neural_neurons,
            piano_roll_selection: Arc::clone(&piano_roll_selection),
        };
        let mut host_kinds = super::host_kinds::HostKinds::default();

        let mut editor = if noui {
            create_editor_with_root(
                runtime,
                &app,
                sequencer::paths::user_init_path(),
                UiRoot::Bare,
            )?
        } else {
            create_editor(runtime, &app)?
        };
        editor
            .runtime_mut()
            .eval_str("(def capture-after-sync () nil)")
            .map_err(|error| format!("failed to install capture hook: {error:?}"))?;
        editor
            .runtime_mut()
            .eval_source_at_path(script.to_path_buf(), &parsed.executable_source)
            .map_err(|error| format!("capture setup Lisp failed: {error:?}"))?;
        apply_capture_macro_host_commands(&mut editor, &mut app, &state, track)?;
        {
            let runtime = editor.runtime_mut();
            record_preset_listings();
            // This also publishes group topology, which hook gestures need to
            // calculate the same visible track order as the rendered UI.
            sync_track_topology_state(
                runtime,
                &app,
                &state,
                &mut track_names,
                track,
                &accumulator_names,
            );
            runtime.run_reactive_cycle();
        }
        editor.refresh_runtime_side_effects();
        sync_host_kinds(&mut host_kinds, &mut editor, &app, &kinds_handles);
        if project.is_some() {
            // Match live project-open ordering: scripts can read the loaded
            // topology and must restore their own buffers before the capture hook.
            evaluate_project_scratch_on_ui_runtime(&mut editor, &app)
                .map_err(|error| format!("capture project scripts failed: {error}"))?;
        }
        editor
            .runtime_mut()
            .eval_str("(capture-after-sync)")
            .map_err(|error| format!("capture-after-sync failed: {error:?}"))?;
        // Flush the hook's side effects now: a theme it applied must be current
        // before the palette / clip-sound colors below are published, since those
        // rows carry the theme's variant tint baked into their RGB.
        editor.refresh_runtime_side_effects();
        apply_capture_macro_host_commands(&mut editor, &mut app, &state, track)?;
        // Publish the sound-palette read surfaces so capture scripts can open the
        // palette modal via the real (seq-sound-palette-open ...) funnel.
        let mut sound_palette_frame = SoundPaletteFrameState::default();
        let _ = sync_sound_palette(&app, &mut sound_palette_frame, true, None);
        publish_capture_sound_glyphs(&mut editor)?;
        editor.runtime_mut().run_reactive_cycle();
        editor.refresh_runtime_side_effects();

        // As the live loop does each frame: an agent pane conversation the
        // hook started is presented, so the pane draws it.
        super::agent_pane::publish(&mut editor, None, &mut 0);

        // capture-after-sync may apply a theme after the initial project sync:
        // the host kinds re-push the tinted colors before rendering.
        sync_host_kinds(&mut host_kinds, &mut editor, &app, &kinds_handles);
        Ok(Self {
            editor,
            app,
            track,
            sample_browser,
            menu_state,
            sound_palette_frame,
            host_kinds,
            kinds_handles,
            capture_backend: None,
            _graph_guard,
        })
    }

    pub(crate) fn sync_host_kinds(&mut self) -> bool {
        sync_host_kinds(&mut self.host_kinds, &mut self.editor, &self.app, &self.kinds_handles)
    }

    /// Apply the host commands Lisp queued since the last drain, through the
    /// same subset capture setup supports (instances, racks, song edits, …).
    /// A command with no headless handler is named on stderr, which the
    /// agent's tools return with their result.
    pub(crate) fn apply_host_commands(&mut self) -> Result<bool, String> {
        let applied =
            apply_capture_host_commands(&mut self.editor, &mut self.app, &self.kinds_handles.state, self.track)
                .map(|(applied, dropped)| {
                    if !dropped.is_empty() {
                        eprintln!(
                            "Not applied in this headless copy (it has no handler for them): {}.",
                            dropped.join(", ")
                        );
                    }
                    applied
                });
        // The bus kinds read the shared copy, as the live loop refreshes it.
        if matches!(applied, Ok(true)) {
            *self.kinds_handles.bus_state.lock().unwrap() = self.app.buses.clone();
        }
        applied
    }

    /// What the live loop does after an evaluation: apply the host commands
    /// it queued, run the reactive cycle and push the host kinds. The queue
    /// is drained even when a command fails, so nothing leaks into the next
    /// evaluation.
    pub(crate) fn settle(&mut self) -> Result<(), String> {
        let applied = self.apply_host_commands();
        self.editor.runtime_mut().run_reactive_cycle();
        self.editor.refresh_runtime_side_effects();
        self.sync_host_kinds();
        applied.map(|_| ())
    }

    /// Views and effects that threw since the last call (see
    /// `Runtime::take_reactive_errors`).
    pub(crate) fn take_reactive_errors(&mut self) -> Vec<String> {
        self.editor.runtime_mut().take_reactive_errors()
    }

    /// The newest instance's id, if any.
    pub(crate) fn latest_instance_id(&self) -> Option<u64> {
        self.app.instances.list.last().map(|instance| instance.id)
    }

    /// Run instance `id`'s tick (the newest instance when None) for `bars`
    /// bars, headlessly, and report what it played (`agent::simulate`).
    pub(crate) fn simulate(&self, id: Option<u64>, bars: u32) -> Result<String, String> {
        let instances = &self.app.instances;
        let instance = match id {
            Some(id) => instances.get(id),
            None => instances.list.last(),
        };
        let Some(instance) = instance else {
            let known: Vec<String> = instances.list.iter().map(|i| format!("{} ({})", i.id, i.kind)).collect();
            return Err(match known.is_empty() {
                true => "no instances yet; make one with new_instance".to_string(),
                false => format!("no instance {}; instances: {}", id.unwrap_or_default(), known.join(", ")),
            });
        };
        let run = sequencer::agent::simulate::simulate_instance(
            &self.kinds_handles.state,
            &instance.kind,
            instance.id,
            instance.owner.rack(),
            bars,
        )?;
        Ok(format!("Instance {} ({}).\n{}", instance.id, instance.kind, run.report()))
    }

    /// Names of the editor's buffers.
    pub(crate) fn buffer_names(&self) -> Vec<String> {
        self.editor.buffers.iter().map(|buffer| buffer.name.clone()).collect()
    }

    /// Show `buffer` alone (or, with `all_panels`, in its tile of the full
    /// layout), as a capture draws it.
    fn isolate(&mut self, buffer: &str, hide_status: bool, all_panels: bool) -> Result<(), String> {
        let buffer_id = self
            .editor
            .buffers
            .iter()
            .find(|candidate| candidate.name == buffer)
            .map(|candidate| candidate.id)
            .ok_or_else(|| {
                format!("capture buffer {buffer:?} does not exist; buffers: {}", self.buffer_names().join(", "))
            })?;
        if all_panels {
            if !self.editor.switch_active_tile_to_buffer_named(buffer) {
                return Err(format!("capture buffer {buffer:?} is not visible in the panel layout"));
            }
        } else {
            self.editor.set_active_buffer(buffer_id);
            let isolation = if hide_status {
                format!("(set-layout (list :buf {} :hide-status true))", eseqlisp::parser::string_literal(buffer))
            } else {
                "(delete-other-windows)".to_string()
            };
            self.editor
                .runtime_mut()
                .eval_str(&isolation)
                .map_err(|error| format!("failed to isolate capture buffer: {error:?}"))?;
        }
        self.editor.refresh_runtime_side_effects();
        self.editor.clear_minibuffer_message();
        Ok(())
    }

    /// The interactive event loop polls search completions without waiting.
    /// Headless capture must settle them before taking its frame.
    fn settle_sample_browser(&mut self) -> Result<(), String> {
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        while self.sample_browser.borrow().is_pending() {
            let ready = publish_sample_browser_results(&mut self.editor, &self.sample_browser)
                .map_err(|error| error.to_string())?;
            if Instant::now() >= deadline {
                return Err("sample browser query timed out during capture".to_string());
            }
            if !ready {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        Ok(())
    }

    /// Lay the editor out for a `size` frame in `backend`'s cells: the
    /// columns, rows and cell size.
    fn fit_viewport(&mut self, backend: &mut AppBackend, (width, height): (u32, u32)) -> (usize, usize, (f32, f32)) {
        application_menu::sync_context(&self.menu_state, &mut self.editor);
        backend.sync_ui_zoom(self.editor.ui_zoom());
        let (cell_width, cell_height) = backend.cell_dimensions();
        self.editor.set_layout_cell_dimensions(cell_width, cell_height);
        if let Some((text_cell_w, text_cell_h)) = backend.sync_text_zoom(self.editor.text_zoom()) {
            self.editor
                .set_text_cell_dimensions(cell_width, cell_height, text_cell_w, text_cell_h);
        }
        let columns = ((width as f32 / cell_width).floor() as usize).clamp(1, u16::MAX as usize);
        let rows = ((height as f32 / cell_height).floor() as usize).clamp(1, u16::MAX as usize);
        self.editor.set_layout_viewport(columns as u16, rows as u16);
        self.editor.update_tile_rects(columns as u16, rows as u16);
        (columns, rows, (cell_width, cell_height))
    }

    /// A frame of the active layout. A frame observes the kind fields its
    /// views read; the ones computed only while observed (a sampler's media,
    /// a sound binding) arrive with the next sync, as on the live loop's next
    /// tick: settle them.
    fn frame(&mut self, columns: usize, rows: usize) -> eseqlisp::backend::RenderFrame {
        let mut frame = build_render_frame(&mut self.editor, columns, rows);
        if self.sync_host_kinds() {
            frame = build_render_frame(&mut self.editor, columns, rows);
        }
        if SYNTHETIC_AUDIO.load(std::sync::atomic::Ordering::Relaxed) {
            if let Some(layout) = frame.widget_layout.as_ref() {
                eseqlisp::ui::capture::publish_synthetic_live_audio(layout);
            }
        }
        frame
    }

    /// Send keystrokes as the live loop would, after a frame laid out at
    /// this size (keys that page by the palette's visible rows need it).
    fn type_keys(&mut self, keystrokes: &[KeyEvent], (cell_width, cell_height): (f32, f32), (width, height): (u32, u32)) {
        let viewport = eseqlisp::widget_render::WidgetViewport::window(
            cell_width, cell_height, width as f32, height as f32, 0.0,
        );
        for key in keystrokes {
            if let Some(palette) = self.editor.palette_frame() {
                eseqlisp::widget_render::command_palette::primitives(&palette, viewport);
            }
            self.editor.handle_key(*key);
            // As the live tick does: the open command palette browses the
            // selected track's sounds (Apply Sound), re-read once pushed.
            let browse = self.editor.palette_shows_live_choices().then_some(self.track);
            if sync_sound_palette(&self.app, &mut self.sound_palette_frame, true, browse).sounds {
                self.sync_host_kinds();
                self.editor.runtime_mut().run_reactive_cycle();
                self.editor.mark_palette_choices_stale();
                self.editor.update_timers();
            }
        }
    }

    /// Run `draw` with the session's capture backend, made at `size` the
    /// first time and kept for the next capture.
    fn with_capture_backend<T>(
        &mut self,
        size: (u32, u32),
        draw: impl FnOnce(&mut Self, &mut AppBackend) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut backend = match self.capture_backend.take() {
            Some(backend) => backend,
            None => create_capture_backend(&mut self.editor, size.0, size.1).map_err(|error| error.to_string())?,
        };
        let drawn = draw(self, &mut backend);
        self.capture_backend = Some(backend);
        drawn
    }

    /// Draw the whole window, its tiles as they stand, to a PNG at `path`.
    pub(crate) fn save_window_png(&mut self, size: (u32, u32), path: &Path) -> Result<(), String> {
        self.with_capture_backend(size, |session, backend| {
            session.settle()?;
            let (columns, rows, _) = session.fit_viewport(backend, size);
            session.editor.sync_reactive_bindings_for_visible_layouts();
            session.sync_host_kinds();
            let target = backend
                .create_tiled_capture_target(size.0, size.1)
                .map_err(|_| "failed to create the window capture target".to_string())?;
            let tiled = eseqlisp::frame::build_tiled_render_frame_borderless(&mut session.editor, columns, rows);
            backend.render_tiled_capture(&tiled, &target).map_err(|_| "failed to render the window".to_string())?;
            target.save_png(path).map_err(|error| error.to_string())
        })
    }

    /// Draw one buffer alone, as `metal_seq capture --buffer B --hide-status`
    /// does, after typing `keys` (`--keys` spelling). Returns the PNG (cropped
    /// to `key`'s subtree when given) and the frame's keyed layout report.
    pub(crate) fn render_png(
        &mut self,
        buffer: &str,
        key: Option<&str>,
        size: (u32, u32),
        click: Option<&str>,
        keys: Option<&str>,
    ) -> Result<(Vec<u8>, eseqlisp::ui::capture::LayoutReport), String> {
        let keystrokes = keys.map(parse_capture_keys).transpose()?.unwrap_or_default();
        let buffer = normalize_buffer_name(buffer);
        self.with_capture_backend(size, |session, backend| {
            session.render_with(backend, &buffer, key, size, click, &keystrokes)
        })
    }

    /// The widgets under pixel `point` of `buffer` drawn at `size`, as
    /// [`Self::render_png`] would draw it, innermost first, with their hooks.
    pub(crate) fn hooks_at(
        &mut self,
        buffer: &str,
        size: (u32, u32),
        point: (f32, f32),
    ) -> Result<Vec<eseqlisp::ui::capture::WidgetHooks>, String> {
        let buffer = normalize_buffer_name(buffer);
        self.with_capture_backend(size, |session, backend| {
            let (frame, cell, _) = session.isolated_frame(backend, &buffer, size)?;
            eseqlisp::ui::capture::hooks_at(&frame, cell, size, point)
        })
    }

    /// `buffer` alone, settled and laid out at `size` as a capture draws it:
    /// its frame, cell size and grid.
    fn isolated_frame(
        &mut self,
        backend: &mut AppBackend,
        buffer: &str,
        size: (u32, u32),
    ) -> Result<(eseqlisp::backend::RenderFrame, (f32, f32), (usize, usize)), String> {
        self.isolate(buffer, true, false)?;
        // A buffer that was hidden (a new instance's view) defers its effects
        // until it shows; run them now, as the live loop's next tick would.
        self.settle()?;
        self.settle_sample_browser()?;
        let (columns, rows, cell) = self.fit_viewport(backend, size);
        let frame = self.frame(columns, rows);
        Self::check_drawn(&frame, buffer)?;
        Ok((frame, cell, (columns, rows)))
    }

    fn check_drawn(frame: &eseqlisp::backend::RenderFrame, buffer: &str) -> Result<(), String> {
        if frame.widget_layout.is_none() {
            return Err(format!(
                "{buffer} has no widget tree: its view has not drawn. A render error reported with \
                 this or an earlier call says why; fix the view and capture again"
            ));
        }
        Ok(())
    }

    fn render_with(
        &mut self,
        backend: &mut AppBackend,
        buffer: &str,
        key: Option<&str>,
        size: (u32, u32),
        click: Option<&str>,
        keystrokes: &[KeyEvent],
    ) -> Result<(Vec<u8>, eseqlisp::ui::capture::LayoutReport), String> {
        let (mut frame, cell, (columns, rows)) = self.isolated_frame(backend, buffer, size)?;
        if let Some(target) = click {
            let center = eseqlisp::ui::capture::keyed_cell_center(&frame, target, (columns as f32, rows as f32))?;
            click_cell(&mut self.editor, columns, rows, center);
            self.settle()?;
            frame = self.frame(columns, rows);
        }
        if !keystrokes.is_empty() {
            self.type_keys(keystrokes, cell, size);
            self.settle()?;
            frame = self.frame(columns, rows);
        }
        Self::check_drawn(&frame, buffer)?;
        let report = eseqlisp::ui::capture::layout_report(&frame, cell, size)?;
        let region = key
            .map(|key| eseqlisp::ui::capture::keyed_region(&frame, key, cell, size, 8))
            .transpose()?;
        let png = backend
            .render_frame_region_png(&frame, size.0, size.1, region, false)
            .map_err(|_| "failed to render the capture PNG".to_string())?;
        Ok((png, report))
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn run(args: CaptureArgs) -> Result<(), Box<dyn std::error::Error>> {
    let parsed = parse_capture_script(&args.script)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidInput, error))?;
    let mut session =
        HeadlessSession::boot(&args.script, &parsed, args.project.as_deref(), args.track, args.noui)?;
    if let Some((titlebar_rows, leading_cols)) = args.window_chrome {
        eseqlisp::ui::window_chrome::set(eseqlisp::ui::window_chrome::WindowChrome {
            titlebar_rows,
            leading_cols,
            content_rows: 0.0,
        });
    }
    session.isolate(&args.buffer, args.hide_status, args.all_panels)?;
    session.settle_sample_browser()?;
    let mut backend = create_capture_backend(&mut session.editor, args.width, args.height)?;
    let size = (args.width, args.height);
    let (columns, rows, (cell_width, cell_height)) = session.fit_viewport(&mut backend, size);
    let mut frame = session.frame(columns, rows);
    if apply_capture_click_widgets(&mut session.editor, columns, rows)? {
        frame = build_render_frame(&mut session.editor, columns, rows);
    }
    if let Some(path) = &args.compile_patch {
        // The live loop compiles a patcher revision on a worker and publishes
        // its shapes when it lands; headless capture waits for that result.
        let request = session.editor.capture_patcher_preview_request(path)?;
        let intent = request.intent();
        let outcome = super::edit_sessions::spawn_preview_compile(
            super::edit_sessions::PreviewSource::Patch(request),
            48_000,
            path.parent().map(Path::to_path_buf),
            intent,
        )
        .recv_timeout(std::time::Duration::from_secs(300))
        .map_err(|error| format!("--compile-patch: preview compile did not finish: {error}"))?;
        if let Err(error) = &outcome.result {
            eprintln!("--compile-patch: compile failed (shapes before the error are shown): {error}");
        }
        super::edit_sessions::publish_preview_shapes(outcome.shapes, path);
        frame = build_render_frame(&mut session.editor, columns, rows);
    }
    if !args.keystrokes.is_empty() {
        session.type_keys(&args.keystrokes, (cell_width, cell_height), size);
        frame = build_render_frame(&mut session.editor, columns, rows);
    }

    if args.edit_frames > 0 {
        let target = backend.create_tiled_capture_target(args.width, args.height)
            .map_err(|_| "failed to create tiled capture target")?;
        let mut samples = Vec::new();
        // pass 0 warms (first exposure, glyph uploads); pass 1 is measured
        for pass in 0..2 {
            for index in 0..args.edit_frames {
                let started = Instant::now();
                session.editor.runtime_mut()
                    .eval_str(&format!("(capture-edit {})", pass * args.edit_frames + index))
                    .map_err(|error| format!("capture-edit failed: {error:?}"))?;
                let edit_ms = started.elapsed().as_secs_f64() * 1000.0;
                session.editor.sync_reactive_bindings_for_visible_layouts();
                let tiled = eseqlisp::frame::build_tiled_render_frame_borderless(
                    &mut session.editor, columns, rows);
                let frame_build_ms = started.elapsed().as_secs_f64() * 1000.0;
                let timing = backend.render_tiled_capture(&tiled, &target)
                    .map_err(|_| "failed to render tiled edit replay")?;
                if pass == 1 {
                    samples.push(serde_json::json!({
                        "edit_ms": edit_ms,
                        "frame_build_ms": frame_build_ms,
                        "cpu_ms": frame_build_ms + timing.cpu_ms,
                    }));
                }
            }
        }
        if let Some(parent) = args.out.parent() { std::fs::create_dir_all(parent)?; }
        target.save_png(&args.out)?;
        let mean = |key: &str| samples.iter().map(|s| s[key].as_f64().unwrap_or(0.0)).sum::<f64>()
            / samples.len().max(1) as f64;
        let report = serde_json::json!({
            "scope": "edit replay: capture-edit + reactive sync + frame build + render (no presentation)",
            "script": args.script, "project": args.project, "buffer": args.buffer,
            "mean_edit_ms": mean("edit_ms"), "mean_frame_build_ms": mean("frame_build_ms"),
            "mean_cpu_ms": mean("cpu_ms"), "samples": samples,
        });
        std::fs::write(args.out.with_extension("json"), serde_json::to_vec_pretty(&report)?)?;
        println!("{}", args.out.display());
        return Ok(());
    }

    if args.scroll_frames > 0 || args.all_panels {
        if args.key.is_some() || args.list_keys {
            return Err("tiled capture cannot be combined with keyed capture".into());
        }
        let target = backend.create_tiled_capture_target(args.width, args.height)
            .map_err(|_| "failed to create tiled capture target")?;
        let mut samples = Vec::new();
        let mut previous = (0.0, 0.0);
        // Warm every position in the replay before measuring. This distinguishes
        // steady scrolling from first exposure, glyph rasterization and uploads.
        let frames = args.scroll_frames.max(1);
        let passes = if args.scroll_frames > 0 { 2 } else { 1 };
        for pass in 0..passes {
            for index in 0..frames {
                let phase = index as f32 / frames as f32;
                let position = 1.0 - (phase * 2.0 - 1.0).abs();
                let next = (args.scroll_x * position, args.scroll_y * position);
                let started = Instant::now();
                session.editor.apply_smooth_widget_scroll(previous.0 - next.0, previous.1 - next.1);
                previous = next;
                session.editor.sync_reactive_bindings_for_visible_layouts();
                let tiled = eseqlisp::frame::build_tiled_render_frame_borderless(
                    &mut session.editor, columns, rows);
                let frame_build_ms = started.elapsed().as_secs_f64() * 1000.0;
                let timing = backend.render_tiled_capture(&tiled, &target)
                    .map_err(|_| "failed to render tiled scroll replay")?;
                if pass + 1 == passes {
                    let active = tiled.tiles.iter().find(|tile| tile.is_active);
                    samples.push(serde_json::json!({
                        "frame_build_ms": frame_build_ms, "render": timing,
                        "cpu_ms": frame_build_ms + timing.cpu_ms,
                        "scroll": active.map(|tile| [tile.frame.widget_layout_scroll_left, tile.frame.widget_scroll_top]),
                        "active_buffer": active.map(|tile| &tile.frame.buffer_name),
                    }));
                }
            }
        }
        if let Some(parent) = args.out.parent() { std::fs::create_dir_all(parent)?; }
        target.save_png(&args.out)?;
        let report = serde_json::json!({
            "scope": "production tiled renderer, no audio device or presentation latency",
            "script": args.script, "buffer": args.buffer, "all_panels": args.all_panels,
            "width": args.width, "height": args.height,
            "scroll_cells": [args.scroll_x, args.scroll_y], "samples": samples,
        });
        std::fs::write(args.out.with_extension("json"), serde_json::to_vec_pretty(&report)?)?;
        println!("{}", args.out.display());
        return Ok(());
    }

    if args.list_keys {
        let layout = frame.widget_layout.as_ref().ok_or("capture buffer has no widget layout")?;
        for key in eseqlisp::ui::capture::layout_keys(layout) {
            println!("{key}");
        }
        return Ok(());
    }
    let region = args.key.as_deref().map(|key|
        eseqlisp::ui::capture::keyed_region(&frame, key, (cell_width, cell_height),
            (args.width, args.height), args.padding)
    ).transpose()?;
    if let Some(parent) = args.out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    backend
        .render_frame_region_to_png(&frame, args.width, args.height, region, !args.hide_status, &args.out)
        .map_err(|_| "failed to render capture PNG")?;
    println!("{}", args.out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_parameter_values_validate_names_ranges_and_track_kinds() {
        let parsed = parse_capture_source(r#"(capture-project
            (track :instrument "factory:Synths/Digi Drift" :steps (0 4)
                :step-params ((4 :velocity 0.5) (0 :duration 2))
                :instrument-locks ((4 "lp_freq" 650))))"#).unwrap();
        assert_eq!(parsed.project.tracks[0].step_params,
            vec![(4, StepParam::Velocity, 0.5), (0, StepParam::Duration, 2.0)]);
        assert_eq!(parsed.project.tracks[0].instrument_locks, vec![(4, "lp_freq".to_string(), 650.0)]);
        for options in [
            ":step-params ((0 :missing 1))", ":step-params ((0 :velocity 2))",
            ":step-params ((-1 :velocity 0.5))", ":step-params ((0 :velocity))",
            ":instrument-locks ((0 \"lp_freq\" 650))",
        ] {
            assert!(parse_capture_source(&format!("(capture-project (track :sampler {options}))")).is_err(), "{options}");
        }
        assert!(parse_capture_param_values(&Expression::List(vec![Expression::List(vec![
            Expression::Number(0.0), Expression::String("param".into()), Expression::Number(f64::MAX),
        ])]), ":instrument-locks").is_err(), "f32 overflow must be rejected");
    }

    #[test]
    fn parses_modulation_routes_and_rejects_invalid_endpoints() {
        let source = |route: &str| format!(
            "(capture-project (track :sampler) (track :modulator) {route})"
        );
        let parsed = parse_capture_source(&source("(mod-route 1 0 0)")).unwrap();
        assert_eq!(parsed.project.mod_routes, vec![(1, 0, 0)]);
        for route in ["(mod-route 0 0 0)", "(mod-route 2 0 0)", "(mod-route 1 2 0)",
            "(mod-route 1 0 4)", "(mod-route -1 0 0)", "(mod-route 1.5 0 0)",
            "(mod-route 1 0)"] {
            assert!(parse_capture_source(&source(route)).is_err(), "{route}");
        }
    }

    #[test]
    fn parses_project_tracks_and_preserves_non_project_source() {
        let source = r#"
            (capture-project
              (track :sampler :name "Drums" :solo true :num-steps 8 :midi-fx ("arp") :audio-fx '("filter"))
              (track :layer-rack :samples ("kick.wav" "snare.wav") :instruments ("factory:Synths/Digi Drift"))
              (track :instrument "core/drift"))

            (def-process passthrough :run nil)
            (processes :track 0 (passthrough))
        "#;
        let parsed = parse_capture_source(source).expect("capture source should parse");
        assert_eq!(parsed.project.tracks.len(), 3);
        assert_eq!(
            parsed.project.tracks[0],
            CaptureTrackSpec {
                kind: CaptureTrackKind::Sampler,
                display_name: Some("Drums".to_string()),
                solo: true,
                num_steps: Some(8),
                loop_start: None,
                loop_end: None,
                steps: vec![],
                step_params: vec![],
                instrument_locks: vec![],
                samples: vec![],
                recording: None,
                instruments: vec![],
                sequencers: vec![],
                midi_fx: vec!["arp".to_string()],
                audio_fx: vec!["filter".to_string()],
                rack_slot_audio_fx: vec![],
                filter_table_editor: false,
                scale: None,
                scale_offsets: vec![],
            }
        );
        assert_eq!(
            parsed.project.tracks[1].samples,
            vec!["kick.wav".to_string(), "snare.wav".to_string()]
        );
        assert_eq!(parsed.project.tracks[1].instruments, vec!["factory:Synths/Digi Drift"]);
        assert!(parse_capture_source(
            "(capture-project (track :sampler :instruments (\"factory:Synths/Digi Drift\")))"
        ).is_err());
        assert_eq!(
            parsed.project.tracks[2].kind,
            CaptureTrackKind::Instrument("core/drift".to_string())
        );
        assert_eq!(parsed.project.tracks[2].num_steps, None);
        assert!(!parsed.executable_source.contains("capture-project"));
        assert!(parsed.executable_source.contains("def-process passthrough"));
        assert!(parsed.executable_source.contains("processes :track 0"));
        assert_eq!(
            source.lines().count(),
            parsed.executable_source.lines().count(),
            "removing the declarative form should preserve diagnostic line numbers"
        );
    }

    #[test]
    fn parses_rack_slot_macro_capture_targets_and_rejects_invalid_mappings() {
        use sequencer::sequencer::RackMacroTarget;
        let source = include_str!("../../ui/capture-fixtures/rack-slot-macro-indicators.lisp");
        let parsed = parse_capture_source(source).expect("rack macro capture fixture");
        assert_eq!(parsed.project.rack_slot_macros.len(), 2);
        let (track, id, mapping) = &parsed.project.rack_slot_macros[0];
        assert_eq!((*track, id.index()), (0, 0));
        assert_eq!(mapping.target, RackMacroTarget::SlotParam { slot: 0, param: "gain".to_string() });
        assert_eq!((mapping.range_min, mapping.range_max), (0.5, 1.5));
        for invalid in [
            "(rack-slot-macro 1 0 0 gain 0 1)",
            "(rack-slot-macro 0 8 0 gain 0 1)",
            "(rack-slot-macro 0 0 2 gain 0 1)",
            "(rack-slot-macro 0 0 0 missing 0 1)",
            "(rack-slot-macro 0 0 0.5 gain 0 1)",
            "(rack-slot-macro 0 0 -1 gain 0 1)",
            "(rack-slot-macro 0 0 0 gain huge 1)",
            "(rack-slot-macro 0 0 0 gain 0)",
        ] {
            let invalid_source = source.replace("(rack-slot-macro 0 0 0 gain 0.5 1.5)", invalid);
            assert!(parse_capture_source(&invalid_source).is_err(), "accepted {invalid}");
        }
    }

    #[test]
    fn capture_groups_validate_member_indices() {
        let prefix = "(track :sampler) (track :sampler)";
        let parsed = parse_capture_source(&format!("(capture-project {prefix} (group 0 1))")).unwrap();
        assert_eq!(parsed.project.groups, vec![vec![0, 1]]);
        for group in ["(group 0)", "(group 0 0)", "(group 0 2)", "(group -1 1)", "(group 0 1.5)"] {
            assert!(parse_capture_source(&format!("(capture-project {prefix} {group})")).is_err());
        }
    }

    #[test]
    fn capture_drum_racks_validate_member_indices() {
        let prefix = "(track :sampler) (track :sampler) (track :sampler)";
        let parsed =
            parse_capture_source(&format!("(capture-project {prefix} (drum-rack 0 2))")).unwrap();
        assert_eq!(parsed.project.drum_racks, vec![vec![0, 2]]);
        for rack in ["(drum-rack)", "(drum-rack 0 0)", "(drum-rack 3)", "(drum-rack 0.5)"] {
            assert!(parse_capture_source(&format!("(capture-project {prefix} {rack})")).is_err());
        }
        // A track is in at most one group or rack.
        assert!(parse_capture_source(&format!(
            "(capture-project {prefix} (group 0 1) (drum-rack 1 2))"
        ))
        .is_err());
    }

    #[test]
    fn capture_project_is_required_and_unique() {
        assert!(parse_capture_source("(def x 1)").is_err());
        assert!(parse_capture_source("(capture-project) (capture-project)").is_err());
    }

    #[test]
    fn capture_track_num_steps_rejects_out_of_range_values() {
        for source in [
            "(capture-project (track :sampler :num-steps 0))",
            "(capture-project (track :sampler :num-steps 8.5))",
            "(capture-project (track :sampler :num-steps 999))",
        ] {
            assert!(
                parse_capture_source(source).is_err(),
                "source should fail: {source}"
            );
        }
    }

    #[test]
    fn capture_track_samples_are_limited_to_racks() {
        assert!(
            parse_capture_source("(capture-project (track :sampler :samples (\"kick.wav\")))")
                .is_err()
        );
        assert!(parse_capture_source(
            "(capture-project (track :layer-rack :samples (\"kick.wav\")))"
        )
        .is_ok());
    }

    #[test]
    fn normalizes_convenient_buffer_names() {
        assert_eq!(normalize_buffer_name("fx"), "*fx*");
        assert_eq!(normalize_buffer_name("*sequencer*"), "*sequencer*");
    }
}
