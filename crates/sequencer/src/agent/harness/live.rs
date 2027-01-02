//! Tools that act on the user's running app rather than the headless tool
//! server. The calling thread queues a [`LiveRequest`] on the process-wide
//! [`LiveHost`] ([`host`]); the UI thread takes it on its next frame
//! ([`LiveHost::take_requests`]), runs it and replies.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::mix_changes::{MixChange, MixChanges};
use super::project_tools::{Render, DEFAULT_REACH};
use super::{lock, ToolResult};

pub const TRY_TOOL: &str = "try";
pub const KEEP_TOOL: &str = "keep_tried";
pub const LOOK_TOOL: &str = "look";
pub const WHAT_DRAWS_LIVE_TOOL: &str = "what_draws_live";
pub const READ_BUFFER_TOOL: &str = "read_buffer";
pub const VIEW_STATE_LIVE_TOOL: &str = "view_state_live";
pub const DGEN_VALUES_LIVE_TOOL: &str = "dgen_values_live";
pub const EDIT_DSP_TOOL: &str = "edit_dsp";
pub const READ_PATCH_TOOL: &str = "read_patch";
pub const EDIT_PATCH_TOOL: &str = "edit_patch";
pub const READ_UI_TOOL: &str = "read_ui";
pub const EDIT_UI_TOOL: &str = "edit_ui";

/// Whether `name` is one of these tools.
pub fn is_live_tool(name: &str) -> bool {
    [
        TRY_TOOL,
        KEEP_TOOL,
        LOOK_TOOL,
        WHAT_DRAWS_LIVE_TOOL,
        READ_BUFFER_TOOL,
        VIEW_STATE_LIVE_TOOL,
        DGEN_VALUES_LIVE_TOOL,
        EDIT_DSP_TOOL,
        READ_PATCH_TOOL,
        EDIT_PATCH_TOOL,
        READ_UI_TOOL,
        EDIT_UI_TOOL,
    ]
    .contains(&name)
}

/// What a live call asks the app to do.
pub enum LiveAction {
    /// Evaluate these forms as module `user.try`.
    Try(String),
    /// Press the pane's Keep: what is tried goes into init.lisp.
    Keep,
    /// Show the user's window, or the tile showing `buffer`, with its hooks.
    Look { buffer: Option<String> },
    /// The hooks at pixel (x, y) of `look`'s image of `buffer`.
    WhatDraws { buffer: String, x: f32, y: f32 },
    /// The text of the user's open buffer `buffer`, lines `from..=to`
    /// (1-based; None reads from the start or to the end).
    ReadBuffer { buffer: String, from: Option<usize>, to: Option<usize> },
    /// The reactive state the user's drawn view of `buffer` reads.
    ViewState { buffer: String },
    /// What DGenLisp defs `names` in `buffer` come to with the knobs of the
    /// instrument on `track` (1-based; the current track when None).
    /// `inputs` gives host inputs (`pitch`, `gate`) and any other name a value.
    DgenValues { buffer: String, names: Vec<String>, track: Option<usize>, inputs: Vec<(String, f64)> },
    /// Put DGenLisp `form` in place of the form defining its name in the
    /// user's code buffer `buffer` (a new name after `after`, else before the
    /// outputs), then compile it as the editor's Eval does.
    EditDsp { buffer: String, form: String, after: Option<String> },
    /// Read the user's open patcher (including unsaved edits) as canonical
    /// DGenLisp plus unwired boxes and view metadata.
    ReadPatch { buffer: Option<String> },
    /// Apply a DGenLisp-first incremental edit to the user's open patcher as
    /// one Cmd+Z-undoable step, then trigger a preview compile.
    EditPatch { buffer: Option<String>, forms: String, remove: Vec<String> },
    /// Read the custom UI state (`ui.lisp`, live DSP params, and live DSP
    /// `(probe …)` taps) for the currently open instrument or audio effect
    /// editor session.
    ReadUi,
    /// Stage and live-reload a custom `ui.lisp` for the currently open
    /// instrument or audio effect editor session (or revert staged UI edits).
    EditUi { ui_source: Option<String>, revert: bool },
    /// Read or change the user's project (see [`ProjectAction`]).
    Project(ProjectAction),
    /// List the Lisp agent tools the app has registered
    /// (`eseq.agent-tools`), as a JSON array of tool definitions.
    LispTools,
    /// Run the app's Lisp agent tool `name` with `input`, on the user's
    /// project, within the reach the tool declares.
    LispTool { name: String, input: Value },
}

/// The host tools of the headless authoring session (`metal_seq mcp`). A
/// Lisp agent tool of the running app never takes one of these names, so a
/// package cannot stand in for `eval` or `define_form`.
pub const HEADLESS_HOST_TOOLS: &[&str] = &[
    "guide",
    "apropos",
    "describe",
    "list_modules",
    "search_source",
    "outline",
    "form_source",
    "create_module",
    "define_form",
    "write_module",
    "eval",
    "new_instance",
    "simulate",
    "capture",
    "what_draws",
    "dgen_docs",
    "dgen_values",
    "view_state",
];

/// The live tools that run code in, or rewrite what is open in, the user's
/// app. An outside client may not use them while the user allows no changes.
const CHANGING_LIVE_TOOLS: &[&str] = &[TRY_TOOL, KEEP_TOOL, EDIT_DSP_TOOL, EDIT_PATCH_TOOL, EDIT_UI_TOOL];

/// The most outside clients whose mix changes are kept.
const MAX_OUTSIDE_CLIENTS: usize = 16;

/// How long the pane's agent waits for the app to list its Lisp tools as
/// its own tools start: the app answers within a frame when it is there.
const LISP_TOOLS_TIMEOUT: Duration = Duration::from_secs(5);

/// The call that lists the app's Lisp agent tools. It is how a caller learns
/// which other names it can call; no agent is offered it.
pub const LISP_TOOLS_TOOL: &str = "lisp_tools";

/// The Lisp agent tools the running app has registered, as tool definitions
/// (`name`, `description`, `input_schema`). They are the app's own
/// `find_sounds`, `add_sound_track`, … and whatever its packages add.
pub fn lisp_tools(context: &dyn LiveContext) -> Result<Vec<Value>, String> {
    let result = ask_within(context.host(), context.cancel(), context.client(), LiveAction::LispTools, LISP_TOOLS_TIMEOUT);
    let text = result.content.iter().find_map(|block| block["text"].as_str()).unwrap_or_default();
    if result.is_error {
        return Err(text.to_string());
    }
    serde_json::from_str(text).map_err(|error| format!("the app's tool list could not be read: {error}"))
}

/// Run the app's Lisp agent tool `name` on the user's project and wait for
/// its answer.
pub fn call_lisp_tool(context: &dyn LiveContext, name: &str, input: &Value) -> ToolResult {
    let action = LiveAction::LispTool { name: name.to_string(), input: input.clone() };
    ask_as(context.host(), context.cancel(), context.client(), action)
}

/// A channel of the mixer, by index from 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MixTarget {
    Track(usize),
    Bus(usize),
}

/// Which part of the project a render plays.
#[derive(Clone, Debug, PartialEq)]
pub enum RenderSection {
    /// The arrangement when it holds clips, else the current scene.
    Auto,
    /// The current scene, looped for this many bars.
    Scene { bars: f64 },
    /// The arrangement, or the beats `from..to` of it.
    Arrangement { from_beat: Option<f64>, to_beat: Option<f64> },
}

/// What a project tool asks of the running app. The mix tools change mixer
/// channels and their effects only, never an instrument.
#[derive(Clone, Debug, PartialEq)]
pub enum ProjectAction {
    /// Write the project as it is now into `dir` for an offline render of
    /// `section`, and say what was written.
    Snapshot { dir: std::path::PathBuf, section: RenderSection },
    /// The mixer: every track and bus with its level, routing and effects.
    Mixer,
    /// The parameters of the effect in `slot` of `target`, with their values.
    EffectParams { target: MixTarget, slot: usize },
    AddEffect { target: MixTarget, name: String },
    RemoveEffect { target: MixTarget, slot: usize },
    /// Set parameters, by name, of the effect in `slot`: a number, or for a
    /// choice its label.
    SetEffectParams { target: MixTarget, slot: usize, params: Vec<(String, Value)> },
    /// Set a channel's fader, in dB.
    SetVolume { target: MixTarget, db: f64 },
    /// Copy the effect's values in the current scene to every scene.
    CopyToAllScenes { target: MixTarget, slot: usize },
    /// Set a track's base note offset, in semitones: every note it plays
    /// moves by that much. A change to the sound, not the mix.
    Transpose { track: usize, pad: Option<usize>, semitones: f64 },
    /// Every modulation route in the current scene: slots, what they move,
    /// and the cables between tracks.
    ModulationMap,
    /// A track's pattern in the current scene: its length, step rate and
    /// the steps that are on.
    ReadPattern { track: usize, pad: Option<usize> },
    /// Write steps of a track's pattern, and optionally its length and step
    /// rate. Each note is an object: step (from 1), on, note, velocity,
    /// length.
    WritePattern { track: usize, steps: Option<usize>, rate: Option<String>, clear: bool, notes: Vec<Value>, pad: Option<usize> },
    /// Add a Modulator track at the end of the project.
    AddModulatorTrack,
    /// Patch (or with `remove`, unpatch) a modulation cable from a track's
    /// mod output to ext input `input` (0-3) of a track or bus.
    PatchCable { from_track: usize, to: MixTarget, input: usize, remove: bool },
    /// The parameters of a track's instrument, with their values.
    /// `pad`: on a rack track, which pad's instrument (from 0).
    InstrumentParams { track: usize, pad: Option<usize> },
    /// Set parameters, by name, of a track's instrument. A change to the
    /// sound, not the mix.
    SetInstrumentParams { track: usize, pad: Option<usize>, params: Vec<(String, Value)> },
}

/// How long a live call waits for the app before giving up: the UI thread
/// serves requests every frame, so only a stalled app takes this long.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a live call waits for a request the app has already started:
/// the action is under way, so giving up at [`ANSWER_TIMEOUT`] would tell
/// the agent it failed while it still takes effect.
const RUNNING_TIMEOUT: Duration = Duration::from_secs(300);

/// Queued; the UI thread has not taken it yet.
const PENDING: u8 = 0;
/// The UI thread took it and will reply: the tool call waits for that.
const RUNNING: u8 = 1;
/// The tool call gave up before the UI thread took it: it must not run.
const ABANDONED: u8 = 2;

/// The name an outside client's work goes under in the app, from the name
/// it gave: lowercase letters, digits and hyphens, as a module name segment
/// takes (`user.try.claude-code`), and `outside` when it gave none.
pub fn client_key(name: &str) -> String {
    let mut key = String::new();
    for character in name.trim().chars().flat_map(char::to_lowercase) {
        if character.is_ascii_alphanumeric() {
            key.push(character);
        } else if !key.is_empty() && !key.ends_with('-') {
            key.push('-');
        }
        if key.len() >= 32 {
            break;
        }
    }
    let key = key.trim_end_matches('-');
    match key.chars().next() {
        None => "outside".to_string(),
        // A segment starts with a letter.
        Some(first) if first.is_ascii_digit() => format!("client-{key}"),
        Some(_) => key.to_string(),
    }
}

/// One live call, waiting for the UI thread.
pub struct LiveRequest {
    pub action: LiveAction,
    /// The outside client that made the call; None for the pane's agent.
    client: Option<String>,
    reply: mpsc::Sender<ToolResult>,
    /// [`PENDING`], [`RUNNING`] or [`ABANDONED`]; whichever side moves it off
    /// `PENDING` first decides whether the request runs.
    state: Arc<AtomicU8>,
}

/// What agents do to the running app: the live calls waiting for the UI
/// thread, and what the project tools keep between calls. The app has one
/// ([`host`]), which belongs to no conversation: the UI thread drains its
/// calls every frame whether or not the agent pane has been opened.
pub struct LiveHost {
    queue: Mutex<Vec<LiveRequest>>,
    /// Called when a call is queued, to end the UI thread's idle wait.
    waker: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// How far the user lets an agent reach into the project: one of
    /// [`super::project_tools::REACHES`].
    pub(super) reach: Mutex<String>,
    /// The mixes rendered, oldest first.
    pub(super) renders: Mutex<Vec<Render>>,
    /// What the pane's agent changed in the mix, net.
    pub(super) mix_changes: Mutex<MixChanges>,
    /// What each outside client changed in the mix, net, by its
    /// [`client_key`], in the order they first changed something.
    outside_changes: Mutex<Vec<(String, MixChanges)>>,
    /// Whether the calls have ever been taken, to be run.
    served: AtomicBool,
}

impl LiveHost {
    pub fn new() -> Self {
        Self {
            queue: Mutex::new(Vec::new()),
            waker: Mutex::new(None),
            reach: Mutex::new(DEFAULT_REACH.to_string()),
            renders: Mutex::new(Vec::new()),
            mix_changes: Mutex::new(MixChanges::default()),
            outside_changes: Mutex::new(Vec::new()),
            served: AtomicBool::new(false),
        }
    }

    /// Whether anything has ever taken this host's calls to run them: false
    /// in a process with no app, where a call would only time out.
    pub fn served(&self) -> bool {
        self.served.load(Ordering::Relaxed)
    }

    /// Forget what outside clients changed in the mix.
    pub(super) fn clear_outside_changes(&self) {
        lock(&self.outside_changes).clear();
    }

    /// The reach, to set in a test of another crate.
    #[doc(hidden)]
    pub fn reach_for_tests(host: &LiveHost) -> MutexGuard<'_, String> {
        lock(&host.reach)
    }

    /// How far the user lets an agent reach into the project now.
    pub fn reach(&self) -> String {
        lock(&self.reach).clone()
    }

    /// The calls waiting for the app, oldest first, for the UI thread to run
    /// and answer.
    pub fn take_requests(&self) -> Vec<LiveRequest> {
        self.served.store(true, Ordering::Relaxed);
        std::mem::take(&mut *lock(&self.queue))
    }

    /// Call `wake` whenever a call is queued (None: stop doing so), so the
    /// UI thread serves it without waiting for its next event.
    pub fn set_waker(&self, wake: Option<Box<dyn Fn() + Send + Sync>>) {
        *lock(&self.waker) = wake;
    }

    /// Note what project tool `tool` changed in the mix, under whoever
    /// called it: outside client `client`, or the pane's agent. Whether the
    /// list of changes is different for it.
    pub(super) fn record_change(&self, client: Option<&str>, tool: &str, input: &Value, answer: &Value) -> bool {
        let Some(client) = client else {
            return lock(&self.mix_changes).record(tool, input, answer);
        };
        let mut outside = lock(&self.outside_changes);
        let at = match outside.iter().position(|(name, _)| name == client) {
            Some(at) => at,
            None => {
                // Client names come from outside: keep only the latest few.
                if outside.len() >= MAX_OUTSIDE_CLIENTS {
                    outside.remove(0);
                }
                outside.push((client.to_string(), MixChanges::default()));
                outside.len() - 1
            }
        };
        outside[at].1.record(tool, input, answer)
    }

    /// What each outside client changed in the mix, net and grouped by
    /// channel; clients with nothing left changed are left out.
    pub fn outside_mix_changes(&self) -> Vec<(String, Vec<MixChange>)> {
        let outside = lock(&self.outside_changes);
        outside.iter().map(|(client, changes)| (client.clone(), changes.grouped())).filter(|(_, changes)| !changes.is_empty()).collect()
    }

    fn push(&self, request: LiveRequest) {
        lock(&self.queue).push(request);
        if let Some(wake) = lock(&self.waker).as_ref() {
            wake();
        }
    }
}

impl Default for LiveHost {
    fn default() -> Self {
        Self::new()
    }
}

/// This process's live host.
pub fn host() -> &'static LiveHost {
    static HOST: LazyLock<LiveHost> = LazyLock::new(LiveHost::new);
    &HOST
}

/// What a live or project tool call needs from whoever makes it: the pane's
/// conversation today.
pub trait LiveContext {
    /// The host the call is queued on.
    fn host(&self) -> &LiveHost;
    /// Set when the caller stops its work: a call still waiting gives up.
    fn cancel(&self) -> &AtomicBool;
    /// The folder the caller's renders go in.
    fn renders_dir(&self) -> PathBuf;
    /// The outside client making the call, as its [`client_key`]; None for
    /// the pane's own agent.
    fn client(&self) -> Option<&str> {
        None
    }
    /// What the host keeps changed: the caller redraws what it shows of it.
    fn changed(&self);
}

/// Gives up on `state` unless the UI thread has taken it.
fn give_up(state: &AtomicU8) -> bool {
    state.compare_exchange(PENDING, ABANDONED, Ordering::AcqRel, Ordering::Acquire).is_ok()
}

/// Gives up on a request however its tool call returns, unless it is running.
struct StopWaiting(Arc<AtomicU8>);

impl Drop for StopWaiting {
    fn drop(&mut self) {
        give_up(&self.0);
    }
}

impl LiveRequest {
    /// The outside client that made the call, as its [`client_key`]; None
    /// for the pane's own agent.
    pub fn client(&self) -> Option<&str> {
        self.client.as_deref()
    }

    /// Whether the tool call gave up on this request: the agent was told it
    /// failed, so it must not run. When it has not, this claims the request
    /// for the caller, which must then run it and reply: from here on the
    /// tool call waits for that reply rather than timing out. Call it right
    /// before running the request.
    pub fn abandoned(&self) -> bool {
        match self.state.compare_exchange(PENDING, RUNNING, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) | Err(RUNNING) => false,
            Err(_) => true,
        }
    }

    /// Answer the waiting tool call: what the app now shows, or why not.
    pub fn reply(self, result: Result<String, String>) {
        self.answer(match result {
            Ok(text) => ToolResult::ok(text),
            Err(why) => ToolResult::error(why),
        });
    }

    /// Answer the waiting tool call with a whole result (an image too).
    pub fn answer(self, result: ToolResult) {
        let _ = self.reply.send(result);
    }
}

/// The live tools' Messages API definitions.
pub fn tools() -> Vec<Value> {
    vec![
        try_tool(),
        keep_tool(),
        look_tool(),
        what_draws_live_tool(),
        read_buffer_tool(),
        view_state_live_tool(),
        dgen_values_live_tool(),
        edit_dsp_tool(),
        read_patch_tool(),
        edit_patch_tool(),
        read_ui_tool(),
        edit_ui_tool(),
    ]
}

fn read_ui_tool() -> Value {
    json!({
        "name": READ_UI_TOOL,
        "description": "Read the custom UI (`ui.lisp`) state for the currently open instrument or \
            audio effect editor session — whether it is unsaved/staged, on disk, or currently \
            auto-generated — along with every live compiled DSP parameter (name, range, default, \
            unit, options) and every live DSP `(probe … @id \"…\")` tap available for `probe-view` \
            visualizations. Always call this before `edit_ui`. Changes nothing.",
        "input_schema": {
            "type": "object",
            "properties": {}
        }
    })
}

fn edit_ui_tool() -> Value {
    json!({
        "name": EDIT_UI_TOOL,
        "description": "Author or update the custom `ui.lisp` panel for the currently open \
            instrument or audio effect editor session and live-reload it in `*fx*` immediately — \
            unsaved until the user clicks Save (Cancel/Close discards it; pass `revert: true` to \
            discard staged UI changes now). Always call `read_ui` first so every param name and \
            `:probe` id matches the live DSP. For instruments write `(defsynth-ui …)`; for audio \
            effects write `(defeffect-ui …)`. Use module-qualified helpers \
            (`eseq.effects.custom-ui-lego/…`, `eseq.effects.custom-ui-runtime/…`) or custom local \
            helper `def`s with `box`/`h-stack`/`v-stack`/`label`, and `probe-view` bound to \
            `(eseq.effects.custom-ui-runtime/custom-ui-current-source)` for live scopes, meters, \
            numeric readouts, and spectrograms. To visualize an internal signal that has no probe \
            yet, add `(probe sig @id \"name\" @view scope|number|spectrogram)` in the DSP via \
            `edit_patch`/`edit_dsp` first. Validates structure, params, probe ids, and live \
            compile/render (rolling back cleanly on error). After `edit_ui` succeeds, call `look` \
            with buffer `\"*fx*\"` to visually inspect your rendered panel and polish layout/spacing.",
        "input_schema": {
            "type": "object",
            "properties": {
                "ui_source": {"type": "string", "description": "Full `ui.lisp` source containing optional local helper `def`s and exactly one `(defsynth-ui …)` (instrument) or `(defeffect-ui …)` (effect) form"},
                "revert": {"type": "boolean", "description": "Set true to discard any unsaved staged custom UI and restore the saved `ui.lisp` (or auto-generated panel)"}
            }
        }
    })
}

fn read_patch_tool() -> Value {
    json!({
        "name": READ_PATCH_TOOL,
        "description": "Read the user's open patch editor (Patch surface) as canonical DGenLisp — \
            unsaved edits included, even when `*patcher-emitted:…*` is not open. Shows all local \
            `defmacro` subpatches, the root graph (where binding/outlet names match the live boxes), \
            multi-output box ids, any unwired boxes sitting on the canvas, comments, and the active \
            view/selection. Call this before `edit_patch` or when explaining an open patch. It \
            changes nothing.",
        "input_schema": {
            "type": "object",
            "properties": {
                "buffer": {"type": "string", "description": "Optional patcher buffer name, e.g. `*instrument-patcher:new-instrument*`; omit to read the visible patcher"}
            }
        }
    })
}

fn edit_patch_tool() -> Value {
    json!({
        "name": EDIT_PATCH_TOOL,
        "description": "Edit the user's open patch on the Patch surface by writing DGenLisp forms \
            — no manual coordinates or low-level graph ops needed. Always call `read_patch` first. \
            KEEP THE ROOT CANVAS CLEAN: treat the root canvas like a modular synth, NOT a raw AST. \
            Any DSP logic taking more than 3-4 boxes (oscillators, phase distortion, waveshapers, \
            custom filters, FM cores, multi-step math) MUST be encapsulated into a named \
            `(defmacro name (params…) body…)` so only 1 clean macro box lands on the root canvas! \
            Keep loose root boxes for high-level structure (params, `adsr`, `svf`, `*`, macro \
            instances). Put `(mod p)` in slot >= 1 of binary/variadic ops (e.g. `(+ env (mod pd))`, \
            not `(+ (mod pd) env)`) so it renders inline as `pd~` instead of spawning a `mod` box. \
            New `(param …)`, `(def …)`, `(make-history …)`, and `(out …)` forms project into real \
            patch boxes wired to any existing box whose binding or outlet name they reference, \
            auto-laid-out with orthogonal cables in collision-free space without moving existing \
            boxes, cable ties, or comments. Re-defining an existing binding (`(def mul-1 …)`, \
            `(param cutoff …)`, `(out sig 1)`, `(write-history fb …)`) updates that box in-place. \
            A new `(defmacro name …)` creates a local subpatch (and drops a loose box on open \
            canvas space if nothing in `forms` calls it — great for giving the user modules to \
            patch manually); an existing `(defmacro name …)` updates that subpatch in-place. Use \
            `remove` to delete boxes by binding name or box id. Everything lands as one \
            Cmd+Z-undoable step, unsaved, and compiles a live preview; fix any compile error before \
            replying. Rejects unprojectable forms (`let`, `if`, `lambda`, `do`).",
        "input_schema": {
            "type": "object",
            "properties": {
                "buffer": {"type": "string", "description": "Optional patcher buffer name; omit to edit the visible patcher"},
                "forms": {"type": "string", "description": "One or more top-level DGenLisp forms (`param`, `def`, `make-history`, `write-history`, `out`, `defmacro`, `use-defmacro`)"},
                "remove": {"type": "array", "items": {"type": "string"}, "description": "Optional existing box ids or binding names to delete"}
            }
        }
    })
}

fn edit_dsp_tool() -> Value {
    json!({
        "name": EDIT_DSP_TOOL,
        "description": "Change an instrument's or effect's DGenLisp in the user's open code editor (its \
            Code surface): `form` is one `def`, `param` or `defmacro`, which takes the place of the \
            form defining the same name; a new name goes after the form defining `after`, or else \
            just before the outputs. The edit lands in their buffer as one step they can undo \
            (Cmd+Z), unsaved, and is compiled and swapped in as the editor's Eval does; the result \
            says whether it compiled, with the errors if not. Saving stays theirs. Use it only when \
            they ask for a change; read the code first (read_buffer) and keep their names and \
            comments.",
        "input_schema": {
            "type": "object",
            "properties": {
                "buffer": {"type": "string", "description": "The code buffer, e.g. `*instrument-code:user:modalys-pluck*`"},
                "form": {"type": "string", "description": "One top-level def, param or defmacro (the comments above the old form stay)"},
                "after": {"type": "string", "description": "For a new name: the def it should follow"}
            },
            "required": ["buffer", "form"]
        }
    })
}

fn dgen_values_live_tool() -> Value {
    json!({
        "name": DGEN_VALUES_LIVE_TOOL,
        "description": "Work out what DGenLisp defs come to with the knobs as the user has them now: \
            reads the instrument or effect code open in their window (unsaved edits included) and \
            the current values of the instrument's params on a track, then evaluates the named \
            top-level defs. Arithmetic, comparisons, gswitch, iota and math are evaluated \
            (vectors element-wise); a def that reads a signal (in, histories, oscillators, macros) \
            is reported as varying per sample. Use it to explain code with real numbers (\"at \
            brass B is 4.1e-4, so mode 80 sits 1.6% sharp\"). It changes nothing.",
        "input_schema": {
            "type": "object",
            "properties": {
                "buffer": {"type": "string", "description": "The code buffer, e.g. `*instrument-code:user:modalys-pluck*`"},
                "names": {"type": "array", "items": {"type": "string"}, "description": "Top-level defs or params to work out"},
                "track": {"type": "integer", "description": "The track (from 1) whose instrument's knobs to use; the current track when left out"},
                "inputs": {"type": "object", "description": "Values for host inputs and other names, e.g. {\"pitch\": 261.63, \"gate\": 1}: a def reading an input varies until it has one"}
            },
            "required": ["buffer", "names"]
        }
    })
}

fn view_state_live_tool() -> Value {
    json!({
        "name": VIEW_STATE_LIVE_TOOL,
        "description": "The state a view in the user's window is showing now: every reactive field its \
            drawn widgets read (defstates, kind fields, host-published values like SEQ.*), with its \
            value. Use it to learn what the user sees (which track is selected, which editor is \
            open) without a screenshot; follow a field's module with form_source to see the code \
            behind it. Fields that differ only by a number fold into one row. A hidden tab is not \
            drawn and reads nothing. `view_state` does the same on the headless copy. It changes \
            nothing.",
        "input_schema": {
            "type": "object",
            "properties": {
                "buffer": {"type": "string", "description": "A buffer (or tab) the <app-context> block names, e.g. `*sequencer*`"}
            },
            "required": ["buffer"]
        }
    })
}

fn read_buffer_tool() -> Value {
    json!({
        "name": READ_BUFFER_TOOL,
        "description": "Read the text of a buffer open in the user's window, as it is on their screen: \
            unsaved edits included, which files on disk and the headless copy do not have. Lines \
            come numbered as the user's status line counts them. Use it for code the user asks \
            about (an instrument's dsp.lisp, a module they have open); the <app-context> block \
            names the buffers. It changes nothing.",
        "input_schema": {
            "type": "object",
            "properties": {
                "buffer": {"type": "string", "description": "The buffer's name, e.g. `*instrument-code:user:modalys-pluck*`"},
                "from": {"type": "integer", "description": "First line to read (1-based); the start when left out"},
                "to": {"type": "integer", "description": "Last line to read; the end (up to a limit) when left out"}
            },
            "required": ["buffer"]
        }
    })
}

fn look_tool() -> Value {
    json!({
        "name": LOOK_TOOL,
        "description": "See the user's window as they see it now: their project, selection, open \
            tiles and installed packages (the headless copy `capture` draws has its own). Without \
            `buffer`: an image of the whole window and the buffers its tiles show. With `buffer`: \
            an image of that tile and the hooks that restyle what is in it (parts, theme slots, \
            building functions). Look first when the user refers to what is on their screen; it \
            changes nothing.",
        "input_schema": {
            "type": "object",
            "properties": {
                "buffer": {"type": "string", "description": "A buffer one of the user's tiles shows, e.g. `*fx*`"}
            }
        }
    })
}

fn what_draws_live_tool() -> Value {
    json!({
        "name": WHAT_DRAWS_LIVE_TOOL,
        "description": "What draws pixel (x, y) of `look`'s image of a tile of the user's window: the \
            widgets there, topmost first, each with the hooks that restyle it, least fragile \
            first: theme slots (override-theme-slot), its part (restyle), the function that built \
            it (override :around). Look at the tile first; it changes nothing.",
        "input_schema": {
            "type": "object",
            "properties": {
                "buffer": {"type": "string", "description": "The tile's buffer, as given to `look`"},
                "x": {"type": "integer", "description": "Pixel column in look's image"},
                "y": {"type": "integer", "description": "Pixel row in look's image"}
            },
            "required": ["buffer", "x", "y"]
        }
    })
}

fn keep_tool() -> Value {
    json!({
        "name": KEEP_TOOL,
        "description": "Save what you are trying (`try`) into the user's init.lisp, creating it if need \
            be, as the pane's Keep button does: use it when the user tells you to keep the change. \
            Returns what was kept, or why not.",
        "input_schema": {"type": "object", "properties": {}}
    })
}

fn try_tool() -> Value {
    json!({
        "name": TRY_TOOL,
        "description": "Evaluate forms in the user's running eseq, where they see the result at once: \
            the way to show a change to how the app looks or behaves (an `override` of a factory \
            function, a theme tweak) before anything is saved. The forms run as module `user.try`, \
            together with what earlier `try` calls left: a definition or override replaces the one \
            of the same name, other forms are added. Include the `(import …)` lines your forms \
            need. The pane then offers the user Keep, which adds the forms to their init.lisp (you \
            can do the same with `keep_tried` when they ask), and Revert, which removes user.try's \
            overrides. A failed try changes nothing and returns \
            the errors. Use `capture` on the headless app to check layouts first when unsure; this \
            tool returns no image.",
        "input_schema": {
            "type": "object",
            "properties": {
                "code": {"type": "string", "description": "One or more top-level forms"}
            },
            "required": ["code"]
        }
    })
}

/// Queue live tool `name` for the UI thread and wait for its answer, giving
/// up when the caller is cancelled or the app does not answer in time.
pub(super) fn call(context: &dyn LiveContext, name: &str, input: &Value) -> ToolResult {
    if context.client().is_some() && CHANGING_LIVE_TOOLS.contains(&name) && context.host().reach() == "suggest" {
        return ToolResult::error(
            "The user has set the agent pane to suggest only, so an attached agent may read and measure but not \
             run code in their app or edit what is open in it. Tell them what you would change.",
        );
    }
    let text = |key: &str| input[key].as_str().filter(|value| !value.trim().is_empty()).map(str::to_string);
    let action = match name {
        KEEP_TOOL => LiveAction::Keep,
        LOOK_TOOL => LiveAction::Look { buffer: text("buffer") },
        WHAT_DRAWS_LIVE_TOOL => match (text("buffer"), input["x"].as_f64(), input["y"].as_f64()) {
            (Some(buffer), Some(x), Some(y)) => LiveAction::WhatDraws { buffer, x: x as f32, y: y as f32 },
            _ => return ToolResult::error("`buffer`, `x` and `y` are required"),
        },
        READ_BUFFER_TOOL => match text("buffer") {
            Some(buffer) => {
                let line = |key: &str| input[key].as_u64().map(|line| line as usize);
                LiveAction::ReadBuffer { buffer, from: line("from"), to: line("to") }
            }
            None => return ToolResult::error("`buffer` is required"),
        },
        EDIT_DSP_TOOL => match (text("buffer"), text("form")) {
            (Some(buffer), Some(form)) => LiveAction::EditDsp { buffer, form, after: text("after") },
            _ => return ToolResult::error("`buffer` and `form` are required"),
        },
        READ_PATCH_TOOL => LiveAction::ReadPatch { buffer: text("buffer") },
        EDIT_PATCH_TOOL => {
            let forms = input["forms"].as_str().unwrap_or_default().to_string();
            let remove: Vec<String> = input["remove"]
                .as_array()
                .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            if forms.trim().is_empty() && remove.is_empty() {
                return ToolResult::error("`forms` and/or `remove` is required");
            }
            LiveAction::EditPatch { buffer: text("buffer"), forms, remove }
        }
        READ_UI_TOOL => LiveAction::ReadUi,
        EDIT_UI_TOOL => {
            let revert = input["revert"].as_bool().unwrap_or(false);
            let ui_source = text("ui_source");
            if !revert && ui_source.is_none() {
                return ToolResult::error("`ui_source` is required unless `revert` is true");
            }
            LiveAction::EditUi { ui_source, revert }
        }
        DGEN_VALUES_LIVE_TOOL => match text("buffer") {
            Some(buffer) => {
                let names = input["names"]
                    .as_array()
                    .map(|names| names.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default();
                let track = input["track"].as_u64().map(|track| track as usize);
                let inputs = input["inputs"]
                    .as_object()
                    .map(|inputs| inputs.iter().filter_map(|(name, value)| Some((name.clone(), value.as_f64()?))).collect())
                    .unwrap_or_default();
                LiveAction::DgenValues { buffer, names, track, inputs }
            }
            None => return ToolResult::error("`buffer` is required"),
        },
        VIEW_STATE_LIVE_TOOL => match text("buffer") {
            Some(buffer) => LiveAction::ViewState { buffer },
            None => return ToolResult::error("`buffer` is required"),
        },
        TRY_TOOL => match text("code") {
            Some(code) => LiveAction::Try(code),
            None => return ToolResult::error("`code` is required"),
        },
        _ => return ToolResult::error(format!("`{name}` is not a live tool")),
    };
    ask_as(context.host(), context.cancel(), context.client(), action)
}

/// Queue `action` for the UI thread, as the pane's agent, and wait for its
/// answer, as [`call`] does.
pub fn ask(host: &LiveHost, cancel: &AtomicBool, action: LiveAction) -> ToolResult {
    ask_as(host, cancel, None, action)
}

/// [`ask`], as outside client `client` (None: the pane's agent).
pub fn ask_as(host: &LiveHost, cancel: &AtomicBool, client: Option<&str>, action: LiveAction) -> ToolResult {
    ask_within(host, cancel, client, action, ANSWER_TIMEOUT)
}

/// [`ask_as`], giving up after `timeout` if the app has not started the call.
fn ask_within(host: &LiveHost, cancel: &AtomicBool, client: Option<&str>, action: LiveAction, timeout: Duration) -> ToolResult {
    let (reply, answer) = mpsc::channel();
    let state = Arc::new(AtomicU8::new(PENDING));
    let _stop_waiting = StopWaiting(Arc::clone(&state));
    host.push(LiveRequest { action, client: client.map(str::to_string), reply, state: Arc::clone(&state) });
    wait(&answer, &state, cancel, timeout, RUNNING_TIMEOUT)
}

/// Wait for the UI thread's answer. Cancelling or `timeout` gives up only
/// while the request is still queued; once the app has started it, the call
/// waits (up to `running_timeout` from the start) for the reply, so the agent
/// is never told a call failed that then takes effect.
fn wait(
    answer: &mpsc::Receiver<ToolResult>,
    state: &AtomicU8,
    cancel: &AtomicBool,
    timeout: Duration,
    running_timeout: Duration,
) -> ToolResult {
    let started = Instant::now();
    loop {
        match answer.recv_timeout(Duration::from_millis(100)) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Disconnected) => return ToolResult::error("The app dropped the request."),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        let waited = started.elapsed();
        if cancel.load(Ordering::Relaxed) && give_up(state) {
            return ToolResult::error("Stopped.");
        }
        if waited >= timeout && give_up(state) {
            return ToolResult::error("The app did not answer; it may be busy. Try again.");
        }
        if waited >= running_timeout {
            return ToolResult::error(
                "The app started this call but has not finished it; it may still take effect. Check before retrying.",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A caller with nothing but a host and a stop flag.
    struct Caller<'a>(&'a LiveHost, &'a AtomicBool);

    impl LiveContext for Caller<'_> {
        fn host(&self) -> &LiveHost {
            self.0
        }
        fn cancel(&self) -> &AtomicBool {
            self.1
        }
        fn renders_dir(&self) -> PathBuf {
            std::env::temp_dir()
        }
        fn changed(&self) {}
    }

    fn call(host: &LiveHost, cancel: &AtomicBool, name: &str, input: &Value) -> ToolResult {
        super::call(&Caller(host, cancel), name, input)
    }

    #[test]
    fn a_try_call_waits_for_the_app_to_answer() {
        let queue = std::sync::Arc::new(LiveHost::new());
        let app = {
            let queue = std::sync::Arc::clone(&queue);
            std::thread::spawn(move || loop {
                if let Some(request) = queue.take_requests().pop() {
                    let LiveAction::Try(code) = &request.action else { panic!("a try") };
                    let code = code.clone();
                    request.reply(Ok(format!("showing {code}")));
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            })
        };
        let result = call(&queue, &AtomicBool::new(false), TRY_TOOL, &json!({"code": "(def x 1)"}));
        app.join().unwrap();
        assert!(!result.is_error);
        assert_eq!(result.text(), "showing (def x 1)");
    }

    #[test]
    fn a_cancelled_turn_stops_waiting() {
        let queue = LiveHost::new();
        let result = call(&queue, &AtomicBool::new(true), TRY_TOOL, &json!({"code": "(def x 1)"}));
        assert!(result.is_error);
        assert_eq!(result.text(), "Stopped.");
        let left = queue.take_requests().pop().expect("the request stays queued");
        assert!(left.abandoned(), "the app must skip a request nobody waits for");
        assert!(call(&queue, &AtomicBool::new(false), TRY_TOOL, &json!({})).is_error, "no code is an error");
    }

    #[test]
    fn a_started_request_is_answered_past_the_timeout_and_cancel() {
        let (reply, answer) = mpsc::channel();
        let state = Arc::new(AtomicU8::new(PENDING));
        let request = LiveRequest { action: LiveAction::Keep, client: None, reply, state: Arc::clone(&state) };
        assert!(!request.abandoned(), "a pending request is claimed");
        assert!(!request.abandoned(), "claiming is idempotent");
        let app = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            request.reply(Ok("kept".into()));
        });
        let result = wait(&answer, &state, &AtomicBool::new(true), Duration::ZERO, Duration::from_secs(30));
        app.join().unwrap();
        assert!(!result.is_error, "a running request must not be reported as failed");
        assert_eq!(result.text(), "kept");
    }

    #[test]
    fn a_timed_out_request_is_skipped_by_the_app() {
        let (reply, answer) = mpsc::channel();
        let state = Arc::new(AtomicU8::new(PENDING));
        let request = LiveRequest { action: LiveAction::Keep, client: None, reply, state: Arc::clone(&state) };
        let result = wait(&answer, &state, &AtomicBool::new(false), Duration::ZERO, Duration::from_secs(30));
        assert_eq!(result.text(), "The app did not answer; it may be busy. Try again.");
        assert!(request.abandoned());
    }

    #[test]
    fn a_client_name_becomes_a_module_name_segment() {
        assert_eq!(client_key("claude-code"), "claude-code");
        assert_eq!(client_key("Claude Code (1.2)"), "claude-code-1-2");
        assert_eq!(client_key("  Codex  "), "codex");
        assert_eq!(client_key("3rd/party"), "client-3rd-party");
        assert_eq!(client_key(""), "outside");
        assert_eq!(client_key("../.."), "outside");
        assert!(client_key(&"x".repeat(100)).len() <= 32);
    }

    #[test]
    fn an_outside_client_runs_no_code_while_the_user_allows_no_changes() {
        struct Outside<'a>(&'a LiveHost, AtomicBool);
        impl LiveContext for Outside<'_> {
            fn host(&self) -> &LiveHost {
                self.0
            }
            fn cancel(&self) -> &AtomicBool {
                &self.1
            }
            fn renders_dir(&self) -> PathBuf {
                std::env::temp_dir()
            }
            fn client(&self) -> Option<&str> {
                Some("codex")
            }
            fn changed(&self) {}
        }
        let queue = LiveHost::new();
        assert!(!queue.served(), "nothing has taken its calls yet");
        *lock(&queue.reach) = "suggest".to_string();
        let outside = Outside(&queue, AtomicBool::new(true));
        for tool in [TRY_TOOL, KEEP_TOOL, EDIT_DSP_TOOL, EDIT_PATCH_TOOL, EDIT_UI_TOOL] {
            let refused = super::call(&outside, tool, &json!({ "code": "(def a () 1)" }));
            assert!(refused.is_error && refused.content[0]["text"].as_str().unwrap().contains("suggest only"), "{tool}");
        }
        assert!(queue.take_requests().is_empty(), "a refused call is not queued");
        assert!(queue.served());
        // Reading is not a change, and the pane's own agent is as before.
        let _ = super::call(&outside, READ_BUFFER_TOOL, &json!({ "buffer": "*scratch*" }));
        let _ = call(&queue, &AtomicBool::new(true), TRY_TOOL, &json!({ "code": "(def a () 1)" }));
        assert_eq!(queue.take_requests().len(), 2);
        // Above suggest the outside client may try.
        *lock(&queue.reach) = "mix".to_string();
        let _ = super::call(&outside, TRY_TOOL, &json!({ "code": "(def a () 1)" }));
        assert_eq!(queue.take_requests().len(), 1);
    }

    #[test]
    fn only_the_latest_outside_clients_changes_are_kept_and_a_new_conversation_forgets_them() {
        let queue = LiveHost::new();
        let (input, answer) = (json!({ "track": 4 }), json!({ "on": "track 4 (Kick)", "volume_db": -9.0, "was": -12.0 }));
        for client in 0..MAX_OUTSIDE_CLIENTS + 3 {
            queue.record_change(Some(&format!("client-{client}")), super::super::project_tools::SET_VOLUME_TOOL, &input, &answer);
        }
        let kept = queue.outside_mix_changes();
        assert_eq!(kept.len(), MAX_OUTSIDE_CLIENTS);
        assert_eq!(kept[0].0, "client-3", "the oldest were dropped");
        queue.clear_outside_changes();
        assert!(queue.outside_mix_changes().is_empty());
    }

    #[test]
    fn a_call_carries_its_client_and_its_changes_are_kept_apart() {
        struct Named<'a>(&'a LiveHost, AtomicBool);
        impl LiveContext for Named<'_> {
            fn host(&self) -> &LiveHost {
                self.0
            }
            fn cancel(&self) -> &AtomicBool {
                &self.1
            }
            fn renders_dir(&self) -> PathBuf {
                std::env::temp_dir()
            }
            fn client(&self) -> Option<&str> {
                Some("codex")
            }
            fn changed(&self) {}
        }
        let queue = LiveHost::new();
        let _ = super::call(&Named(&queue, AtomicBool::new(true)), KEEP_TOOL, &json!({}));
        let _ = call(&queue, &AtomicBool::new(true), KEEP_TOOL, &json!({}));
        let from: Vec<Option<String>> = queue.take_requests().iter().map(|request| request.client().map(str::to_string)).collect();
        assert_eq!(from, [Some("codex".to_string()), None]);

        let (input, answer) = (json!({ "track": 4 }), json!({ "on": "track 4 (Kick)", "volume_db": -9.0, "was": -12.0 }));
        assert!(queue.record_change(Some("codex"), super::super::project_tools::SET_VOLUME_TOOL, &input, &answer));
        assert!(lock(&queue.mix_changes).list().is_empty(), "the pane's agent changed nothing");
        let outside = queue.outside_mix_changes();
        assert_eq!(outside.len(), 1);
        assert_eq!((outside[0].0.as_str(), outside[0].1.len()), ("codex", 1));
    }

    #[test]
    fn a_queued_call_wakes_the_app_while_a_waker_is_set() {
        let queue = LiveHost::new();
        let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&woken);
        queue.set_waker(Some(Box::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        })));
        let _ = ask(&queue, &AtomicBool::new(true), LiveAction::Keep);
        assert_eq!(woken.load(Ordering::Relaxed), 1);
        queue.set_waker(None);
        let _ = ask(&queue, &AtomicBool::new(true), LiveAction::Keep);
        assert_eq!(woken.load(Ordering::Relaxed), 1, "no waker, no wake");
    }

    #[test]
    fn the_process_host_is_one_queue_that_hands_each_call_over_once() {
        assert!(std::ptr::eq(host(), host()));
        let queue = LiveHost::new();
        let caller = |code: &'static str| {
            let _ = ask(&queue, &AtomicBool::new(true), LiveAction::Try(code.into()));
        };
        caller("first");
        caller("second");
        let taken: Vec<String> = queue
            .take_requests()
            .into_iter()
            .map(|request| match request.action {
                LiveAction::Try(code) => code,
                _ => panic!("a try"),
            })
            .collect();
        assert_eq!(taken, ["first", "second"], "oldest first");
        assert!(queue.take_requests().is_empty(), "a taken call is not handed over again");
    }

    #[test]
    fn read_patch_and_edit_patch_are_live_tools_with_expected_payloads() {
        assert!(is_live_tool(READ_PATCH_TOOL));
        assert!(is_live_tool(EDIT_PATCH_TOOL));
        assert!(tools().iter().any(|t| t["name"] == READ_PATCH_TOOL));
        assert!(tools().iter().any(|t| t["name"] == EDIT_PATCH_TOOL));

        let queue = std::sync::Arc::new(LiveHost::new());
        // Empty edit_patch (no forms and no remove) fails before queuing.
        let empty = call(&queue, &AtomicBool::new(false), EDIT_PATCH_TOOL, &json!({}));
        assert!(empty.is_error);

        let app = {
            let queue = std::sync::Arc::clone(&queue);
            std::thread::spawn(move || loop {
                if let Some(request) = queue.take_requests().pop() {
                    let LiveAction::EditPatch { buffer, forms, remove } = &request.action else {
                        panic!("expected EditPatch");
                    };
                    assert_eq!(buffer.as_deref(), Some("*instrument-patcher:test*"));
                    assert_eq!(forms, "(def y (* x 2))");
                    assert_eq!(remove, &vec!["old".to_string()]);
                    request.reply(Ok("ok".into()));
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            })
        };
        let result = call(
            &queue,
            &AtomicBool::new(false),
            EDIT_PATCH_TOOL,
            &json!({
                "buffer": "*instrument-patcher:test*",
                "forms": "(def y (* x 2))",
                "remove": ["old"]
            }),
        );
        app.join().unwrap();
        assert!(!result.is_error);
        assert_eq!(result.text(), "ok");
    }

    #[test]
    fn read_ui_and_edit_ui_are_live_tools_with_expected_payloads() {
        assert!(is_live_tool(READ_UI_TOOL));
        assert!(is_live_tool(EDIT_UI_TOOL));
        assert!(tools().iter().any(|t| t["name"] == READ_UI_TOOL));
        assert!(tools().iter().any(|t| t["name"] == EDIT_UI_TOOL));

        let queue = std::sync::Arc::new(LiveHost::new());
        // Empty edit_ui (no ui_source and revert != true) fails before queuing.
        let empty = call(&queue, &AtomicBool::new(false), EDIT_UI_TOOL, &json!({}));
        assert!(empty.is_error);

        let app = {
            let queue = std::sync::Arc::clone(&queue);
            std::thread::spawn(move || loop {
                if let Some(request) = queue.take_requests().pop() {
                    let LiveAction::EditUi { ui_source, revert } = &request.action else {
                        panic!("expected EditUi");
                    };
                    assert_eq!(ui_source.as_deref(), Some("(defsynth-ui (label \"hi\"))"));
                    assert!(!revert);
                    request.reply(Ok("live".into()));
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            })
        };
        let result = call(
            &queue,
            &AtomicBool::new(false),
            EDIT_UI_TOOL,
            &json!({ "ui_source": "(defsynth-ui (label \"hi\"))" }),
        );
        app.join().unwrap();
        assert!(!result.is_error);
        assert_eq!(result.text(), "live");

        // revert: true succeeds without ui_source.
        let app = {
            let queue = std::sync::Arc::clone(&queue);
            std::thread::spawn(move || loop {
                if let Some(request) = queue.take_requests().pop() {
                    let LiveAction::EditUi { ui_source, revert } = &request.action else {
                        panic!("expected EditUi revert");
                    };
                    assert!(ui_source.is_none());
                    assert!(*revert);
                    request.reply(Ok("reverted".into()));
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            })
        };
        let result = call(
            &queue,
            &AtomicBool::new(false),
            EDIT_UI_TOOL,
            &json!({ "revert": true }),
        );
        app.join().unwrap();
        assert!(!result.is_error);
        assert_eq!(result.text(), "reverted");
    }
}
