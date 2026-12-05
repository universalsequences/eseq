//! Songs and stems for Lisp (spores-spec §3, §4.2): the query natives, the
//! stem job natives, the remembered "Split stems & analyse" preference, and
//! the event-loop poll that redraws while jobs run.
//!
//! A song or stem argument is a sample hash or a sample path
//! (`samples/<hash>.wav`, as browser rows carry).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use eseqlisp::vm::Value;
use eseqlisp::Runtime;
use sequencer::sample_db::analysis_doc::{AnalysisPatch, Segment};
use sequencer::sample_db::store::sample_ref;
use sequencer::sample_db::SampleDb;
use sequencer::stem_jobs::{self, JobStatus};

use crate::values::{list_value, map_value};

// ── Preference ──────────────────────────────────────────────────────────

fn preference_path() -> std::path::PathBuf {
    sequencer::app_paths::app_paths().preferences_path().with_file_name("sample-import.json")
}

/// Whether the import modal starts with "Split stems & analyse" on.
pub(crate) fn split_stems_preference() -> bool {
    std::fs::read(preference_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|prefs| prefs.get("split_stems").and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

pub(crate) fn save_split_stems_preference(on: bool) {
    let path = preference_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, serde_json::json!({ "split_stems": on }).to_string());
}

// ── Arguments and values ────────────────────────────────────────────────

/// The hash a song/stem argument names.
fn hash_arg(args: &[Value], index: usize) -> Option<String> {
    let text = match args.get(index) {
        Some(Value::String(text)) | Some(Value::Keyword(text)) => text.trim(),
        _ => return None,
    };
    let hash = if text.contains('/') || text.contains('.') {
        Path::new(text).file_stem()?.to_str()?
    } else {
        text
    };
    sequencer::sample_db::is_content_hash(hash).then(|| hash.to_ascii_lowercase())
}

fn text_arg(args: &[Value], index: usize) -> Option<String> {
    match args.get(index) {
        Some(Value::String(text)) | Some(Value::Keyword(text)) if !text.trim().is_empty() => {
            Some(text.trim().to_string())
        }
        _ => None,
    }
}

fn text(value: Option<String>) -> Value {
    value.map(Value::String).unwrap_or(Value::Nil)
}

fn num(value: Option<f64>) -> Value {
    value.map(Value::Number).unwrap_or(Value::Nil)
}

/// JSON as Lisp data, `snake_case` keys as `:kebab-case`.
fn json_to_value(json: &serde_json::Value) -> Value {
    use serde_json::Value as Json;
    let cell = |value| Rc::new(RefCell::new(value));
    match json {
        Json::Null => Value::Nil,
        Json::Bool(value) => Value::Bool(*value),
        Json::Number(number) => Value::Number(number.as_f64().unwrap_or(0.0)),
        Json::String(text) => Value::String(text.clone()),
        Json::Array(items) => Value::List(items.iter().map(|item| cell(json_to_value(item))).collect()),
        Json::Object(entries) => Value::Map(
            entries
                .iter()
                .map(|(key, value)| (key.replace('_', "-"), cell(json_to_value(value))))
                .collect::<HashMap<_, _>>(),
        ),
    }
}

fn map_get(map: &Value, key: &str) -> Option<Value> {
    match map {
        Value::Map(entries) => entries.get(key).map(|value| value.borrow().clone()),
        _ => None,
    }
}

fn map_num(map: &Value, key: &str) -> Option<f64> {
    match map_get(map, key)? {
        Value::Number(number) => Some(number),
        _ => None,
    }
}

thread_local! {
    /// The UI thread's read connection (`SampleDb` is not `Send`).
    static READER: RefCell<Option<SampleDb>> = const { RefCell::new(None) };
}

fn with_reader<T>(f: impl FnOnce(&SampleDb) -> Result<T, String>) -> Result<T, String> {
    READER.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            let path = sequencer::app_paths::app_paths().sample_db_path();
            *slot = Some(SampleDb::open_read_only(&path).map_err(|error| format!("failed to open the sample library: {error}"))?);
        }
        f(slot.as_ref().expect("reader opened"))
    })
}

fn with_writer<T>(f: impl FnOnce(&mut SampleDb) -> rusqlite::Result<T>) -> Result<T, String> {
    let path = sequencer::app_paths::app_paths().sample_db_path();
    let mut db = SampleDb::open(&path).map_err(|error| format!("failed to open the sample library: {error}"))?;
    f(&mut db).map_err(|error| error.to_string())
}

fn stem_pair(role: String, hash: String) -> Value {
    list_value([Value::String(role), Value::String(hash)])
}

/// A song with stems as a browser tree item's children: one row per role.
fn stem_items(db: &SampleDb, song: &str) -> Result<Value, String> {
    let stems = db.song_stems(song, None).map_err(|error| error.to_string())?;
    Ok(list_value(stems.into_iter().map(|stem| {
        map_value([
            ("label", Value::String(stem.role.clone())),
            ("path", Value::String(sample_ref(&stem.hash))),
            ("role", Value::String(stem.role)),
            ("icon", Value::Keyword("waveform".into())),
        ])
    })))
}

fn job_value(job: &stem_jobs::JobView) -> Value {
    map_value([
        ("song", Value::String(job.request.song.clone())),
        ("path", Value::String(sample_ref(&job.request.song))),
        ("title", text(job.request.title.clone())),
        ("recipe", Value::String(job.request.recipe.clone())),
        ("status", Value::Keyword(job.state.status.name().into())),
        ("progress", Value::Number(job.state.progress)),
        ("stage", Value::String(job.state.stage.clone())),
        ("error", text(job.state.error.clone())),
    ])
}

/// Queue a stem job for `song` (hash), titled from the library.
pub(crate) fn enqueue_stem_job(song: &str, title: Option<&str>, force: bool) -> Result<bool, String> {
    let title = match title {
        Some(title) => Some(title.to_string()),
        None => with_reader(|db| db.title_for_hash(song).map_err(|error| error.to_string())).ok().flatten(),
    };
    stem_jobs::host().enqueue(song, title.as_deref(), None, force)
}

// ── Natives ─────────────────────────────────────────────────────────────

pub(crate) fn register_stem_natives(runtime: &mut Runtime) {
    runtime.register_native_with_docs(
        "song-stems",
        "(song-stems song [recipe])",
        "The stems of a song (hash or sample path) from recipe, else its current stem set: a list of (role hash), vocals drums bass other first. Empty for a sample with no stems.",
        |args, _ctx| {
            let Some(song) = hash_arg(&args, 0) else { return Ok(Value::List(vec![])) };
            let recipe = text_arg(&args, 1);
            with_reader(|db| {
                let stems = db.song_stems(&song, recipe.as_deref()).map_err(|error| error.to_string())?;
                Ok(list_value(stems.into_iter().map(|stem| stem_pair(stem.role, stem.hash))))
            })
        },
    );
    runtime.register_native_with_docs(
        "songs-query",
        "(songs-query [query])",
        "Songs that have stems, by title (narrowed to titles containing query): each a map of :hash :path :title :bpm :key :duration-ms :roles (current set) and :recipes (current first).",
        |args, _ctx| {
            let query = text_arg(&args, 0);
            with_reader(|db| {
                let songs = db.songs_with_stems(query.as_deref()).map_err(|error| error.to_string())?;
                Ok(list_value(songs.into_iter().map(|song| {
                    map_value([
                        ("path", Value::String(sample_ref(&song.hash))),
                        ("hash", Value::String(song.hash)),
                        ("title", text(song.title)),
                        ("bpm", num(song.bpm)),
                        ("key", text(song.key)),
                        ("duration-ms", num(song.duration_ms)),
                        ("roles", list_value(song.roles.into_iter().map(Value::String))),
                        ("recipes", list_value(song.recipes.into_iter().map(Value::String))),
                    ])
                })))
            })
        },
    );
    runtime.register_native_with_docs(
        "sample-parent",
        "(sample-parent sample)",
        "How a derived sample was made: a map of :method (\"stem\", \"region\", \"freeze\", \"resample\"), :parent (hash or nil), :parent-path (nil when the parent left the library), :parent-title, :role and :recipe (stems). nil for a sample made from nothing.",
        |args, _ctx| {
            let Some(hash) = hash_arg(&args, 0) else { return Ok(Value::Nil) };
            with_reader(|db| {
                let Some(derivation) = db.derivation_for(&hash).map_err(|error| error.to_string())? else {
                    return Ok(Value::Nil);
                };
                let parent_path =
                    derivation.parent_hash.as_deref().filter(|_| derivation.parent_in_library).map(sample_ref);
                Ok(map_value([
                    ("method", Value::String(derivation.method)),
                    ("parent", text(derivation.parent_hash)),
                    ("parent-path", text(parent_path)),
                    ("parent-title", text(derivation.parent_title)),
                    ("role", text(derivation.role)),
                    ("recipe", text(derivation.recipe)),
                ]))
            })
        },
    );
    runtime.register_native_with_docs(
        "song-analysis",
        "(song-analysis song [recipe])",
        "A song's analysis document with the user's corrections applied, as Lisp data: :bpm :beats :downbeats :beat-positions (seconds and bar positions), :segments (each :start :end :label), :loudness (role -> LUFS per segment), :key (:value :scores), :stems (role -> hash), :recipe, :sample-rate, :duration-frames, :notes-ref. nil when the song has not been analysed.",
        |args, _ctx| {
            let Some(song) = hash_arg(&args, 0) else { return Ok(Value::Nil) };
            let recipe = text_arg(&args, 1);
            with_reader(|db| match db.song_analysis(&song, recipe.as_deref())? {
                Some(doc) => Ok(json_to_value(&serde_json::to_value(&doc).map_err(|error| error.to_string())?)),
                None => Ok(Value::Nil),
            })
        },
    );
    runtime.register_native_with_docs(
        "song-analysis-patch",
        "(song-analysis-patch song corrections [recipe])",
        "Correct a song's analysis (journaled, per recipe; the current one by default). corrections is a map of :downbeat-offset-s (seconds added to the grid), :bpm-scale (0.5 half time, 2 double) and :segments (a list of :start :end :label maps replacing the sections). Returns true.",
        |args, _ctx| {
            let Some(song) = hash_arg(&args, 0) else { return Ok(Value::Bool(false)) };
            let corrections = args.get(1).cloned().unwrap_or(Value::Nil);
            let segments = match map_get(&corrections, "segments") {
                Some(Value::List(items)) => Some(
                    items
                        .iter()
                        .map(|item| {
                            let item = item.borrow();
                            Segment {
                                start: map_num(&item, "start").unwrap_or(0.0),
                                end: map_num(&item, "end").unwrap_or(0.0),
                                label: match map_get(&item, "label") {
                                    Some(Value::String(label)) | Some(Value::Keyword(label)) => label,
                                    _ => String::new(),
                                },
                            }
                        })
                        .collect(),
                ),
                _ => None,
            };
            let recipe = match text_arg(&args, 2) {
                Some(recipe) => recipe,
                None => with_reader(|db| db.stem_recipes(&song).map_err(|error| error.to_string()))?
                    .into_iter()
                    .next()
                    .ok_or_else(|| "this song has no analysis to correct".to_string())?,
            };
            let patch = AnalysisPatch {
                song,
                recipe,
                downbeat_offset_s: map_num(&corrections, "downbeat-offset-s"),
                bpm_scale: map_num(&corrections, "bpm-scale"),
                segments,
            };
            with_writer(|db| db.patch_analysis(patch))?;
            Ok(Value::Bool(true))
        },
    );
    runtime.register_native_with_docs(
        "stem-song-index",
        "(stem-song-index)",
        "Every song with stems, keyed by its sample path: a map of path -> (dict :stems (tree items, one per role) :recipes (current first)). The browser nests a song's stems under it with this.",
        |_args, _ctx| {
            with_reader(|db| {
                let songs = db.songs_with_stems(None).map_err(|error| error.to_string())?;
                let mut index = HashMap::new();
                for song in songs {
                    let entry = map_value([
                        ("stems", stem_items(db, &song.hash)?),
                        ("recipes", list_value(song.recipes.into_iter().map(Value::String))),
                    ]);
                    index.insert(sample_ref(&song.hash), Rc::new(RefCell::new(entry)));
                }
                Ok(Value::Map(index))
            })
        },
    );
    runtime.register_native_with_docs(
        "stem-jobs",
        "(stem-jobs)",
        "The stem split & analysis jobs, oldest first: each a map of :song :path :title :recipe :status (:queued :running :done :failed) :progress (0..1) :stage and :error.",
        |_args, _ctx| Ok(list_value(stem_jobs::host().jobs().iter().map(job_value))),
    );
    runtime.register_native_with_docs(
        "stem-split",
        "(stem-split sample [force])",
        "Queue splitting a sample into stems and analysing it with the local stem tools. Idempotent: a song already split (or queued) is left alone unless force (Re-analyse). Returns true when a job was queued.",
        |args, _ctx| {
            let Some(song) = hash_arg(&args, 0) else { return Err("stem-split expects a sample".into()) };
            let force = matches!(args.get(1), Some(Value::Bool(true)));
            Ok(Value::Bool(enqueue_stem_job(&song, None, force)?))
        },
    );
    runtime.register_native_with_docs(
        "stem-choose-set",
        "(stem-choose-set song recipe)",
        "Make recipe the song's current stem set (nil: the newest). Journaled.",
        |args, _ctx| {
            let Some(song) = hash_arg(&args, 0) else { return Ok(Value::Bool(false)) };
            let recipe = text_arg(&args, 1);
            with_writer(|db| db.choose_stem_set(&song, recipe.as_deref()))?;
            Ok(Value::Bool(true))
        },
    );
    runtime.register_native_with_docs(
        "stem-delete-song",
        "(stem-delete-song song)",
        "Delete a song and all its stems from the library and the store. Returns how many samples went.",
        |args, _ctx| {
            let Some(song) = hash_arg(&args, 0) else { return Ok(Value::Number(0.0)) };
            let removed = with_writer(|db| db.delete_song_and_stems(&song))?;
            Ok(Value::Number(removed.len() as f64))
        },
    );
}

// ── Event-loop poll ─────────────────────────────────────────────────────

thread_local! {
    static SEEN_GENERATION: Cell<u64> = const { Cell::new(0) };
    static SEEN_DONE: Cell<usize> = const { Cell::new(0) };
}

/// Redraw when a job moved, and refresh the sample browser when one
/// finished (its stems are new rows). Starts the job host on first call, so
/// jobs left from the last session resume at startup.
pub(crate) fn poll_stem_jobs(editor: &mut eseqlisp::Editor) {
    let host = stem_jobs::host();
    let generation = host.generation();
    if SEEN_GENERATION.with(|seen| seen.replace(generation)) == generation {
        return;
    }
    let done = host.jobs().iter().filter(|job| job.state.status == JobStatus::Done).count();
    let finished = SEEN_DONE.with(|seen| seen.replace(done)) != done;
    // The browser's progress rows read `stem-jobs`; bumping its epoch
    // makes them read again.
    let _ = editor.runtime_mut().eval_str("(eseq.browser/stem-jobs-changed)");
    editor.runtime_mut().run_reactive_cycle();
    if finished {
        let _ = crate::edit_sessions::refresh_sample_browser_buffer(editor);
    }
    editor.refresh_runtime_side_effects();
    editor.mark_needs_redraw();
}
