//! `sampler-retarget` / `sampler-preload` (spores-spec §5.3).
//!
//! The natives queue host commands; the host makes the sample resident
//! (decoding off the UI thread, then `create_buffer` here), and only then
//! submits the retarget to the audio thread's mailbox, where it fires on its
//! quantize boundary (`instruments::sampler_retarget`). Resident buffers are
//! cached per graph and sample path: audiograph buffers are never freed, so
//! swapping between a song's stems and sections never decodes or allocates
//! twice. Stems load UNTRIMMED (unlike `load_wav_buffer`, which skips leading
//! silence): analysis frames (downbeats, sections) index the file as stored,
//! and the stems of one song must stay sample-aligned.
//!
//! Lisp:
//! - `(sampler-retarget track :sample s :start f :loop (start len) :anchor f
//!   :sample-bpm b :quantize :now|:beat|:bar :from-beat b)` returns the
//!   request token.
//!   `s` is a sample hash (`samples/<hash>.wav` in the store) or a path.
//! - `(sampler-preload s)` makes `s` resident ahead of time.
//! - `(sampler-retarget-status track)` returns `{:requested :armed :applied
//!   :applied-beat :pending :loading}`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use eseqlisp::host::HostCommand;
use eseqlisp::vm::Value;
use eseqlisp::{Editor, HostEvent, Runtime};
use sequencer::app;
use sequencer::instruments::sampler_retarget::{RetargetQuantize, SamplerRetargetRequest};
use sequencer::sequencer::SequencerState;

use super::{map_number, map_string, map_usize};
use crate::LoopCtx;

pub(super) const COMMANDS: &[&str] = &["sampler-retarget", "sampler-preload"];

#[derive(Clone, Copy, Debug)]
struct Resident {
    buffer_id: i32,
    sample_rate: f32,
}

struct Decoded {
    path: PathBuf,
    result: Result<(Vec<f32>, u32), String>,
}

/// A retarget waiting for its sample to finish decoding.
struct Waiting {
    path: PathBuf,
    request: SamplerRetargetRequest,
}

struct Loader {
    /// `(graph pointer, path)` -> resident buffer.
    resident: HashMap<(usize, PathBuf), Resident>,
    decoding: Vec<PathBuf>,
    waiting: Vec<Waiting>,
    tx: Sender<Decoded>,
    rx: Receiver<Decoded>,
}

impl Default for Loader {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            resident: HashMap::new(),
            decoding: Vec::new(),
            waiting: Vec::new(),
            tx,
            rx,
        }
    }
}

thread_local! {
    static LOADER: RefCell<Loader> = RefCell::new(Loader::default());
}

/// A sample hash (`[0-9a-f]+`) names `samples/<hash>.wav` in the store
/// (which resolves to a FLAC entry too); anything else is a path or ref.
fn sample_path(sample: &str) -> PathBuf {
    let sample = sample.trim();
    let is_hash = sample.len() >= 16 && sample.chars().all(|c| c.is_ascii_hexdigit());
    let reference = if is_hash {
        PathBuf::from(format!("samples/{sample}.wav"))
    } else {
        PathBuf::from(sample)
    };
    sequencer::app_paths::resolve_sample_ref(&reference)
}

fn start_decode(loader: &mut Loader, path: &Path) {
    if loader.decoding.iter().any(|p| p == path) {
        return;
    }
    loader.decoding.push(path.to_path_buf());
    let tx = loader.tx.clone();
    let path = path.to_path_buf();
    std::thread::Builder::new()
        .name("sampler-retarget-decode".to_string())
        .spawn(move || {
            let result = sequencer::instruments::sample_core::decode_stereo(&path)
                .map(|decoded| (decoded.samples, decoded.sample_rate));
            let _ = tx.send(Decoded { path, result });
        })
        .ok();
}

fn make_resident(lg: *mut sequencer::audiograph::LiveGraph, stereo: &[f32], sr: u32) -> Option<Resident> {
    let frames = (stereo.len() / 2).max(1);
    let silent = [0.0_f32; 2];
    let data = if stereo.len() >= 2 { stereo } else { &silent[..] };
    let buffer_id = unsafe {
        sequencer::audiograph::create_buffer(lg, frames as std::os::raw::c_int, 2, data.as_ptr())
    };
    (buffer_id >= 0).then_some(Resident { buffer_id, sample_rate: sr.max(1) as f32 })
}

fn submit(state: &SequencerState, mut request: SamplerRetargetRequest, resident: Resident) -> bool {
    request.buffer_id = resident.buffer_id;
    request.source_sample_rate = resident.sample_rate;
    state.sampler_retargets.submit(request)
}

/// Drain finished decodes: make them resident and submit what waited on
/// them. Called once per UI loop iteration; a no-op while nothing loads.
pub(crate) fn poll(editor: &mut Editor, ctx: &mut LoopCtx<'_>) {
    let lg = ctx.shared.lg_raw;
    let state = Arc::clone(&ctx.shared.state);
    LOADER.with(|loader| {
        let mut loader = loader.borrow_mut();
        if loader.decoding.is_empty() {
            return;
        }
        while let Ok(decoded) = loader.rx.try_recv() {
            loader.decoding.retain(|p| *p != decoded.path);
            let waiting: Vec<Waiting> = {
                let (done, rest): (Vec<_>, Vec<_>) =
                    loader.waiting.drain(..).partition(|w| w.path == decoded.path);
                loader.waiting = rest;
                done
            };
            let resident = match &decoded.result {
                Ok((stereo, sr)) => make_resident(lg, stereo, *sr),
                Err(error) => {
                    editor.handle_host_event(HostEvent::Status(format!(
                        "sampler-retarget: cannot load {}: {error}",
                        decoded.path.display()
                    )));
                    None
                }
            };
            match resident {
                Some(resident) => {
                    loader.resident.insert((lg as usize, decoded.path.clone()), resident);
                    for waiting in waiting {
                        submit(&state, waiting.request, resident);
                    }
                }
                None => {
                    for waiting in waiting {
                        state
                            .sampler_retargets
                            .mark_dropped(waiting.request.track, waiting.request.token);
                    }
                }
            }
        }
    });
}

/// Whether a sample decode is in flight (the UI keeps polling while so).
pub(crate) fn loading() -> bool {
    LOADER.with(|loader| !loader.borrow().decoding.is_empty())
}

fn payload_map(payload: &Value) -> Option<&HashMap<String, Rc<RefCell<Value>>>> {
    match payload {
        Value::Map(map) => Some(map),
        _ => None,
    }
}

pub(super) fn handle(
    name: &str,
    payload: Value,
    _app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    let Some(map) = payload_map(&payload) else {
        return;
    };
    let lg = ctx.shared.lg_raw;
    let state = Arc::clone(&ctx.shared.state);
    let Some(sample) = map_string(map, "sample") else {
        editor.handle_host_event(HostEvent::Status(format!("{name}: missing :sample")));
        return;
    };
    let path = sample_path(&sample);
    let request = (name == "sampler-retarget").then(|| {
        let loop_region = match (map_number(map, "loop-start"), map_number(map, "loop-len")) {
            (Some(start), Some(len)) if len >= 1.0 => Some((start.max(0.0), len)),
            _ => None,
        };
        SamplerRetargetRequest {
            token: map_number(map, "token").unwrap_or(0.0) as u64,
            track: map_usize(map, "track").unwrap_or(usize::MAX),
            buffer_id: -1,
            source_sample_rate: 0.0,
            start_frame: map_number(map, "start")
                .or_else(|| loop_region.map(|(start, _)| start))
                .unwrap_or(0.0)
                .max(0.0),
            loop_region,
            anchor_frame: map_number(map, "anchor"),
            sample_bpm: map_number(map, "sample-bpm").map(|bpm| bpm as f32),
            quantize: map_string(map, "quantize")
                .and_then(|q| RetargetQuantize::from_name(&q))
                .unwrap_or_default(),
            issued_beats: map_number(map, "issued-beats"),
        }
    });
    LOADER.with(|loader| {
        let mut loader = loader.borrow_mut();
        if let Some(resident) = loader.resident.get(&(lg as usize, path.clone())).copied() {
            if let Some(request) = request {
                if !submit(&state, request, resident) {
                    editor.handle_host_event(HostEvent::Status(
                        "sampler-retarget: queue full or bad track".to_string(),
                    ));
                    state.sampler_retargets.mark_dropped(request.track, request.token);
                }
            }
            return;
        }
        if let Some(request) = request {
            loader.waiting.push(Waiting { path: path.clone(), request });
        }
        start_decode(&mut loader, &path);
    });
}

fn keyword_args(args: &[Value]) -> HashMap<String, Value> {
    let mut out = HashMap::new();
    let mut i = 0;
    while i + 1 < args.len() {
        if let Value::Keyword(key) | Value::Symbol(key) = &args[i] {
            out.insert(key.trim_start_matches(':').to_string(), args[i + 1].clone());
        }
        i += 2;
    }
    out
}

fn cell(value: Value) -> Rc<RefCell<Value>> {
    Rc::new(RefCell::new(value))
}

pub(crate) fn register_natives(runtime: &mut Runtime, state: Arc<SequencerState>) {
    let retarget_state = Arc::clone(&state);
    runtime.register_native_with_docs(
        "sampler-retarget",
        "(sampler-retarget track :sample hash-or-path :start frames :loop (start len) :anchor frames :sample-bpm bpm :quantize :now|:beat|:bar :from-beat beat)",
        "Swap what sampler track `track` plays at the next quantize boundary \
         (default :bar; immediate while stopped): sample, start frame and loop \
         region change atomically on the audio thread and the note retriggers, \
         so Beats warp continues from :start in time with the transport while \
         the old audio crossfades out. The boundary is the first one after \
         the request (or after :from-beat, a beat of this Play, 0 its top); \
         a sample still loading when it passes starts as far in as it would \
         have played by then, so retargets made together stay together. The \
         sample loads untrimmed and stays resident. Returns the request \
         token; see sampler-retarget-status.",
        move |args, ctx| {
            let track = match args.first() {
                Some(Value::Number(track)) if *track >= 0.0 => *track as usize,
                _ => return Err("sampler-retarget: expected a track index".into()),
            };
            let kw = keyword_args(&args[1..]);
            let sample = match kw.get("sample") {
                Some(Value::String(s) | Value::Symbol(s)) => s.clone(),
                _ => return Err("sampler-retarget: expected :sample hash-or-path".into()),
            };
            let token = retarget_state.sampler_retargets.next_token();
            retarget_state.sampler_retargets.note_requested(track, token);
            let mut payload = HashMap::new();
            // The boundary is counted from :from-beat (render-timeline beats,
            // 0 = the top of this Play), else from where the next audio
            // block starts, never from whenever the buffer finishes loading.
            if retarget_state.is_playing() {
                let issued = match kw.get("from-beat") {
                    Some(Value::Number(beat)) => *beat,
                    _ => retarget_state
                        .record_frontier_beats_at_instant(std::time::Instant::now())
                        .unwrap_or(0.0),
                };
                payload.insert("issued-beats".to_string(), cell(Value::Number(issued.max(0.0))));
            }
            payload.insert("track".to_string(), cell(Value::Number(track as f64)));
            payload.insert("token".to_string(), cell(Value::Number(token as f64)));
            payload.insert("sample".to_string(), cell(Value::String(sample)));
            for key in ["start", "anchor", "sample-bpm"] {
                if let Some(Value::Number(n)) = kw.get(key) {
                    payload.insert(key.to_string(), cell(Value::Number(*n)));
                }
            }
            if let Some(Value::List(items)) = kw.get("loop") {
                let num = |i: usize| match items.get(i).map(|v| v.borrow().clone()) {
                    Some(Value::Number(n)) => Some(n),
                    _ => None,
                };
                if let (Some(start), Some(len)) = (num(0), num(1)) {
                    payload.insert("loop-start".to_string(), cell(Value::Number(start)));
                    payload.insert("loop-len".to_string(), cell(Value::Number(len)));
                }
            }
            if let Some(Value::Keyword(q) | Value::Symbol(q) | Value::String(q)) = kw.get("quantize") {
                if RetargetQuantize::from_name(q).is_none() {
                    return Err("sampler-retarget: :quantize is :now, :beat or :bar".into());
                }
                payload.insert("quantize".to_string(), cell(Value::String(q.clone())));
            }
            ctx.enqueue_command(HostCommand::Custom {
                name: "sampler-retarget".to_string(),
                payload: Value::Map(payload),
            });
            Ok(Value::Number(token as f64))
        },
    );
    runtime.register_native_with_docs(
        "sampler-preload",
        "(sampler-preload hash-or-path)",
        "Decode a sample in the background and keep it resident, so a later \
         sampler-retarget to it is queued without waiting.",
        move |args, ctx| {
            let sample = match args.first() {
                Some(Value::String(s) | Value::Symbol(s)) => s.clone(),
                _ => return Err("sampler-preload: expected a sample hash or path".into()),
            };
            let mut payload = HashMap::new();
            payload.insert("sample".to_string(), cell(Value::String(sample)));
            ctx.enqueue_command(HostCommand::Custom {
                name: "sampler-preload".to_string(),
                payload: Value::Map(payload),
            });
            Ok(Value::Bool(true))
        },
    );
    runtime.register_native_with_docs(
        "sampler-retarget-status",
        "(sampler-retarget-status track)",
        "Progress of track's retargets: {:requested token :armed token \
         :applied token :applied-beat beat :pending bool :loading bool}. \
         :pending is true from the call until the retarget sounds (or is \
         dropped); :loading while a sample is still decoding.",
        move |args, _ctx| {
            let track = match args.first() {
                Some(Value::Number(track)) if *track >= 0.0 => *track as usize,
                _ => return Err("sampler-retarget-status: expected a track index".into()),
            };
            let status = state.sampler_retargets.status(track);
            let mut map = HashMap::new();
            map.insert("requested".to_string(), cell(Value::Number(status.requested as f64)));
            map.insert("armed".to_string(), cell(Value::Number(status.armed as f64)));
            map.insert("applied".to_string(), cell(Value::Number(status.applied as f64)));
            map.insert("applied-beat".to_string(), cell(Value::Number(status.applied_beat)));
            map.insert("pending".to_string(), cell(Value::Bool(status.pending())));
            map.insert("loading".to_string(), cell(Value::Bool(loading())));
            Ok(Value::Map(map))
        },
    );
}
