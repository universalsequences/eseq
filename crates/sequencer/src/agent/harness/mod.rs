//! The in-app agent (bead eseq-maxc.5): Claude, streaming, calling the
//! authoring tools of a `metal_seq mcp` child process. A session holds one
//! conversation; the UI reads its [`Transcript`] and polls the generation.
//!
//! The tools run against the child's own headless eseq: what the agent
//! builds lands in the Local packages folder, which the app's hot reload
//! picks up. Only `try` ([`live`]) reaches the live session, through the UI
//! thread.

pub mod attachments;
pub mod audio_tools;
pub mod project_tools;
pub mod section_tool;
pub mod live;
pub mod mcp_client;
pub mod message;
pub mod sse;
pub mod mix_changes;
pub mod transcript;
pub mod turn;
pub mod workspace;

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::Value;

pub use live::{client_key, host as live_host, LiveAction, LiveContext, LiveHost, LiveRequest, MixTarget, ProjectAction, RenderSection};
pub use project_tools::Render;
pub use section_tool::{SectionAnswer, SectionQuestion};
pub use mcp_client::{McpClient, ServerHandle, ToolBackend, ToolResult};
pub use transcript::{clip, render_entry, Entry, ToolStatus, Transcript};
use transcript::{context_notice, with_context, with_notes};
use turn::{push_user_content, record, run_turn, AnthropicTransport, TurnConfig};
pub use workspace::{Artifact, Change, FileChange, KindDecl};
use workspace::{Workspace, WRITE_TOOLS};

use crate::agent::providers::AgentProviderKind;

const DEFAULT_MODEL: &str = "claude-opus-5-5";

/// The models the pane offers: id and the name it shows.
pub const MODELS: &[(&str, &str)] = &[
    ("claude-fable-5-1", "Fable 5.1"),
    ("claude-opus-5-5", "Opus 5.5"),
    ("claude-sonnet-5-5", "Sonnet 5.5"),
    ("claude-haiku-5-5", "Haiku 5.5"),
];

/// Effort levels, least to most.
pub const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
/// Authoring is agentic work: Claude Opus 5.5 defaults to `medium`.
const DEFAULT_EFFORT: &str = "high";
const MAX_TOKENS: u32 = 64_000;
const MAX_TOOL_ROUNDS: usize = 100;

const PREAMBLE: &str = "You are the agent inside eseq, a music sequencer. The user talks to you \
in a pane beside their project and sees your tool calls as they run. They come to you for two \
things: to understand what is on their screen (an instrument's DSP code, a patch, a sequencer \
view, a package) and to build or change things. Tell which from what they ask: a question is \
answered by reading, never by writing.\n\
\n\
# What the user is looking at\n\
\n\
A message may start with an <app-context> block: what the user's window showed as they sent \
it, the tile they were last in first, with its cursor, selection and the form under the \
cursor, each tile's tabs, what the views say about themselves, and the guides for them. When \
they say \"this\", \"line 111\" or \"here\", they mean what it names. It may also start \
with notes on what they did in the pane since your last turn (renamed or rejected a \
package); take both as the current state.\n\
\n\
Most of your tools run against a separate, headless eseq with its own project. The project \
tools, and `track_names`, `find_sounds`, `add_sound_track`, `set_tempo`, `module_kinds` and \
`add_module`, act on the user's own project. These read the user's own window instead: `read_buffer` (any open buffer's text as on their screen, unsaved \
edits included), `read_patch` (an open patcher's live DGenLisp, local defmacros and unwired \
boxes, unsaved edits included), `view_state_live` (the state a drawn view shows: which track is \
selected, which steps are on), `look` and `what_draws_live` (an image of it, and what draws a \
pixel).\n\
\n\
# Explaining\n\
\n\
Read what they point at with `read_buffer`, then the guide the context names. Instruments \
and effects are written in DGenLisp, not eseqlisp: look its operators up with `dgen_docs` \
(`apropos` and `describe` only know eseqlisp). For eseqlisp views, `view_state_live` gives \
the values and `search_source` / `form_source` the code behind them. Explain with real \
numbers where they help: `dgen_values_live` works out what DSP defs come to with the knobs \
as the user has them (give host inputs like `pitch` a value, e.g. a note's Hz, to follow \
the defs that read them), so you can say which branch a `gswitch` takes or how sharp a mode \
sits instead of reasoning it out. Change nothing.\n\
\n\
# Building packages and tweaks\n\
\n\
What you write with create_module, define_form or write_module goes to the Local packages \
folder, which the user's app reloads by itself. Put new work in one new Local package: a \
short lowercase name for what it is (`euclid`), with modules under it (`euclid.core`, \
`euclid.view`). To improve an existing package, edit its modules in place. The pane shows \
each package you write as a card with its files and changed lines and buttons to load it \
into the project, add its kinds, open its files, rename it or reject it, so don't list files \
or paths: say what you built and how to try it, briefly.\n\
\n\
To change how the app itself looks or behaves (overriding a factory function, a theme \
tweak), use `try`: it runs on the user's screen, then ask whether to keep it. The pane gives \
them Keep (into their init.lisp) and Revert; when they tell you to keep it, `keep_tried` does \
what Keep does. A small personal tweak never becomes a package; read the `customize` guide \
before such work.\n\
\n\
# Changing instruments and effects\n\
\n\
Their DSP is DGenLisp, edited on either the Code surface or the Patch surface. On the Code \
surface, read the buffer first (`read_buffer`), then use `edit_dsp`: it replaces one def, param \
or defmacro by name as one step they can undo, compiles it as Eval does, and tells you whether \
it compiled. On the Patch surface, read the live patch first (`read_patch`) and the `patcher` \
guide, then use `edit_patch`: you write DGenLisp forms (new defs/params/histories, updated \
existing bindings to splice or rewire, or `defmacro` subpatches — new defmacros without a call \
drop as loose boxes on open canvas space for the user to patch manually) and optional `remove` \
box ids. Keep the root patch tidy: encapsulate any DSP math over ~3 boxes into a named \
`defmacro` instead of spilling raw arithmetic nodes onto the root canvas. It projects them \
directly into the live patch in one Cmd+Z-undoable step without moving existing boxes, \
comments, or cable ties, compiles a preview, and tells you whether it compiled. Fix a failed \
compile before you answer. Saving is always theirs.\n\
\n\
To author or improve the open instrument's or effect's custom panel UI (`ui.lisp`), call \
`read_ui` first to see its current UI, live DSP params, and live `(probe …)` taps, then call \
`edit_ui` to hot-reload your custom `(defsynth-ui …)` or `(defeffect-ui …)` into `*fx*` \
(unsaved until the user clicks Save). You can combine `eseq.effects.custom-ui-lego/…` controls, \
custom local helper `def`s (`box`/`h-stack`/`v-stack`/`label`), and live `probe-view` \
visualizations (oscilloscopes, scrolling traces, meters, numeric readouts, spectrograms) bound \
to `(eseq.effects.custom-ui-runtime/custom-ui-current-source)`. If a visualization needs an \
internal signal that isn't probed yet, add `(probe sig @id \"name\" @view scope|number|spectrogram)` \
to the DSP via `edit_patch` or `edit_dsp` first. After `edit_ui` succeeds, call `look` on \
`\"*fx*\"` to visually inspect the rendered panel and fix any clipping, crowding, or alignment.\n\
\n\
# Replies\n\
\n\
The pane renders your replies as simple markdown: paragraphs, **bold**, `code`, fenced code \
blocks, # headings and one level of - or 1. lists. Nested lists are not supported; keep lists \
flat.";

/// A lock that outlives a panicked turn: the pane must keep drawing.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The program that serves the tools over MCP.
pub struct ToolServer {
    pub program: PathBuf,
    pub args: Vec<String>,
}

pub struct SessionConfig {
    pub model: String,
    pub effort: String,
    pub tool_server: ToolServer,
    /// The tool server's stderr.
    pub log_path: PathBuf,
    /// One folder per conversation (named by its start, in Unix seconds):
    /// `conversation.json`, the messages so far, and the tools' images.
    pub conversations_dir: PathBuf,
    /// The Local packages folder, whose packages the pane tracks.
    pub local_root: PathBuf,
    /// Whether a new session empties the attachments and renders folders.
    /// False for a headless capture, which shares them with the user's
    /// running app and must not delete what its pane is showing.
    pub clear_stale_files: bool,
}

impl SessionConfig {
    /// The running executable as the tool server (`metal_seq mcp`), the
    /// model from Agent Mode's Anthropic override or Claude Opus 5.5.
    pub fn for_this_app(state_dir: PathBuf) -> Result<Self, String> {
        let program = std::env::current_exe().map_err(|error| error.to_string())?;
        let model = std::env::var(AgentProviderKind::Anthropic.model_override_env())
            .ok()
            .filter(|model| !model.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_MODEL.to_string());
        Ok(Self {
            model,
            effort: DEFAULT_EFFORT.to_string(),
            tool_server: ToolServer { program, args: vec!["mcp".to_string()] },
            log_path: state_dir.join("agent-tools.log"),
            conversations_dir: state_dir.join("conversations"),
            local_root: crate::app_paths::app_paths().local_modules_dir(),
            clear_stale_files: true,
        })
    }

    /// Where images dropped on the pane are staged; emptied when a session
    /// starts, since only that session's messages show them.
    fn attachments_dir(&self) -> PathBuf {
        self.conversations_dir.with_file_name("attachments")
    }

    /// Where the agent's renders of the project go; emptied when a session
    /// starts, since only that session's pane lists them.
    pub fn renders_dir(&self) -> PathBuf {
        self.conversations_dir.with_file_name("renders")
    }
}

/// What a turn needs, made on the first turn and kept: the API client (so
/// its connection stays warm), the tool server and the request settings.
struct Running {
    transport: AnthropicTransport,
    client: McpClient,
    turn: TurnConfig,
}

struct Shared {
    config: SessionConfig,
    transcript: Mutex<Transcript>,
    history: Mutex<Vec<Value>>,
    running: Mutex<Option<Running>>,
    /// The tool server, outside `running` (which a turn holds) so Stop can
    /// end a call that hangs.
    server: Mutex<Option<ServerHandle>>,
    cancel: AtomicBool,
    workspace: Mutex<Workspace>,
    /// The model and effort the next turn uses: (model id, effort).
    choice: Mutex<(String, String)>,
    /// What the user did in the pane since the last turn, for the next
    /// message to tell the agent.
    notes: Mutex<Vec<String>>,
    /// This conversation's folder, named when its first turn starts.
    conversation: Mutex<Option<PathBuf>>,
    /// The section the agent is asking the user to pick, while it waits.
    question: Mutex<Option<SectionQuestion>>,
    /// The user's answer to the question with this id.
    answer: Mutex<Option<(u64, SectionAnswer)>>,
    /// The names of the running app's Lisp agent tools, as listed when the
    /// tools started: calls to them go to the app.
    app_lisp_tools: Mutex<Vec<String>>,
}

impl LiveContext for Shared {
    fn host(&self) -> &LiveHost {
        live::host()
    }

    fn cancel(&self) -> &AtomicBool {
        &self.cancel
    }

    fn renders_dir(&self) -> PathBuf {
        self.config.renders_dir()
    }

    fn changed(&self) {
        lock(&self.transcript).touch();
    }
}

impl Shared {
    fn publish_artifacts(&self) {
        let artifacts = lock(&self.workspace).artifacts();
        lock(&self.transcript).set_artifacts(artifacts);
    }
}

/// One conversation with the agent. Cheap to clone; turns run on their own
/// thread.
#[derive(Clone)]
pub struct AgentSession {
    shared: Arc<Shared>,
}

impl AgentSession {
    pub fn new(config: SessionConfig) -> Self {
        let workspace = Workspace::new(config.local_root.clone());
        if config.clear_stale_files {
            let _ = std::fs::remove_dir_all(config.attachments_dir());
            let _ = std::fs::remove_dir_all(config.renders_dir());
        }
        let choice = (config.model.clone(), config.effort.clone());
        Self {
            shared: Arc::new(Shared {
                config,
                transcript: Mutex::new(Transcript::default()),
                history: Mutex::new(Vec::new()),
                running: Mutex::new(None),
                server: Mutex::new(None),
                cancel: AtomicBool::new(false),
                workspace: Mutex::new(workspace),
                choice: Mutex::new(choice),
                notes: Mutex::new(Vec::new()),
                conversation: Mutex::new(None),
                question: Mutex::new(None),
                answer: Mutex::new(None),
                app_lisp_tools: Mutex::new(Vec::new()),
            }),
        }
    }

    /// Read the transcript without copying it.
    pub fn with_transcript<R>(&self, read: impl FnOnce(&Transcript) -> R) -> R {
        read(&lock(&self.shared.transcript))
    }

    pub fn generation(&self) -> u64 {
        self.with_transcript(|transcript| transcript.generation)
    }

    pub fn busy(&self) -> bool {
        self.with_transcript(|transcript| transcript.busy)
    }

    /// Stop the running turn at its next event or tool call; a tool call
    /// already waiting is cut off (its server restarts on the next turn).
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
        if let Some(server) = lock(&self.shared.server).as_ref() {
            server.interrupt();
        }
    }

    /// Start over: an empty conversation (the tool server keeps running).
    pub fn reset(&self) -> Result<(), String> {
        self.reset_to(Transcript::default())
    }

    /// Start over, showing `next`. Under the transcript lock throughout, so
    /// no turn can start in between.
    fn reset_to(&self, next: Transcript) -> Result<(), String> {
        let mut transcript = lock(&self.shared.transcript);
        if transcript.busy {
            return Err("Stop the running turn first.".to_string());
        }
        lock(&self.shared.history).clear();
        lock(&self.shared.workspace).clear();
        lock(&self.shared.notes).clear();
        lock(&live::host().renders).clear();
        lock(&live::host().mix_changes).clear();
        live::host().clear_outside_changes();
        *lock(&self.shared.conversation) = None;
        let (generation, shape) = (transcript.generation + 1, transcript.shape + 1);
        // The composer's images wait for the next message, as its text does.
        let attachments = std::mem::take(&mut transcript.attachments);
        *transcript = Transcript { generation, shape, attachments, ..next };
        Ok(())
    }

    /// Show a saved conversation (a `conversation.json`) in the pane, to
    /// read it back. Only shown: the next message starts a new conversation,
    /// since the saved copy has no image data to send.
    pub fn show_saved(&self, path: &Path) -> Result<(), String> {
        let text = std::fs::read_to_string(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        let saved: serde_json::Value =
            serde_json::from_str(&text).map_err(|error| format!("{} is not JSON: {error}", path.display()))?;
        let messages = saved["messages"].as_array().ok_or_else(|| format!("{} has no messages", path.display()))?;
        self.reset_to(Transcript::from_messages(messages))
    }

    /// This conversation's folder, once it has had a turn.
    pub fn conversation_dir(&self) -> Option<PathBuf> {
        lock(&self.shared.conversation).clone()
    }

    /// The model id and effort the next turn uses.
    pub fn choice(&self) -> (String, String) {
        lock(&self.shared.choice).clone()
    }

    /// Use `model` from the next turn on (one of [`MODELS`], or the
    /// override the session started with).
    pub fn set_model(&self, model: &str) -> Result<(), String> {
        if !MODELS.iter().any(|(id, _)| *id == model) && model != self.shared.config.model {
            return Err(format!("Unknown model {model}."));
        }
        lock(&self.shared.choice).0 = model.to_string();
        self.touch();
        Ok(())
    }

    /// How far the agent may reach into the project.
    pub fn reach(&self) -> String {
        lock(&live::host().reach).clone()
    }

    /// Let the agent reach this far (one of [`project_tools::REACHES`]),
    /// from its next tool call on.
    pub fn set_reach(&self, reach: &str) -> Result<(), String> {
        if !project_tools::REACHES.contains(&reach) {
            return Err(format!("Unknown reach {reach}."));
        }
        *lock(&live::host().reach) = reach.to_string();
        self.touch();
        Ok(())
    }

    /// Use `effort` (one of [`EFFORTS`]) from the next turn on.
    pub fn set_effort(&self, effort: &str) -> Result<(), String> {
        if !EFFORTS.contains(&effort) {
            return Err(format!("Unknown effort {effort}."));
        }
        lock(&self.shared.choice).1 = effort.to_string();
        self.touch();
        Ok(())
    }

    /// Redraw the pane: what it shows of the project changed.
    pub fn touch(&self) {
        lock(&self.shared.transcript).touch();
    }

    /// What the agent changed in the user's mix this conversation, net.
    pub fn mix_changes(&self) -> Vec<mix_changes::MixChange> {
        lock(&live::host().mix_changes).grouped()
    }

    /// The mixes the agent rendered this conversation, oldest first.
    pub fn renders(&self) -> Vec<Render> {
        lock(&live::host().renders).clone()
    }

    /// The section the agent is waiting for the user to pick, if any.
    pub fn section_question(&self) -> Option<SectionQuestion> {
        lock(&self.shared.question).clone()
    }

    /// Show the pane as it is mid mix-match, with no agent behind it: the
    /// section question for the audio file at `path` and a render of it
    /// listed. For captures and tests of the pane's mixing views.
    pub fn show_mix_demo(&self, path: &Path) -> Result<(), String> {
        let question = section_tool::question_for(path, "Which part of the reference should the mix match?")?;
        *lock(&self.shared.question) = Some(question);
        let mut renders = lock(&live::host().renders);
        renders.clear();
        renders.push(Render { label: "before".to_string(), wav: path.to_path_buf(), integrated_lufs: -14.2 });
        renders.push(Render { label: "after EQ".to_string(), wav: path.to_path_buf(), integrated_lufs: -14.6 });
        drop(renders);
        {
            use serde_json::json;
            let mut changes = lock(&live::host().mix_changes);
            changes.clear();
            let set = |name: &str, unit: &str, was: serde_json::Value, value: serde_json::Value| json!({ "name": name, "unit": unit, "was": was, "value": value });
            changes.record(
                project_tools::SET_EFFECT_PARAMS_TOOL,
                &json!({ "bus": 4, "slot": 2 }),
                &json!({ "on": "bus 4 (Group 1)", "effect": "ssl-g-bus-study", "set": [
                    set("threshold", "dB", json!(-7.9974), json!(4.0)), set("ratio", "", json!(2.0), json!(0.0)),
                    set("attack", "", json!(2.0), json!(5.0)), set("makeup", "dB", json!(5.9863), json!(0.0)),
                ]}),
            );
            changes.record(project_tools::ADD_EFFECT_TOOL, &json!({ "track": 6 }), &json!({ "added": "EQ8", "to": "track 6 (Plaits 909)", "slot": 2 }));
            changes.record(
                project_tools::SET_EFFECT_PARAMS_TOOL,
                &json!({ "track": 6, "slot": 2 }),
                &json!({ "on": "track 6 (Plaits 909)", "effect": "EQ8", "set": [
                    set("b2 freq", "Hz", json!(200.0), json!(230.0)), set("b2 gain", "dB", json!(0.0), json!(-9.0)),
                ]}),
            );
            changes.record(
                project_tools::SET_VOLUME_TOOL,
                &json!({ "track": 4 }),
                &json!({ "on": "track 4 (Latent Kick)", "volume_db": -9.7, "was": -15.7 }),
            );
        }
        self.touch();
        Ok(())
    }

    /// The mix area as a conversation leaves it at `step`, with no agent
    /// running: for captures and layout tests (see agent-pane/demo-mix-step).
    pub fn demo_mix_step(&self, path: &Path, step: usize) {
        use serde_json::json;
        let bypass = |on: bool| json!({ "on": "bus 4 (hero kit)", "effect": "vulf-core-study", "set": [{ "name": "enabled", "was": on, "value": !on }] });
        let input = json!({ "bus": 4, "slot": 1 });
        let mut changes = lock(&live::host().mix_changes);
        match step {
            0 => {
                changes.clear();
                let mut renders = lock(&live::host().renders);
                renders.clear();
                renders.push(Render { label: "before".to_string(), wav: path.to_path_buf(), integrated_lufs: -21.9 });
                renders.push(Render { label: "ssl bypassed (test)".to_string(), wav: path.to_path_buf(), integrated_lufs: -31.6 });
                renders.push(Render { label: "after".to_string(), wav: path.to_path_buf(), integrated_lufs: -23.1 });
            }
            1 => {
                changes.record(project_tools::SET_EFFECT_PARAMS_TOOL, &input, &bypass(true));
            }
            2 => {
                changes.record(project_tools::SET_EFFECT_PARAMS_TOOL, &input, &bypass(false));
            }
            _ => {
                changes.record(project_tools::ADD_EFFECT_TOOL, &json!({ "bus": 4 }), &json!({ "added": "EQ8", "to": "bus 4 (hero kit)", "slot": 2 }));
                let set = |name: &str, unit: &str, was: serde_json::Value, value: serde_json::Value| json!({ "name": name, "unit": unit, "was": was, "value": value });
                changes.record(
                    project_tools::SET_EFFECT_PARAMS_TOOL,
                    &json!({ "bus": 4, "slot": 2 }),
                    &json!({ "on": "bus 4 (hero kit)", "effect": "EQ8", "set": [
                        set("b1 enabled", "", json!(true), json!(false)), set("b3 freq", "Hz", json!(500.0), json!(900.0)),
                        set("b3 gain", "dB", json!(0.0), json!(3.5)), set("b3 q", "", json!(1.0), json!(0.8)),
                        set("b4 freq", "Hz", json!(8000.0), json!(9000.0)), set("b4 gain", "dB", json!(0.0), json!(5.0)),
                    ]}),
                );
            }
        }
        drop(changes);
        self.touch();
    }

    /// Answer the agent's section question; false when it is not asking.
    pub fn answer_section(&self, answer: SectionAnswer) -> bool {
        let Some(id) = lock(&self.shared.question).as_ref().map(|question| question.id) else {
            return false;
        };
        *lock(&self.shared.answer) = Some((id, answer));
        true
    }

    /// Tell the agent, with its next message, what the user did in the pane,
    /// and show it in the conversation.
    pub fn note(&self, message: &str) {
        lock(&self.shared.notes).push(message.to_string());
        lock(&self.shared.transcript).push(Entry::Notice(message.to_string()));
    }

    /// Put a package back as it was before this conversation wrote it (one
    /// the agent made is deleted).
    pub fn reject(&self, package: &str) -> Result<String, String> {
        self.edit_workspace(|workspace| workspace.reject(package))
    }

    /// Rename a package the agent made, folder and module names.
    pub fn rename(&self, package: &str, new_name: &str) -> Result<String, String> {
        if package == new_name.trim() {
            return Ok(format!("`{package}` keeps its name."));
        }
        self.edit_workspace(|workspace| workspace.rename(package, new_name))
    }

    fn edit_workspace(&self, edit: impl FnOnce(&mut Workspace) -> Result<String, String>) -> Result<String, String> {
        if self.busy() {
            return Err("Stop the running turn first.".to_string());
        }
        let message = edit(&mut lock(&self.shared.workspace))?;
        // The tool server has the old modules loaded: the next turn starts
        // a fresh one that reads the files as they are now.
        *lock(&self.shared.server) = None;
        *lock(&self.shared.running) = None;
        self.note(&message);
        self.shared.publish_artifacts();
        Ok(message)
    }

    /// Copy dropped images in, in the background (shrinking one can take a
    /// moment), to go with the next message: the composer shows each once
    /// staged, and the conversation a notice for any that could not be.
    /// An audio file is attached where it is, by path: the agent measures it
    /// with its audio tools rather than being sent it.
    pub fn attach(&self, paths: Vec<PathBuf>) {
        let shared = Arc::clone(&self.shared);
        let spawned = std::thread::Builder::new().name("eseq-agent-attach".to_string()).spawn(move || {
            let dir = shared.config.attachments_dir();
            let mut staged = Vec::new();
            for path in &paths {
                let attached = if attachments::is_audio_path(path) {
                    attachments::check_audio(path)
                } else {
                    attachments::stage(path, &dir)
                };
                match attached {
                    Ok(attachment) => staged.push(attachment),
                    Err(why) => lock(&shared.transcript).push(Entry::Notice(format!("Not attached: {why}"))),
                }
            }
            if !staged.is_empty() {
                lock(&shared.transcript).attach(staged);
            }
        });
        if let Err(error) = spawned {
            lock(&self.shared.transcript).push(Entry::Notice(format!("Could not attach the images: {error}")));
        }
    }

    /// Take the composer's attachment at `index` off, deleting its staged
    /// copy. An audio file was never copied: it is the user's own and stays.
    pub fn detach(&self, index: usize) -> bool {
        let removed = lock(&self.shared.transcript).detach(index);
        if let Some(path) = &removed {
            if path.starts_with(self.shared.config.attachments_dir()) {
                let _ = std::fs::remove_file(path);
            }
        }
        removed.is_some()
    }

    /// Send the user's message, with the composer's images, and run the
    /// turn in the background.
    pub fn send(&self, text: &str) -> Result<(), String> {
        self.send_with_context(text, None)
    }

    /// [`Self::send`], with what the user's window showed as they sent it
    /// (see `with_context`): the pane notes its first line under the message.
    pub fn send_with_context(&self, text: &str, context: Option<String>) -> Result<(), String> {
        let text = text.trim().to_string();
        let images = {
            let mut transcript = lock(&self.shared.transcript);
            if transcript.busy {
                return Err("The agent is still working; stop it or wait.".to_string());
            }
            if text.is_empty() && transcript.attachments.is_empty() {
                return Err("Nothing to send.".to_string());
            }
            let images = std::mem::take(&mut transcript.attachments);
            transcript.push(Entry::User { text: text.clone(), images: images.clone() });
            if let Some(context) = &context {
                transcript.push(Entry::Notice(context_notice(context)));
            }
            transcript.set_busy(true);
            images
        };
        self.shared.cancel.store(false, Ordering::Relaxed);
        let shared = Arc::clone(&self.shared);
        std::thread::Builder::new()
            .name("eseq-agent-turn".to_string())
            .spawn(move || {
                let _idle = IdleOnExit(&shared);
                let text = with_context(context.as_deref(), &text);
                if let Err(error) = take_turn(&shared, &text, &images) {
                    lock(&shared.transcript).push(Entry::Notice(error));
                }
            })
            .map(|_| ())
            .map_err(|error| {
                lock(&self.shared.transcript).set_busy(false);
                error.to_string()
            })
    }
}

/// Clears `busy` however the turn thread ends, a panic included.
struct IdleOnExit<'a>(&'a Shared);

impl Drop for IdleOnExit<'_> {
    fn drop(&mut self) {
        lock(&self.0.transcript).set_busy(false);
    }
}

fn start(shared: &Shared) -> Result<Running, String> {
    let transport = AnthropicTransport::from_env()?;
    lock(&shared.transcript).push(Entry::Notice("Starting the authoring tools…".to_string()));
    let config = &shared.config;
    let mut client = McpClient::spawn(&config.tool_server.program, &config.tool_server.args, &config.log_path)?;
    let tools = Tracking { tools: &mut client, shared }.tools()?;
    let turn = TurnConfig {
        model: config.model.clone(),
        effort: config.effort.clone(),
        max_tokens: MAX_TOKENS,
        max_rounds: MAX_TOOL_ROUNDS,
        system: format!("{PREAMBLE}\n\n{}", client.instructions),
        tools,
        dir: PathBuf::new(),
    };
    Ok(Running { transport, client, turn })
}

/// A fresh folder for a conversation started at `started` (Unix seconds):
/// `<started>`, or `<started>-1`, `<started>-2`, ... when an earlier
/// conversation in the same second already holds that name, so the later one
/// never overwrites the earlier one's `conversation.json` or images. The folder
/// is created here to claim the name; if it cannot be created (an unwritable
/// state dir) the plain name is returned and `record` reports nothing, as before.
fn claim_conversation_dir(conversations_dir: &Path, started: u64) -> PathBuf {
    if std::fs::create_dir_all(conversations_dir).is_err() {
        return conversations_dir.join(started.to_string());
    }
    for suffix in 0u32.. {
        let name = if suffix == 0 { started.to_string() } else { format!("{started}-{suffix}") };
        let dir = conversations_dir.join(name);
        match std::fs::create_dir(&dir) {
            Ok(()) => return dir,
            Err(why) if why.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return dir,
        }
    }
    unreachable!("u32 suffixes run out before a folder name is free")
}

fn take_turn(shared: &Shared, text: &str, images: &[PathBuf]) -> Result<(), String> {
    let mut running = lock(&shared.running);
    if running.as_ref().is_some_and(|running| !running.client.alive()) {
        *running = None;
    }
    if running.is_none() {
        let started = start(shared)?;
        *lock(&shared.server) = Some(started.client.handle());
        *running = Some(started);
    }
    let Running { transport, client, turn } = running.as_mut().expect("started above");
    (turn.model, turn.effort) = lock(&shared.choice).clone();
    turn.dir = lock(&shared.conversation)
        .get_or_insert_with(|| {
            let started = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
            claim_conversation_dir(&shared.config.conversations_dir, started)
        })
        .clone();
    let notes = std::mem::take(&mut *lock(&shared.notes));
    let text = with_notes(&notes, text);
    let mut blocks = Vec::new();
    let (audio, images): (Vec<&PathBuf>, Vec<&PathBuf>) =
        images.iter().partition(|path| attachments::is_audio_path(path));
    let text = attachments::with_audio(&audio, &text);
    for image in images {
        match attachments::image_block(image) {
            Ok(block) => blocks.push(block),
            Err(why) => lock(&shared.transcript).push(Entry::Notice(format!("Not sent: {why}"))),
        }
    }
    if blocks.is_empty() && text.is_empty() {
        return Err("Nothing was sent: the images could not be read.".to_string());
    }
    let mut history = lock(&shared.history);
    push_user_content(&mut history, blocks, &text);
    let mut tools = Tracking { tools: client, shared };
    let result = run_turn(transport, &mut tools, turn, &mut history, &shared.transcript, &shared.cancel);
    record(turn, &history);
    result
}

/// Make live or project tool call `name` on the running app for `context`
/// and wait for its answer; None when `name` is neither kind of tool.
pub fn call_live_tool(context: &dyn LiveContext, name: &str, input: &Value) -> Option<ToolResult> {
    if live::is_live_tool(name) {
        Some(live::call(context, name, input))
    } else if project_tools::is_project_tool(name) {
        Some(project_tools::call(context, name, input))
    } else if name == project_tools::SNAPSHOT_TOOL {
        Some(project_tools::snapshot(context, input))
    } else if name == live::LISP_TOOLS_TOOL {
        Some(live::ask_as(context.host(), context.cancel(), context.client(), LiveAction::LispTools))
    } else {
        None
    }
}

/// The tool server, noting each package before a tool writes it and
/// publishing what changed after.
struct Tracking<'a> {
    tools: &'a mut McpClient,
    shared: &'a Shared,
}

impl ToolBackend for Tracking<'_> {
    fn tools(&mut self) -> Result<Vec<Value>, String> {
        let mut tools = self.tools.tools()?;
        // The running app's Lisp tools act on the user's project: they take
        // the place of the headless session's tools of the same names. An
        // app that does not answer leaves the headless ones.
        // A process with no app serving the host (a bench) is not asked.
        let app_lisp = if live::host().served() {
            live::lisp_tools(self.shared).unwrap_or_else(|why| {
                let notice = format!("The app did not list its own tools ({why}) so `find_sounds` and the like act on the headless project this session.");
                lock(&self.shared.transcript).push(Entry::Notice(notice));
                Vec::new()
            })
        } else {
            Vec::new()
        };
        let names: Vec<String> = app_lisp.iter().filter_map(|tool| tool["name"].as_str().map(str::to_string)).collect();
        tools.retain(|tool| !tool["name"].as_str().is_some_and(|name| names.iter().any(|known| known == name)));
        tools.extend(app_lisp);
        *lock(&self.shared.app_lisp_tools) = names;
        tools.extend(live::tools());
        tools.extend(audio_tools::tools());
        tools.extend(section_tool::tools());
        tools.extend(project_tools::tools());
        Ok(tools)
    }

    fn call(&mut self, name: &str, input: &Value) -> ToolResult {
        if live::is_live_tool(name) {
            return live::call(self.shared, name, input);
        }
        if audio_tools::is_audio_tool(name) {
            return audio_tools::call(name, input);
        }
        if name == section_tool::ASK_SECTION_TOOL {
            return section_tool::call(self.shared, input);
        }
        if project_tools::is_project_tool(name) {
            return project_tools::call(self.shared, name, input);
        }
        if lock(&self.shared.app_lisp_tools).iter().any(|known| known == name) {
            return live::call_lisp_tool(self.shared, name, input);
        }
        let module = input["module"].as_str().filter(|_| WRITE_TOOLS.contains(&name));
        if let Some(module) = module {
            lock(&self.shared.workspace).before_write(name, module);
        }
        let result = self.tools.call(name, input);
        // A write that failed put its file back.
        if module.is_some() && !result.is_error {
            self.shared.publish_artifacts();
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::claim_conversation_dir;

    #[test]
    fn conversations_started_in_the_same_second_get_their_own_folders() {
        let root = std::env::temp_dir()
            .join(format!("eseq-agent-conversations-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let conversations = root.join("conversations");
        let first = claim_conversation_dir(&conversations, 1_700_000_000);
        let second = claim_conversation_dir(&conversations, 1_700_000_000);
        let third = claim_conversation_dir(&conversations, 1_700_000_000);
        assert_eq!(first, conversations.join("1700000000"));
        assert_eq!(second, conversations.join("1700000000-1"));
        assert_eq!(third, conversations.join("1700000000-2"));
        assert!(first.is_dir() && second.is_dir() && third.is_dir());
        let _ = std::fs::remove_dir_all(&root);
    }
}
