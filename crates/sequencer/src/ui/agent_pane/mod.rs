//! The agent pane's natives (`agent-pane/…`) and its per-frame publish. The
//! conversation itself is a `sequencer::agent::harness::AgentSession`, made
//! on first use; its turns run on their own thread, so the event loop only
//! compares the transcript's generation each frame and, when it moved,
//! presents it as `agent.pane-generation` for the pane to redraw. The
//! agent's `try` calls are served here too, on the UI thread ([`tried`]).

#[cfg(target_os = "macos")]
pub(crate) mod bench;
mod context;
mod dsp_edit;
pub(crate) mod endpoint;
pub(crate) mod lisp_tools;
pub(crate) use context::{dgen_values, view_state, HostView};
#[cfg(target_os = "macos")]
mod live_view;
pub(crate) mod project;
mod tried;
mod ui_edit;

use std::sync::OnceLock;

use eseqlisp::vm::Value;
use eseqlisp::{Editor, Runtime};
use eseqlisp::package::PackageCatalog;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use sequencer::agent::harness::project_tools::Render;
use sequencer::agent::harness::{attachments, clip, AgentSession, Artifact, Entry, SectionAnswer, SectionQuestion, SessionConfig, Transcript, EFFORTS, MODELS};

use super::presented::present_agent_pane;
use super::values::{list_value, map_value};

static SESSION: OnceLock<Result<AgentSession, String>> = OnceLock::new();

/// How much of a tool's input, output or the model's reasoning the pane
/// shows; the rest stays in the conversation.
const INPUT_CHARS: usize = 90;
const OUTPUT_CHARS: usize = 600;
const THINKING_CHARS: usize = 400;

fn session() -> Result<&'static AgentSession, String> {
    SESSION
        .get_or_init(|| {
            let state_dir = sequencer::app_paths::app_paths().user_data_root().join("agent");
            // `metal_seq capture` draws the pane beside the user's running app.
            let capture = matches!(std::env::args().nth(1).as_deref(), Some("capture" | "agent-bench"));
            SessionConfig::for_this_app(state_dir).map(|config| AgentSession::new(SessionConfig { clear_stale_files: !capture, ..config }))
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn text(value: &str) -> Value {
    Value::String(value.to_string())
}

fn clipped(body: &str, limit: usize) -> Value {
    Value::String(clip(body, limit))
}

fn paths_value(paths: &[PathBuf]) -> Value {
    list_value(paths.iter().map(|path| text(&path.display().to_string())))
}

/// Play the audio file at `path`, or seconds `range` of it, through the
/// preview voice.
fn play_file(path: &Path, range: Option<(f64, f64)>) -> Result<(), String> {
    let (stereo, sample_rate) = sequencer::agent::harness::section_tool::decode_stereo_range(path, range)?;
    sequencer::audio::preview::play(std::sync::Arc::new(stereo), sample_rate);
    Ok(())
}

/// The render the pane's play buttons are playing, or have paused.
struct RenderPlay {
    index: usize,
    /// The render's file: an index alone is reused by the next conversation's
    /// renders, which must not pick up this one's audio or pause point.
    wav: PathBuf,
    samples: std::sync::Arc<Vec<f32>>,
    sample_rate: u32,
    /// Seconds into the render where it was paused; None while it plays.
    paused_at: Option<f64>,
}

thread_local! {
    static RENDER_PLAY: std::cell::RefCell<Option<RenderPlay>> = const { std::cell::RefCell::new(None) };
}

/// What pressing a render's play button does next.
#[derive(Debug, PartialEq)]
enum PlayPress {
    /// Start this render at `from_s` seconds.
    Start { from_s: f64 },
    /// It is playing: pause it.
    Pause,
}

/// `current` is (index, paused at, whether the voice still sounds, where it
/// is) of the render in hand, if any.
fn play_press(index: usize, current: Option<(usize, Option<f64>, bool, f64)>) -> PlayPress {
    match current {
        Some((playing, None, true, _)) if playing == index => PlayPress::Pause,
        Some((playing, Some(at), _, _)) if playing == index => PlayPress::Start { from_s: at },
        // Another render mid-play: take over at the same moment.
        Some((_, None, true, position)) => PlayPress::Start { from_s: position },
        _ => PlayPress::Start { from_s: 0.0 },
    }
}

fn toggle_render(session: &AgentSession, index: usize) -> Result<(), String> {
    use sequencer::audio::preview;
    let renders = session.renders();
    let render = renders.get(index).ok_or("no such render")?;
    drop_stale_render_play(&renders);
    let current = RENDER_PLAY.with(|play| {
        play.borrow().as_ref().map(|play| (play.index, play.paused_at, preview::is_playing(), preview::position_seconds()))
    });
    match play_press(index, current) {
        PlayPress::Pause => {
            let at = preview::position_seconds();
            preview::stop();
            RENDER_PLAY.with(|play| {
                if let Some(play) = play.borrow_mut().as_mut() {
                    play.paused_at = Some(at);
                }
            });
        }
        PlayPress::Start { from_s } => {
            let reuse = RENDER_PLAY.with(|play| {
                play.borrow().as_ref().filter(|play| play.index == index && play.wav == render.wav).map(|play| (std::sync::Arc::clone(&play.samples), play.sample_rate))
            });
            let (samples, sample_rate) = match reuse {
                Some(decoded) => decoded,
                None => {
                    let (stereo, rate) = sequencer::agent::harness::section_tool::decode_stereo_range(&render.wav, None)?;
                    (std::sync::Arc::new(stereo), rate)
                }
            };
            let frames = samples.len() / 2;
            let start = (from_s.max(0.0) * sample_rate as f64) as usize;
            // Past the end (a longer render was playing): from the top.
            let start = if start + sample_rate as usize / 10 >= frames { 0 } else { start };
            preview::play_region(std::sync::Arc::clone(&samples), sample_rate, start, frames, false);
            RENDER_PLAY.with(|play| *play.borrow_mut() = Some(RenderPlay { index, wav: render.wav.clone(), samples, sample_rate, paused_at: None }));
        }
    }
    session.touch();
    Ok(())
}

/// Drop the render in hand: something else took the preview voice, or the
/// renders were cleared.
fn forget_render_play() {
    if RENDER_PLAY.with(|play| play.borrow_mut().take().is_some()) {
        if let Some(Ok(session)) = SESSION.get() {
            session.touch();
        }
    }
}

/// Whether the render in hand (`index`, `wav`) is still the one listed at
/// its index: not once a new conversation cleared or replaced the renders.
fn render_play_is_listed(index: usize, wav: &Path, renders: &[Render]) -> bool {
    renders.get(index).is_some_and(|render| render.wav == wav)
}

/// Drop the render in hand, and silence it, when `renders` no longer lists
/// it: a new conversation's render at the same index starts from its own
/// top.
fn drop_stale_render_play(renders: &[Render]) {
    let stale = RENDER_PLAY.with(|play| {
        play.borrow().as_ref().map(|play| (!render_play_is_listed(play.index, &play.wav, renders), play.paused_at.is_none()))
    });
    if let Some((true, playing)) = stale {
        if playing {
            sequencer::audio::preview::stop();
        }
        forget_render_play();
    }
}

/// A render that played to its end is no longer playing: its button goes
/// back to play; one its conversation no longer lists is dropped. Called
/// every frame.
fn watch_render_play(session: &AgentSession) {
    if RENDER_PLAY.with(|play| play.borrow().is_some()) {
        drop_stale_render_play(&session.renders());
    }
    let ended = RENDER_PLAY.with(|play| {
        play.borrow().as_ref().is_some_and(|play| play.paused_at.is_none() && !sequencer::audio::preview::is_playing())
    });
    if ended {
        forget_render_play();
    }
}

thread_local! {
    /// The waveform buffer registered for the section question being shown:
    /// its question's id, its registry key and its widget value.
    static SECTION_WAVE: std::cell::RefCell<Option<(u64, String, Value)>> = const { std::cell::RefCell::new(None) };
}

/// Whether the waveform registered for question `registered` has outlived
/// it: the agent is asking nothing now, or something else.
fn section_wave_is_stale(registered: u64, asking: Option<u64>) -> bool {
    asking != Some(registered)
}

/// Release the section waveform (a full copy of the decoded file) once its
/// question is answered, skipped or gone with its conversation. Called
/// every frame.
fn watch_section_wave(session: &AgentSession) {
    let Some(registered) = SECTION_WAVE.with(|wave| wave.borrow().as_ref().map(|(id, _, _)| *id)) else { return };
    if section_wave_is_stale(registered, session.section_question().map(|question| question.id)) {
        if let Some((_, key, _)) = SECTION_WAVE.with(|wave| wave.borrow_mut().take()) {
            eseqlisp::audio::sample::SampleBuffer::unregister(&key);
        }
    }
}

/// The waveform widget `:buffer` for `question`, registered on first sight;
/// the one of the question before it is dropped.
fn section_buffer(question: &SectionQuestion) -> Value {
    SECTION_WAVE.with(|wave| {
        let mut wave = wave.borrow_mut();
        if let Some((id, _, value)) = wave.as_ref() {
            if *id == question.id {
                return value.clone();
            }
        }
        if let Some((_, key, _)) = wave.take() {
            eseqlisp::audio::sample::SampleBuffer::unregister(&key);
        }
        let key = format!("agent-section://{}", question.id);
        let value = eseqlisp::audio::sample::SampleBuffer::from_pcm(
            key.clone().into(),
            question.sample_rate,
            2,
            question.stereo.as_ref().clone(),
        )
        .register()
        .to_value();
        *wave = Some((question.id, key, value.clone()));
        value
    })
}

/// A section question as the pane draws it.
fn section_value(question: &SectionQuestion) -> Value {
    let name = question.path.file_name().map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    map_value([
        ("id", Value::Number(question.id as f64)),
        ("prompt", text(&question.prompt)),
        ("name", text(&name)),
        ("duration", Value::Number(question.duration_s)),
        ("from", Value::Number(question.suggested.0)),
        ("to", Value::Number(question.suggested.1)),
        ("buffer", section_buffer(question)),
    ])
}

fn entry_value(entry: &Entry) -> Value {
    match entry {
        Entry::User { text: body, images } => {
            // What was sent with the message is one list; the pane draws
            // audio as a named chip, not a picture.
            let (audio, images): (Vec<PathBuf>, Vec<PathBuf>) =
                images.iter().cloned().partition(|path| attachments::is_audio_path(path));
            map_value([
                ("kind", text("user")),
                ("text", text(body)),
                ("images", paths_value(&images)),
                ("audio", paths_value(&audio)),
            ])
        }
        Entry::Assistant(body) => map_value([("kind", text("assistant")), ("text", text(body))]),
        Entry::Thinking(body) => map_value([("kind", text("thinking")), ("text", clipped(body, THINKING_CHARS))]),
        Entry::Notice(body) => map_value([("kind", text("notice")), ("text", text(body))]),
        Entry::Tool { name, input, status, output, images, .. } => map_value([
            ("kind", text("tool")),
            ("name", text(name)),
            ("input", clipped(input, INPUT_CHARS)),
            ("status", text(status.as_str())),
            ("output", clipped(output, OUTPUT_CHARS)),
            ("images", paths_value(images)),
        ]),
    }
}

/// Whether the project imports any module of `package` (from its scratch
/// or init.lisp): then it must not be renamed or deleted under it.
fn in_use(package: &str, loaded: &HashSet<String>) -> bool {
    let prefix = format!("{package}.");
    loaded.iter().any(|module| module.starts_with(&prefix))
}

/// What the project imports, from its scratch and init.lisp.
fn loaded_modules(scratch: &str) -> HashSet<String> {
    let init = std::fs::read_to_string(crate::host_commands::packages::user_init_path()).unwrap_or_default();
    let mut loaded = sequencer::app::import_modules(scratch);
    loaded.extend(sequencer::app::import_modules(&init));
    loaded
}

fn artifact_value(artifact: &Artifact, loaded: &HashSet<String>, catalog: &PackageCatalog) -> Value {
    let files = artifact.files.iter().map(|file| {
        map_value([
            ("name", text(&file.name)),
            ("path", text(&file.path.display().to_string())),
            ("change", text(file.change.as_str())),
            ("lines", Value::Number(file.lines as f64)),
            ("added", Value::Number(file.added as f64)),
            ("removed", Value::Number(file.removed as f64)),
        ])
    });
    let kinds = artifact
        .kinds
        .iter()
        .map(|decl| {
            // The registry's id for the kind, which creating an instance takes.
            let package = catalog.package_for_module(&decl.module).map(|package| package.manifest.name.as_str());
            let id = sequencer::lisp_host::kind_id(package, Some(&decl.module), &decl.kind);
            map_value([("module", text(&decl.module)), ("kind", text(&decl.kind)), ("id", text(&id))])
        });
    map_value([
        ("package", text(&artifact.package)),
        ("created", Value::Bool(artifact.created)),
        ("loaded", Value::Bool(in_use(&artifact.package, loaded))),
        ("lines", Value::Number(artifact.lines() as f64)),
        ("added", Value::Number(artifact.added() as f64)),
        ("removed", Value::Number(artifact.removed() as f64)),
        ("files", list_value(files)),
        ("entries", list_value(artifact.entries.iter().map(|module| text(module)))),
        ("kinds", list_value(kinds)),
    ])
}

fn usage_value(transcript: &Transcript) -> Value {
    map_value([
        ("input", Value::Number(transcript.input_tokens as f64)),
        ("output", Value::Number(transcript.output_tokens as f64)),
        ("cache-read", Value::Number(transcript.cache_read_tokens as f64)),
    ])
}

/// The pane's whole view of the conversation, read under one lock;
/// `loaded` is the modules the project imports.
fn state_value(transcript: &Transcript, loaded: &HashSet<String>) -> Value {
    // Read once: the catalog checks the package folders on every call.
    let catalog = if transcript.artifacts.is_empty() {
        Default::default()
    } else {
        sequencer::app_paths::app_paths().package_catalog()
    };
    map_value([
        ("busy", Value::Bool(transcript.busy)),
        ("entries", list_value(transcript.entries.iter().map(entry_value))),
        ("usage", usage_value(transcript)),
        ("artifacts", list_value(transcript.artifacts.iter().map(|artifact| artifact_value(artifact, loaded, &catalog)))),
    ])
}

/// Mix changes, already grouped by channel, as the list the pane reads (see
/// agent-pane/mix-changes).
fn channels_value(changes: &[sequencer::agent::harness::mix_changes::MixChange]) -> Value {
    use sequencer::agent::harness::mix_changes::{ChangeKind, MixChange};
    // Within a channel, group by effect slot.
    let mut channels: Vec<(&str, Vec<Vec<&MixChange>>)> = Vec::new();
    for change in changes {
        if channels.last().is_none_or(|(channel, _)| *channel != change.channel) {
            channels.push((&change.channel, Vec::new()));
        }
        let effects = &mut channels.last_mut().expect("just pushed").1;
        match effects.iter_mut().find(|rows| rows[0].slot == change.slot) {
            Some(rows) => rows.push(change),
            None => effects.push(vec![change]),
        }
    }
    let has = |rows: &[&MixChange], kind: ChangeKind| Value::Bool(rows.iter().any(|change| change.kind == kind));
    list_value(channels.iter().map(|(channel, effects)| {
        map_value([
            ("channel", text(channel)),
            ("count", Value::Number(effects.iter().map(Vec::len).sum::<usize>() as f64)),
            ("effects", list_value(effects.iter().map(|rows| {
                map_value([
                    ("effect", text(&rows[0].effect)),
                    ("added", has(rows, ChangeKind::Added)),
                    ("removed", has(rows, ChangeKind::Removed)),
                    ("copied", has(rows, ChangeKind::Copied)),
                    ("sets", list_value(rows.iter().filter(|change| change.kind == ChangeKind::Set).map(|change| {
                        map_value([("name", text(&change.name)), ("was", text(&change.was)), ("now", text(&change.now))])
                    }))),
                ])
            }))),
        ])
    }))
}

fn string_arg(args: &[Value], index: usize, what: &str) -> Result<String, String> {
    match args.get(index) {
        Some(Value::String(value)) => Ok(value.clone()),
        _ => Err(format!("expected {what}")),
    }
}

/// `scratch` reads the project's evaluated scratch, whose imports are what
/// is loaded.
pub(crate) fn register_agent_pane_natives(runtime: &mut Runtime, scratch: impl Fn() -> String + 'static) {
    register_choice_natives(runtime);
    let scratch = Rc::new(scratch);
    let (state_scratch, reject_scratch) = (Rc::clone(&scratch), Rc::clone(&scratch));
    runtime.register_native_with_docs(
        "agent-pane/send",
        "(agent-pane/send text)",
        "Send the user's message to the agent; its turn runs in the background.",
        |args, _ctx| {
            session()?.send(&string_arg(&args, 0, "the message text")?)?;
            Ok(Value::Bool(true))
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/attach",
        "(agent-pane/attach path)",
        "Attach the image file at path (PNG or JPEG) to the next message, as dropping it on the window does, or an audio file (wav, aiff, flac, mp3) for the agent to measure, as dropping it on the pane does. It shows in agent-pane/attachments once attached; one that cannot be attached becomes a notice in the conversation.",
        |args, _ctx| {
            session()?.attach(vec![PathBuf::from(string_arg(&args, 0, "an image path")?)]);
            Ok(Value::Nil)
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/attachments",
        "(agent-pane/attachments)",
        "What is attached to the next message, as file paths, in order: images (staged copies) and audio files (where they are; agent-pane/audio-path? tells them apart). Read it under agent.pane-shape.",
        |_args, _ctx| Ok(session()?.with_transcript(|transcript| paths_value(&transcript.attachments))),
    );
    runtime.register_native_with_docs(
        "agent-pane/audio-path?",
        "(agent-pane/audio-path? path)",
        "Whether path names an audio file the pane attaches by reference rather than an image.",
        |args, _ctx| Ok(Value::Bool(attachments::is_audio_path(Path::new(&string_arg(&args, 0, "a path")?)))),
    );
    runtime.register_native_with_docs(
        "agent-pane/file-name",
        "(agent-pane/file-name path)",
        "The last component of path: what to call an attached file.",
        |args, _ctx| {
            let path = string_arg(&args, 0, "a path")?;
            Ok(text(&Path::new(&path).file_name().map_or_else(|| path.clone(), |name| name.to_string_lossy().into_owned())))
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/renders",
        "(agent-pane/renders)",
        "The mixes the agent rendered of the project this conversation, oldest first: dicts :label :path :lufs. Read it under agent.pane-shape.",
        |_args, _ctx| {
            Ok(list_value(session()?.renders().iter().map(|render| {
                map_value([
                    ("label", text(&render.label)),
                    ("path", text(&render.wav.display().to_string())),
                    ("lufs", Value::Number(render.integrated_lufs)),
                ])
            })))
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/demo-mix-step",
        "(agent-pane/demo-mix-step path step)",
        "For captures and layout tests, with no agent running: put the pane's mix area in one of the states a conversation walks through. 0: one render, no changes; 1: one change; 2: that change taken back; 3: a new effect with several settings.",
        |args, _ctx| {
            let path = string_arg(&args, 0, "an audio file")?;
            let step = match args.get(1) {
                Some(Value::Number(step)) => *step as usize,
                _ => return Err("agent-pane/demo-mix-step takes a step number".to_string()),
            };
            session()?.demo_mix_step(Path::new(&path), step);
            Ok(Value::Nil)
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/mix-changes",
        "(agent-pane/mix-changes)",
        "What the agent changed in the mix this conversation, net, grouped: a list of dicts :channel :count :effects, each effect a dict :effect (\"\" for the channel's own fader) :added :removed :copied and :sets, a list of dicts :name :was :now. A setting put back where it started is not listed. Read it under agent.pane-shape.",
        |_args, _ctx| Ok(channels_value(&session()?.mix_changes())),
    );
    runtime.register_native_with_docs(
        "agent-pane/play-render",
        "(agent-pane/play-render index)",
        "The play button of the render at index (as agent-pane/renders lists them): play it through the preview voice; pressed while it plays, pause it; pressed while paused, go on from there. Pressed while another render plays, switch to this one at the same moment, to compare the two.",
        |args, _ctx| match args.first() {
            Some(Value::Number(index)) if *index >= 0.0 => {
                toggle_render(session()?, *index as usize)?;
                Ok(Value::Bool(true))
            }
            _ => Err("expected a render index".to_string()),
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/render-playing",
        "(agent-pane/render-playing)",
        "The render the pane is playing or has paused: (dict :index :paused), or false. Read it under agent.pane-shape.",
        |_args, _ctx| {
            Ok(RENDER_PLAY.with(|play| {
                play.borrow().as_ref().map_or(Value::Bool(false), |play| {
                    map_value([("index", Value::Number(play.index as f64)), ("paused", Value::Bool(play.paused_at.is_some()))])
                })
            }))
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/stop-playing",
        "(agent-pane/stop-playing)",
        "Stop a render or section the pane is playing.",
        |_args, _ctx| {
            sequencer::audio::preview::stop();
            forget_render_play();
            Ok(Value::Nil)
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/section-question",
        "(agent-pane/section-question)",
        "The section of an audio file the agent is waiting for the user to pick, or false: (dict :id :prompt :name :duration :from :to :buffer), :from/:to the range it suggests in seconds and :buffer the file as a waveform widget's :buffer. Read it under agent.pane-shape.",
        |_args, _ctx| Ok(session()?.section_question().map_or(Value::Bool(false), |question| section_value(&question))),
    );
    runtime.register_native_with_docs(
        "agent-pane/answer-section",
        "(agent-pane/answer-section from to)",
        "Answer the agent's section question with the range from..to, in seconds.",
        |args, _ctx| match (args.first(), args.get(1)) {
            (Some(Value::Number(from)), Some(Value::Number(to))) => {
                sequencer::audio::preview::stop();
                Ok(Value::Bool(session()?.answer_section(SectionAnswer::Range(*from, *to))))
            }
            _ => Err("expected the range's start and end in seconds".to_string()),
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/skip-section",
        "(agent-pane/skip-section)",
        "Answer the agent's section question by leaving the choice to it.",
        |_args, _ctx| {
            sequencer::audio::preview::stop();
            Ok(Value::Bool(session()?.answer_section(SectionAnswer::Skipped)))
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/play-section",
        "(agent-pane/play-section from to)",
        "Play seconds from..to of the file the agent is asking about, to hear the section before choosing it.",
        |args, _ctx| match (args.first(), args.get(1)) {
            (Some(Value::Number(from)), Some(Value::Number(to))) => {
                let question = session()?.section_question().ok_or("the agent is not asking about a file")?;
                let frame = |seconds: f64| (seconds.max(0.0) * question.sample_rate as f64) as usize;
                forget_render_play();
                sequencer::audio::preview::play_region(
                    std::sync::Arc::clone(&question.stereo),
                    question.sample_rate,
                    frame(from.min(*to)),
                    frame(from.max(*to)),
                    false,
                );
                Ok(Value::Bool(true))
            }
            _ => Err("expected the range's start and end in seconds".to_string()),
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/show-mix-demo",
        "(agent-pane/show-mix-demo path)",
        "Show the pane's mixing views with no agent running: the section question for the audio file at path, and renders listed. For captures of the pane.",
        |args, _ctx| {
            session()?.show_mix_demo(Path::new(&string_arg(&args, 0, "an audio file path")?))?;
            Ok(Value::Bool(true))
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/detach",
        "(agent-pane/detach index)",
        "Take the attachment at index (as agent-pane/attachments lists them) off the next message.",
        |args, _ctx| match args.first() {
            Some(Value::Number(index)) if *index >= 0.0 => Ok(Value::Bool(session()?.detach(*index as usize))),
            _ => Err("expected an attachment index".to_string()),
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/cancel",
        "(agent-pane/cancel)",
        "Stop the agent's running turn.",
        |_args, _ctx| {
            session()?.cancel();
            Ok(Value::Nil)
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/reset",
        "(agent-pane/reset)",
        "Start a new conversation with the agent.",
        |_args, _ctx| {
            session()?.reset()?;
            Ok(Value::Nil)
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/busy?",
        "(agent-pane/busy?)",
        "Whether the agent is working on a turn.",
        |_args, _ctx| Ok(Value::Bool(session().is_ok_and(AgentSession::busy))),
    );
    runtime.register_native_with_docs(
        "agent-pane/state",
        "(agent-pane/state)",
        "The conversation: (dict :busy :entries :usage :artifacts). Each entry has :kind \"user\" (:text, :images, the paths of the images sent with it, and :audio, the audio files), \"assistant\", \"thinking\", \"notice\" (and :text) or \"tool\" (:name :input :status :output :images); long text is clipped. :usage is (dict :input :output :cache-read) tokens. Each artifact is a package the agent wrote: :package :created :loaded :lines :added :removed :entries :kinds (dicts :module :kind :id, the id packages-new-instance takes) and :files (dicts :name :path :change :lines :added :removed). Read it under agent.pane-shape to redraw as rows change (agent.pane-generation also moves as text streams; read the last rows with agent-pane/entries-from under it).",
        move |_args, _ctx| {
            let session = session()?;
            // Only cards show what is loaded; most turns have none.
            let loaded = if session.with_transcript(|transcript| transcript.artifacts.is_empty()) {
                HashSet::new()
            } else {
                loaded_modules(&state_scratch())
            };
            Ok(session.with_transcript(|transcript| state_value(transcript, &loaded)))
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/show-saved",
        "(agent-pane/show-saved path)",
        "Show a saved conversation (a conversation.json under .local/agent/conversations) in the pane, to read it back. Only shown: the next message starts a new conversation.",
        |args, _ctx| {
            session()?.show_saved(Path::new(&string_arg(&args, 0, "a conversation.json path")?))?;
            Ok(Value::Nil)
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/tried",
        "(agent-pane/tried)",
        "What the agent is trying in the app (its `try` tool), one dict per form, imports left out: :label (\"override eseq.mixer/strip-buttons\") and :open (its code shows in a tile beside the pane); empty when nothing is. The host command agent-pane-view-tried (dict :label …) opens or closes that tile; Keep and Revert are agent-pane-keep-tried and agent-pane-revert-tried.",
        |_args, _ctx| {
            Ok(list_value(
                tried::shown_forms(None)
                    .iter()
                    .map(|(label, open)| map_value([("label", text(label)), ("open", Value::Bool(*open))])),
            ))
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/outside-agents",
        "(agent-pane/outside-agents)",
        "What outside agents (MCP clients attached through the live endpoint) are trying and have changed in the app: a list of dicts :client (\"claude-code\"), :tried (as agent-pane/tried, for that client's `user.try.<client>` module) and :changes (as agent-pane/mix-changes); clients with neither are left out. agent-pane-view-tried, agent-pane-keep-tried and agent-pane-revert-tried take the client in their dict's :client. Read it under agent.pane-shape.",
        |_args, _ctx| {
            let mut changes = sequencer::agent::harness::live_host().outside_mix_changes();
            let mut clients = tried::outside_clients();
            for (client, _) in &changes {
                if !clients.contains(client) {
                    clients.push(client.clone());
                }
            }
            Ok(list_value(clients.iter().map(|client| {
                let changed = changes.iter().position(|(by, _)| by == client).map(|at| changes.remove(at).1).unwrap_or_default();
                map_value([
                    ("client", text(client)),
                    ("tried", list_value(
                        tried::shown_forms(Some(client))
                            .iter()
                            .map(|(label, open)| map_value([("label", text(label)), ("open", Value::Bool(*open))])),
                    )),
                    ("changes", channels_value(&changed)),
                ])
            })))
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/entries-from",
        "(agent-pane/entries-from start)",
        "The conversation's entries from index `start` on, as in agent-pane/state: for the last rows, which redraw under agent.pane-generation as text streams while the rest wait for agent.pane-shape.",
        |args, _ctx| {
            let start = match args.first() {
                Some(Value::Number(start)) if *start >= 0.0 => *start as usize,
                _ => return Err("expected an entry index".to_string()),
            };
            Ok(session()?.with_transcript(|transcript| {
                list_value(transcript.entries.iter().skip(start).map(entry_value))
            }))
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/reject",
        "(agent-pane/reject package)",
        "Undo what this conversation wrote to a package: a package the agent made is deleted, an existing one gets its files back. Returns what happened, or why it did not, for the status line.",
        move |args, _ctx| {
            let package = string_arg(&args, 0, "a package name")?;
            let session = session()?;
            let created = session.with_transcript(|transcript| {
                transcript.artifacts.iter().any(|artifact| artifact.package == package && artifact.created)
            });
            if created && in_use(&package, &loaded_modules(&reject_scratch())) {
                return Ok(text("Unload the package before rejecting it."));
            }
            Ok(text(&session.reject(&package).unwrap_or_else(|why| why)))
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/rename",
        "(agent-pane/rename package new-name)",
        "Rename a package the agent made: its folder and its module names. Returns what happened, or why it did not.",
        move |args, _ctx| {
            let (package, new_name) = (string_arg(&args, 0, "a package name")?, string_arg(&args, 1, "the new name")?);
            if in_use(&package, &loaded_modules(&scratch())) {
                return Ok(text("Unload the package to rename it."));
            }
            Ok(text(&session()?.rename(&package, &new_name).unwrap_or_else(|why| why)))
        },
    );
}

/// The composer's settings: the model and effort the next turn uses,
/// whether the conversation has started (for its placeholder), and its
/// token counts. Cheap, unlike `state_value`: the composer reads it as a
/// turn streams.
fn choice_value(session: &AgentSession) -> Value {
    let (model, effort) = session.choice();
    let label = MODELS.iter().find(|(id, _)| *id == model).map_or(model.as_str(), |(_, label)| label);
    map_value([
        ("model", text(&model)),
        ("label", text(label)),
        ("effort", text(&effort)),
        ("reach", text(&session.reach())),
        ("started", Value::Bool(session.with_transcript(|transcript| !transcript.entries.is_empty()))),
        ("busy", Value::Bool(session.busy())),
        ("usage", session.with_transcript(usage_value)),
    ])
}

fn register_choice_natives(runtime: &mut Runtime) {
    runtime.register_native_with_docs(
        "agent-pane/choice",
        "(agent-pane/choice)",
        "The composer's settings: (dict :model :label :effort :started :busy :usage), the model id and its name, the effort, whether the conversation has entries, whether a turn runs, and the tokens so far (as agent-pane/state's :usage).",
        |_args, _ctx| Ok(choice_value(session()?)),
    );
    runtime.register_native_with_docs(
        "agent-pane/models",
        "(agent-pane/models)",
        "The models the agent can use: dicts :id :label.",
        |_args, _ctx| {
            Ok(list_value(MODELS.iter().map(|(id, label)| map_value([("id", text(id)), ("label", text(label))]))))
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/efforts",
        "(agent-pane/efforts)",
        "The effort levels, least to most.",
        |_args, _ctx| Ok(list_value(EFFORTS.iter().map(|effort| text(effort)))),
    );
    runtime.register_native_with_docs(
        "agent-pane/set-model",
        "(agent-pane/set-model id)",
        "Use the model with this id from the next turn on.",
        |args, _ctx| {
            session()?.set_model(&string_arg(&args, 0, "a model id")?)?;
            Ok(Value::Nil)
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/reaches",
        "(agent-pane/reaches)",
        "How far the agent may reach into the project, least to most: \"suggest\" (changes nothing), \"mix\" (mixer and effects), \"sound\" (also tuning, instrument settings and modulation cables), \"parts\" (also writing patterns and adding tracks). (agent-pane/choice) has the current one as :reach.",
        |_args, _ctx| Ok(list_value(sequencer::agent::harness::project_tools::REACHES.iter().map(|reach| text(reach)))),
    );
    runtime.register_native_with_docs(
        "agent-pane/set-reach",
        "(agent-pane/set-reach reach)",
        "Let the agent reach this far into the project, from its next tool call on.",
        |args, _ctx| {
            session()?.set_reach(&string_arg(&args, 0, "a reach")?)?;
            Ok(Value::Nil)
        },
    );
    runtime.register_native_with_docs(
        "agent-pane/set-effort",
        "(agent-pane/set-effort effort)",
        "Use this effort (low … max) from the next turn on.",
        |args, _ctx| {
            session()?.set_effort(&string_arg(&args, 0, "an effort level")?)?;
            Ok(Value::Nil)
        },
    );
}

/// The agent pane's buffer.
const PANE_BUFFER: &str = "*agent-pane*";

const SEND_COMMAND: &str = "agent-pane-send";
const ASK_COMMAND: &str = "agent-pane-ask";
const KEEP_COMMAND: &str = "agent-pane-keep-tried";
const REVERT_COMMAND: &str = "agent-pane-revert-tried";
const VIEW_COMMAND: &str = "agent-pane-view-tried";
/// The pane's host commands on what the agent is trying: Keep, Revert, and
/// show or hide one form's code.
/// The module what the agent tries runs as.
pub(crate) const TRY_MODULE: &str = tried::MODULE;

/// The source of what the agent is trying in the app, after its module line.
pub(crate) fn tried_source() -> String {
    tried::all_tried()
}

pub(crate) const COMMANDS: &[&str] = &[SEND_COMMAND, ASK_COMMAND, KEEP_COMMAND, REVERT_COMMAND, VIEW_COMMAND];

/// The composer's text box, which Ask focuses.
const INPUT_KEY: &str = "agent-pane-input";
/// Frames Ask keeps trying to focus the composer while the pane lays out.
const FOCUS_FRAMES: u8 = 30;

thread_local! {
    /// Frames left to focus the composer after Ask (0: none pending).
    static FOCUS_PENDING: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

/// Ask: open the pane on what the user is in now and put the caret in the
/// composer. The message's context names that tile, cursor and selection.
fn ask(editor: &mut Editor) -> Result<(), String> {
    context::remember_focus(editor);
    if !editor.buffer_named_is_showing(PANE_BUFFER) {
        editor
            .runtime_mut()
            .eval_str("(eseq.agent-pane/agent-pane-open)")
            .map_err(|error| format!("The agent pane did not open: {error:?}"))?;
        editor.refresh_runtime_side_effects();
    }
    editor.switch_active_tile_to_buffer_named(PANE_BUFFER);
    FOCUS_PENDING.with(|pending| pending.set(FOCUS_FRAMES));
    focus_composer(editor);
    Ok(())
}

/// Focus the composer if Ask is waiting for it and it is laid out.
fn focus_composer(editor: &mut Editor) {
    let left = FOCUS_PENDING.with(std::cell::Cell::get);
    if left == 0 {
        return;
    }
    let focused = editor.focus_widget_by_stable_key(INPUT_KEY, Some("textbox"));
    FOCUS_PENDING.with(|pending| pending.set(if focused { 0 } else { left - 1 }));
    if focused {
        editor.mark_needs_redraw();
    }
}

/// `host_views` are the views the host owns that the window may show (the
/// open instrument or effect editor), for a message's context.
pub(crate) fn handle_command(name: &str, payload: &Value, editor: &mut Editor, host_views: &[HostView]) {
    if name == ASK_COMMAND {
        if let Err(why) = ask(editor) {
            editor.show_transient_message(why);
        }
        return;
    }
    let session = match session() {
        Ok(session) => session,
        Err(why) => return editor.show_transient_message(format!("The agent pane is unavailable: {why}")),
    };
    // Whose tried forms a Keep, Revert or view is for: an outside client's,
    // or (None) the pane's own agent's.
    let client = match payload {
        Value::Map(map) => crate::history_commands::map_string(map, "client"),
        _ => None,
    };
    let result = match name {
        SEND_COMMAND => {
            // What the window shows now, as the user sends.
            let text = match payload {
                Value::Map(map) => crate::history_commands::map_string(map, "text"),
                _ => None,
            };
            if let Err(why) = session.send_with_context(&text.unwrap_or_default(), context::header(editor, host_views)) {
                editor.show_transient_message(why);
            }
            return;
        }
        KEEP_COMMAND => tried::keep_in_init(editor, client.as_deref()),
        REVERT_COMMAND => tried::revert_tried(editor, client.as_deref()),
        VIEW_COMMAND => {
            let label = match payload {
                Value::Map(map) => crate::history_commands::map_string(map, "label"),
                _ => None,
            };
            if let Err(why) =
                label.ok_or_else(|| "which form?".to_string()).and_then(|label| tried::toggle_view(editor, client.as_deref(), &label))
            {
                editor.show_transient_message(why);
            }
            session.touch();
            return;
        }
        _ => return,
    };
    match (result, &client) {
        // The pane's agent hears what became of its own forms; an outside
        // agent's are not its business.
        (Ok(message), None) => session.note(&message),
        (Ok(message), Some(client)) => editor.show_transient_message(format!("{client}: {message}")),
        (Err(why), _) => editor.show_transient_message(why),
    }
    session.touch();
}

/// A drop of image files on the window goes to the agent pane, opening it:
/// they are attached to the next message. Audio files go to it only when
/// dropped on the pane itself (anywhere else they are samples to import), as
/// something for the agent to measure. `None` when the drop is not the
/// pane's, for the other importers.
pub(crate) fn attach_dropped(editor: &mut Editor, paths: &[PathBuf], position: Option<(f32, f32)>) -> Option<String> {
    let on_pane = position.is_some_and(|(col, row)| editor.buffer_named_is_at_screen(PANE_BUFFER, col, row));
    let takes = |path: &PathBuf| attachments::is_image_path(path) || (on_pane && attachments::is_audio_path(path));
    if paths.is_empty() || !paths.iter().all(takes) {
        return None;
    }
    let session = match session() {
        Ok(session) => session,
        Err(why) => return Some(format!("The agent pane is unavailable: {why}")),
    };
    session.attach(paths.to_vec());
    if !editor.buffer_named_is_showing(PANE_BUFFER) {
        if let Err(error) = editor.runtime_mut().eval_str("(eseq.agent-pane/agent-pane-open)") {
            return Some(format!("The agent pane did not open: {error:?}"));
        }
        editor.refresh_runtime_side_effects();
    }
    let what = if paths.iter().all(|path| attachments::is_audio_path(path)) {
        "audio file"
    } else if paths.iter().all(|path| attachments::is_image_path(path)) {
        "image"
    } else {
        "file"
    };
    Some(match paths.len() {
        1 => format!("Attaching the {what} to the next message."),
        n => format!("Attaching {n} {what}s to the next message."),
    })
}

/// Redraw the pane (when it is in use): the project's loaded packages changed.
pub(crate) fn refresh() {
    if let Some(Ok(session)) = SESSION.get() {
        session.touch();
    }
}

/// Once per frame: run the live calls waiting on the process's live host,
/// whether or not the pane has been used; return whether there were any.
/// `backend`, when there is a window, answers looks at it.
#[cfg_attr(not(target_os = "macos"), allow(unused_mut, unused_variables))]
fn serve_live_requests(editor: &mut Editor, mut backend: Option<&mut crate::AppBackend>) -> bool {
    let requests = sequencer::agent::harness::live_host().take_requests();
    let served = !requests.is_empty();
    for request in requests.into_iter().filter(|request| !request.abandoned()) {
        if matches!(
            request.action,
            sequencer::agent::harness::LiveAction::Project(_)
                | sequencer::agent::harness::LiveAction::ReadUi
                | sequencer::agent::harness::LiveAction::EditUi { .. }
        ) {
            project::park(editor, request);
            continue;
        }
        if let sequencer::agent::harness::LiveAction::EditDsp { buffer, form, after } = &request.action {
            let (buffer, form, after) = (buffer.clone(), form.clone(), after.clone());
            dsp_edit::start(editor, request, &buffer, &form, after.as_deref());
            continue;
        }
        if let sequencer::agent::harness::LiveAction::EditPatch { buffer, forms, remove } = &request.action {
            let (buffer, forms, remove) = (buffer.clone(), forms.clone(), remove.clone());
            dsp_edit::start_patch(editor, request, buffer.as_deref(), &forms, &remove);
            continue;
        }
        #[cfg(target_os = "macos")]
        if let Some(result) =
            backend.as_deref_mut().and_then(|backend| live_view::serve(editor, backend, &request.action))
        {
            request.answer(result);
            continue;
        }
        let result = tried::serve(editor, request.client(), &request.action);
        request.reply(result);
    }
    served
}

/// Once per frame: serve the live calls, then, when the conversation changed
/// since `seen`, present the new generation so the pane redraws. Only the
/// live calls are served until the pane is first used.
/// `backend`, when there is a window, answers the agent's looks at it.
pub(crate) fn publish(editor: &mut Editor, backend: Option<&mut crate::AppBackend>, seen: &mut u64) {
    // Before the pane is first used too: it may open on the tile meant.
    context::remember_focus(editor);
    focus_composer(editor);
    let session = SESSION.get().and_then(|session| session.as_ref().ok());
    if let Some(session) = session {
        watch_render_play(session);
        watch_section_wave(session);
    }
    let served = serve_live_requests(editor, backend);
    let answered = dsp_edit::watch();
    let Some(session) = session else { return };
    if served || answered || tried::forget_closed_views(editor) {
        session.touch();
    }
    let (generation, shape) = session.with_transcript(|transcript| (transcript.generation, transcript.shape));
    if *seen == generation {
        return;
    }
    *seen = generation;
    present_agent_pane(generation, shape);
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.refresh_visible_layouts_for_buffer_named(PANE_BUFFER);
    editor.mark_needs_redraw();
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_render_in_hand_does_not_outlive_its_conversations_list() {
        use super::{Path, PathBuf, Render};
        let render = |wav: &str| Render { label: String::new(), wav: PathBuf::from(wav), integrated_lufs: -14.0 };
        let first = [render("/renders/1-1/mix.wav")];
        assert!(super::render_play_is_listed(0, Path::new("/renders/1-1/mix.wav"), &first));
        // A new conversation cleared the list, then rendered at index 0 again.
        assert!(!super::render_play_is_listed(0, Path::new("/renders/1-1/mix.wav"), &[]));
        assert!(!super::render_play_is_listed(0, Path::new("/renders/1-1/mix.wav"), &[render("/renders/2-1/mix.wav")]));
    }

    #[test]
    fn a_section_waveform_is_released_once_its_question_is_gone() {
        assert!(!super::section_wave_is_stale(3, Some(3)));
        assert!(super::section_wave_is_stale(3, None));
        assert!(super::section_wave_is_stale(3, Some(4)));
    }

    #[test]
    fn a_renders_play_button_plays_pauses_resumes_and_switches() {
        use super::{play_press, PlayPress};
        // Nothing in hand, or the last one played out: from the top.
        assert_eq!(play_press(0, None), PlayPress::Start { from_s: 0.0 });
        assert_eq!(play_press(0, Some((0, None, false, 7.0))), PlayPress::Start { from_s: 0.0 });
        // Its own render sounding: pause. Paused: go on from there.
        assert_eq!(play_press(0, Some((0, None, true, 3.5))), PlayPress::Pause);
        assert_eq!(play_press(0, Some((0, Some(3.5), false, 0.0))), PlayPress::Start { from_s: 3.5 });
        // Another render sounding: take over at the same moment.
        assert_eq!(play_press(1, Some((0, None, true, 3.5))), PlayPress::Start { from_s: 3.5 });
        // Another render paused: this one starts at the top.
        assert_eq!(play_press(1, Some((0, Some(3.5), false, 0.0))), PlayPress::Start { from_s: 0.0 });
    }

    use super::*;

    #[test]
    fn ask_keeps_trying_to_focus_the_composer_until_it_is_laid_out() {
        let mut editor = Editor::new(Runtime::new(), eseqlisp::EditorConfig::default());
        FOCUS_PENDING.with(|pending| pending.set(2));
        focus_composer(&mut editor);
        assert_eq!(FOCUS_PENDING.with(std::cell::Cell::get), 1, "no composer yet: try again next frame");
        focus_composer(&mut editor);
        assert_eq!(FOCUS_PENDING.with(std::cell::Cell::get), 0, "gives up after its frames");
    }

    #[test]
    fn a_live_call_is_served_before_the_pane_is_first_used() {
        use sequencer::agent::harness::{live, live_host, LiveAction};
        let caller = std::thread::spawn(|| {
            let action = LiveAction::ReadBuffer { buffer: "*nowhere*".into(), from: None, to: None };
            live::ask(live_host(), &std::sync::atomic::AtomicBool::new(false), action)
        });
        let mut editor = Editor::new(Runtime::new(), eseqlisp::EditorConfig::default());
        let mut seen = 0;
        while !caller.is_finished() {
            publish(&mut editor, None, &mut seen);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let answer = caller.join().unwrap();
        assert!(answer.text().starts_with("No buffer is named *nowhere*"), "{}", answer.text());
        assert!(SESSION.get().is_none(), "serving a live call does not start the pane's session");
        assert_eq!(seen, 0, "nothing is presented until the pane is used");
    }

    #[test]
    fn the_pane_reads_what_each_outside_agent_is_trying() {
        let dir = tempfile::tempdir().unwrap();
        let mut editor = Editor::new(Runtime::new(), eseqlisp::EditorConfig::default());
        register_agent_pane_natives(editor.runtime_mut(), String::new);
        let read = |editor: &mut Editor, code: &str| {
            let value = editor.runtime_mut().eval_str(code).unwrap().unwrap();
            editor.runtime().format_value(&value)
        };
        assert_eq!(read(&mut editor, "(len (agent-pane/outside-agents))"), "0");
        tried::try_forms(&mut editor, Some("claude-code"), &dir.path().join("try-claude-code.lisp"), "(def shade 1)").unwrap();
        assert_eq!(read(&mut editor, "(len (agent-pane/outside-agents))"), "1");
        assert_eq!(read(&mut editor, "(get (first (agent-pane/outside-agents)) :client)"), "\"claude-code\"");
        assert_eq!(read(&mut editor, "(get (first (get (first (agent-pane/outside-agents)) :tried)) :label)"), "\"def shade\"");
        assert_eq!(read(&mut editor, "(len (get (first (agent-pane/outside-agents)) :changes))"), "0");
        assert_eq!(read(&mut editor, "(len (agent-pane/tried))"), "0", "the pane's own agent tried nothing");
    }

    #[test]
    fn transcript_entries_become_lisp_dicts_the_pane_reads() {
        let transcript = Transcript {
            entries: vec![
                Entry::User { text: "hi".into(), images: vec!["/tmp/knob.png".into(), "/tmp/reference.wav".into()] },
                Entry::Tool {
                    id: "t1".into(),
                    name: "capture".into(),
                    input: "x".repeat(INPUT_CHARS + 5),
                    status: sequencer::agent::harness::ToolStatus::Done,
                    output: "ok".into(),
                    images: vec!["/tmp/a.png".into()],
                },
            ],
            busy: true,
            input_tokens: 7,
            artifacts: vec![Artifact {
                package: "ring".into(),
                created: true,
                files: Vec::new(),
                entries: vec!["ring.view".into()],
                kinds: vec![sequencer::agent::harness::KindDecl { module: "ring.view".into(), kind: "ring".into() }],
            }],
            ..Transcript::default()
        };
        let shown = Runtime::new().format_value(&state_value(&transcript, &HashSet::new()));
        for part in [
            ":busy true",
            ":kind \"user\"",
            ":images (\"/tmp/knob.png\")",
            // Audio sent with a message is listed apart from its images.
            ":audio (\"/tmp/reference.wav\")",
            ":kind \"tool\"",
            ":name \"capture\"",
            ":status \"done\"",
            ":images (\"/tmp/a.png\")",
            ":input 7",
            &format!(":input \"{}…\"", "x".repeat(INPUT_CHARS)),
            // Add <kind> creates an instance by the registry's id, not the bare name.
            ":id \"ring.view:ring\"",
            ":loaded false",
        ] {
            assert!(shown.contains(part), "{part} in {shown}");
        }
    }
}
