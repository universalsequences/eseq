//! File › Move Library… (docs/library-move-spec.md §7, slice L2): save the
//! library as an `.eseqlib` file, or open one, review what it would change
//! and bring it in. The work runs on a worker thread; `poll` hands its
//! progress and results to the window (`eseq.library-move/host-update`).

use crate::values::{list_value, map_value};
use crate::*;
use sequencer::library_move::{
    export_archive, human_bytes, import_archive, inventory, ExportOptions, ImportOptions,
    ImportReport, LibraryLayout, Manifest, Progress, Section, ARCHIVE_EXTENSION,
};
use std::cell::RefCell;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};

pub(super) const COMMANDS: &[&str] = &[
    "library-move-open",
    "library-move-save",
    "library-move-open-file",
    "library-move-import",
];

enum Event {
    Summary(Result<Manifest, String>),
    Progress(u64, u64),
    Saved(Result<(PathBuf, u64), String>),
    Planned(Result<(PathBuf, ImportReport, Manifest), String>),
    Imported(Result<ImportReport, String>),
}

thread_local! {
    static JOB: RefCell<Option<Receiver<Event>>> = const { RefCell::new(None) };
    /// Counting the library for the first screen runs beside a move, so a
    /// quick click on Save or Open never waits for it.
    static SUMMARY: RefCell<Option<Receiver<Event>>> = const { RefCell::new(None) };
    /// The library file the window is reviewing.
    static FILE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    /// When the arrive step's instruments started to bloom.
    static BLOOM: RefCell<Option<std::time::Instant>> = const { RefCell::new(None) };
}

/// How long the arrived instruments take to bloom, one after another.
const BLOOM_SECONDS: f64 = 3.0;

fn layout() -> LibraryLayout {
    LibraryLayout::from_app_paths(sequencer::app_paths::app_paths())
}

/// Hand fields to the window. Unknown fields are ignored there.
fn update(editor: &mut Editor, fields: Value) {
    let result = editor
        .runtime_mut()
        .invoke_global("eseq.library-move/host-update", vec![fields]);
    if let Err(error) = result {
        editor.show_transient_message(format!("Move library: {error:?}"));
    }
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.mark_needs_redraw();
}

fn text(value: impl Into<String>) -> Value {
    Value::String(value.into())
}

fn spawn(editor: &mut Editor, name: &str, work: impl FnOnce(Sender<Event>) + Send + 'static) {
    if JOB.with(|job| job.borrow().is_some()) {
        editor.show_transient_message("A library move is already running");
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    match std::thread::Builder::new()
        .name(name.into())
        .spawn(move || work(tx))
    {
        Ok(_) => JOB.with(|job| *job.borrow_mut() = Some(rx)),
        Err(error) => editor.show_transient_message(format!("Move library: {error}")),
    }
}

fn progress_to(tx: &Sender<Event>) -> Progress {
    let tx = tx.clone();
    let last = std::sync::Mutex::new(std::time::Instant::now());
    Progress::new(move |done, total| {
        // A file at a time can be thousands a second; the window needs a
        // few updates a second.
        let mut last = last.lock().unwrap();
        if done == total || last.elapsed() > Duration::from_millis(50) {
            *last = std::time::Instant::now();
            let _ = tx.send(Event::Progress(done, total));
        }
    })
}

fn path_from(payload: &Value) -> Option<PathBuf> {
    let Value::Map(map) = payload else {
        return None;
    };
    map_string(map, "path")
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

/// A default place for a new library file: the Desktop when there is one.
fn suggested_save_path() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let desktop = home.join("Desktop");
    let dir = if desktop.is_dir() { desktop } else { home };
    let host = std::env::var("HOSTNAME")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "library".into());
    dir.join(format!("eseq-{host}.{ARCHIVE_EXTENSION}"))
}

pub(super) fn handle(
    name: &str,
    payload: Value,
    _app: &mut app::App,
    editor: &mut Editor,
    _ctx: &mut LoopCtx<'_>,
) {
    match name {
        "library-move-open" => {
            update(
                editor,
                map_value([
                    ("step", text("find")),
                    ("native-dialogs", Value::Bool(cfg!(target_os = "macos"))),
                    (
                        "save-path",
                        text(suggested_save_path().display().to_string()),
                    ),
                ]),
            );
            if let Err(error) = editor.runtime_mut().eval_str("(eseq.library-move/open)") {
                editor.show_transient_message(format!("Move library: {error:?}"));
            }
            if SUMMARY.with(|summary| summary.borrow().is_none()) {
                let (tx, rx) = std::sync::mpsc::channel();
                let spawned = std::thread::Builder::new()
                    .name("library-inventory".into())
                    .spawn(move || {
                        let _ = tx.send(Event::Summary(inventory(&layout(), false)));
                    });
                if spawned.is_ok() {
                    SUMMARY.with(|summary| *summary.borrow_mut() = Some(rx));
                }
            }
        }
        "library-move-save" => {
            let path = match path_from(&payload) {
                Some(path) => Some(path),
                None => {
                    match crate::application_menu::choose_library_save_path(&suggested_save_path())
                    {
                        Ok(path) => path,
                        Err(error) => return update(editor, map_value([("message", text(error))])),
                    }
                }
            };
            let Some(mut path) = path else { return };
            if path.extension().is_none() {
                path.set_extension(ARCHIVE_EXTENSION);
            }
            update(
                editor,
                map_value([
                    ("step", text("saving")),
                    ("progress", Value::Number(0.0)),
                    ("message", text("")),
                ]),
            );
            spawn(editor, "library-export", move |tx| {
                let options = ExportOptions {
                    progress: Some(progress_to(&tx)),
                    ..ExportOptions::default()
                };
                let result = export_archive(&layout(), &path, &options)
                    .map(|report| (report.path, report.bytes));
                let _ = tx.send(Event::Saved(result));
            });
        }
        "library-move-open-file" => {
            let path = match path_from(&payload) {
                Some(path) => Some(path),
                None => match crate::application_menu::choose_library_file_path() {
                    Ok(path) => path,
                    Err(error) => return update(editor, map_value([("message", text(error))])),
                },
            };
            let Some(path) = path else { return };
            update(
                editor,
                map_value([("message", text("Reading the library file…"))]),
            );
            spawn(editor, "library-plan", move |tx| {
                let result = (|| {
                    let manifest = sequencer::library_move::read_archive_manifest(&path)?;
                    let options = ImportOptions {
                        dry_run: true,
                        ..ImportOptions::default()
                    };
                    let report = import_archive(&layout(), &path, &options)?;
                    Ok((path, report, manifest))
                })();
                let _ = tx.send(Event::Planned(result));
            });
        }
        "library-move-import" => {
            // The file the window reviewed, or one named outright (scripts
            // and agents skip the review).
            let Some(path) =
                path_from(&payload).or_else(|| FILE.with(|file| file.borrow().clone()))
            else {
                return update(
                    editor,
                    map_value([("message", text("Open a library file first"))]),
                );
            };
            update(
                editor,
                map_value([
                    ("step", text("move")),
                    ("progress", Value::Number(0.0)),
                    ("message", text("")),
                ]),
            );
            spawn(editor, "library-import", move |tx| {
                let options = ImportOptions {
                    progress: Some(progress_to(&tx)),
                    ..ImportOptions::default()
                };
                let result = import_archive(&layout(), &path, &options);
                // Replay the sample index here, off the UI thread: with
                // thousands of new facts it takes a while.
                if let Ok(report) = &result {
                    if report.curation.changed() || report.added.contains_key("samples") {
                        let db = sequencer::app_paths::app_paths().sample_db_path();
                        if let Err(error) = sequencer::sample_db::SampleDb::open(&db) {
                            eprintln!("library move: sample index: {error}");
                        }
                    }
                }
                let _ = tx.send(Event::Imported(result));
            });
        }
        _ => {}
    }
}

fn count_of(manifest: &Manifest, sections: &[Section]) -> usize {
    manifest
        .entries
        .iter()
        .filter(|entry| entry.unit.is_none() && sections.contains(&entry.section))
        .count()
}

fn summary_fields(manifest: &Manifest) -> Value {
    map_value([
        (
            "samples",
            Value::Number(manifest.count(Section::Samples) as f64),
        ),
        ("units", Value::Number(manifest.units.len() as f64)),
        (
            "presets",
            Value::Number(count_of(
                manifest,
                &[
                    Section::Presets,
                    Section::Kits,
                    Section::Grooves,
                    Section::Sounds,
                    Section::FilterTables,
                ],
            ) as f64),
        ),
        ("size", text(human_bytes(manifest.total_bytes()))),
    ])
}

/// One row of the review: what arrives and what is already here.
fn row(label: &str, added: usize, detail: String) -> Value {
    map_value([
        ("label", text(label)),
        ("count", Value::Number(added as f64)),
        ("detail", text(detail)),
    ])
}

fn review_rows(report: &ImportReport, manifest: &Manifest) -> Value {
    let added = |section: Section| report.added.get(section.name()).copied().unwrap_or(0);
    let in_file = |section: Section| manifest.count(section);
    let samples = added(Section::Samples);
    let units = added(Section::Instruments) + added(Section::Effects);
    let others = [
        Section::Presets,
        Section::Kits,
        Section::Grooves,
        Section::Sounds,
        Section::FilterTables,
        Section::Assets,
    ];
    let other_added: usize = others.iter().map(|section| added(*section)).sum();
    let mut rows = vec![
        row(
            "Samples",
            samples,
            format!(
                "{} already here, skipped",
                in_file(Section::Samples).saturating_sub(samples)
            ),
        ),
        row(
            "Instruments and effects",
            units,
            "source only, compiled for this computer when they play".into(),
        ),
        row("Presets, kits and grooves", other_added, String::new()),
        row(
            "Tags, titles, favorites, packs",
            0,
            "combined, never replaced".into(),
        ),
    ];
    if added(Section::Audio) > 0 {
        rows.insert(1, row("Audio clips", added(Section::Audio), String::new()));
    }
    if added(Section::Projects) > 0 {
        rows.push(row("Projects", added(Section::Projects), String::new()));
    }
    list_value(rows)
}

fn strings(items: &[String]) -> Value {
    list_value(items.iter().map(|item| text(item.clone())))
}

/// The name a user knows an item by: `instruments/Synths/Wobble` → `Wobble`.
fn display_names(items: &[String]) -> Vec<String> {
    items
        .iter()
        .map(|item| {
            let name = item.rsplit('/').next().unwrap_or(item);
            name.strip_suffix(".lisp").unwrap_or(name).to_string()
        })
        .collect()
}

pub(crate) fn poll(editor: &mut Editor) {
    let bloom = BLOOM.with(|bloom| {
        let started = (*bloom.borrow())?;
        let fraction = (started.elapsed().as_secs_f64() / BLOOM_SECONDS).min(1.0);
        if fraction >= 1.0 {
            *bloom.borrow_mut() = None;
        }
        Some(fraction)
    });
    if let Some(fraction) = bloom {
        update(editor, map_value([("bloom", Value::Number(fraction))]));
    }
    let mut events = Vec::new();
    SUMMARY.with(|summary| {
        let mut summary = summary.borrow_mut();
        if let Some(rx) = summary.as_ref() {
            match rx.try_recv() {
                Ok(event) => {
                    events.push(event);
                    *summary = None;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => *summary = None,
            }
        }
    });
    let finished = JOB.with(|job| {
        let mut job = job.borrow_mut();
        let Some(rx) = job.as_ref() else { return false };
        loop {
            match rx.try_recv() {
                Ok(event) => events.push(event),
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    *job = None;
                    return true;
                }
            }
        }
    });
    // Only the newest progress of a batch matters.
    let last_progress = events
        .iter()
        .rposition(|event| matches!(event, Event::Progress(..)));
    for (index, event) in events.into_iter().enumerate() {
        match event {
            Event::Progress(done, total) => {
                if Some(index) == last_progress {
                    let fraction = if total == 0 {
                        1.0
                    } else {
                        done as f64 / total as f64
                    };
                    update(
                        editor,
                        map_value([
                            ("progress", Value::Number(fraction)),
                            (
                                "moved",
                                text(format!("{} of {}", human_bytes(done), human_bytes(total))),
                            ),
                        ]),
                    );
                }
            }
            Event::Summary(Ok(manifest)) => {
                update(editor, map_value([("library", summary_fields(&manifest))]))
            }
            Event::Summary(Err(error)) => update(editor, map_value([("message", text(error))])),
            Event::Saved(Ok((path, bytes))) => update(
                editor,
                map_value([
                    ("step", text("saved")),
                    ("progress", Value::Number(1.0)),
                    (
                        "file-name",
                        text(
                            path.file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                        ),
                    ),
                    ("file-path", text(path.display().to_string())),
                    ("moved", text(human_bytes(bytes))),
                ]),
            ),
            Event::Saved(Err(error)) => update(
                editor,
                map_value([
                    ("step", text("find")),
                    ("message", text(format!("Couldn't save: {error}"))),
                ]),
            ),
            Event::Planned(Ok((path, report, manifest))) => {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                FILE.with(|file| *file.borrow_mut() = Some(path));
                let arriving = report.bytes_added;
                update(
                    editor,
                    map_value([
                        ("step", text("choose")),
                        ("message", text("")),
                        ("file-name", text(name)),
                        ("rows", review_rows(&report, &manifest)),
                        ("replaced", strings(&display_names(&report.replaced))),
                        ("kept", strings(&display_names(&report.kept_here))),
                        ("arriving", text(human_bytes(arriving))),
                        (
                            "nothing-new",
                            Value::Bool(report.added.is_empty() && report.replaced.is_empty()),
                        ),
                    ]),
                );
            }
            Event::Planned(Err(error)) => update(editor, map_value([("message", text(error))])),
            Event::Imported(Ok(report)) => {
                let units = report.added.get("instruments").copied().unwrap_or(0)
                    + report.added.get("effects").copied().unwrap_or(0)
                    + report.replaced.len();
                let samples = report.added.get("samples").copied().unwrap_or(0);
                update(
                    editor,
                    map_value([
                        ("step", text("arrive")),
                        ("progress", Value::Number(1.0)),
                        ("arrived-samples", Value::Number(samples as f64)),
                        ("arrived-units", Value::Number(units as f64)),
                        ("arrived-size", text(human_bytes(report.bytes_added))),
                        (
                            "previous",
                            text(
                                report
                                    .previous_versions
                                    .as_ref()
                                    .map(|p| p.display().to_string())
                                    .unwrap_or_default(),
                            ),
                        ),
                        (
                            "tags-added",
                            Value::Number(report.curation.tags_added as f64),
                        ),
                        ("bloom", Value::Number(0.0)),
                    ]),
                );
                BLOOM.with(|bloom| *bloom.borrow_mut() = Some(std::time::Instant::now()));
                after_import(editor, &report);
            }
            Event::Imported(Err(error)) => update(
                editor,
                map_value([
                    ("step", text("choose")),
                    ("message", text(format!("Nothing changed: {error}"))),
                ]),
            ),
        }
    }
    if finished {
        editor.mark_needs_redraw();
    }
}

/// The library changed under the running app: relist the sample browser
/// (the worker already replayed the index). The user-tier watcher relists
/// instruments and effects on its own.
fn after_import(editor: &mut Editor, report: &ImportReport) {
    if report.curation.changed() || report.added.contains_key("samples") {
        let _ = refresh_sample_browser_buffer(editor);
    }
}
