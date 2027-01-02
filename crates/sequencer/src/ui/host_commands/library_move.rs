//! File › Move Library… (docs/library-move-spec.md §7, slice L2): save the
//! library as an `.eseqlib` file, or open one, review what it would change
//! and bring it in. The work runs on a worker thread; `poll` hands its
//! progress and results to the window (`eseq.library-move/host-update`).

use crate::values::{list_value, map_value};
use crate::*;
use sequencer::library_move::pair::{self, Beacon, Link, MoveRequest, Nearby, Received, Tag};
use sequencer::library_move::{
    export_archive, human_bytes, import_archive, inventory, missing_from, only_kinds,
    preview_import, ExportOptions, ImportOptions, ImportReport, Kind, LibraryLayout, Manifest,
    Progress, Section, ARCHIVE_EXTENSION,
};
use std::cell::RefCell;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};

pub(super) const COMMANDS: &[&str] = &[
    "library-move-open",
    "library-move-save",
    "library-move-open-file",
    "library-move-import",
    "library-move-pair",
    "library-move-match",
    "library-move-no-match",
    "library-move-pair-go",
    "library-move-cancel",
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
    /// Listening for and announcing to a computer nearby, while the window
    /// is open.
    static BEACON: RefCell<Option<Beacon>> = const { RefCell::new(None) };
    /// The computers the window last showed.
    static NEARBY: RefCell<Vec<Nearby>> = const { RefCell::new(Vec::new()) };
    /// The paired computer's worker, once a link starts.
    static PAIR: RefCell<Option<PairHandle>> = const { RefCell::new(None) };
}

/// What the window asks of the paired computer's worker.
enum LinkCommand {
    Confirm,
    Decline,
    Move(MoveRequest),
}

/// What the paired computer's worker reports.
enum PairEvent {
    Matching {
        peer: String,
        glyphs: [u8; 3],
        notes: [&'static str; 3],
    },
    PeerConfirmed,
    Planned {
        incoming: Manifest,
        report: ImportReport,
        outgoing: Manifest,
    },
    Moving {
        receiving: bool,
        done: u64,
        total: u64,
    },
    Finished {
        received: Option<ImportReport>,
        sent: Option<Received>,
        /// Why the second half of a two-way move stopped, if it did.
        problem: Option<String>,
    },
    /// The link ended before a move: the other person said the codes
    /// differ, closed their window, or the network failed.
    Ended(String),
}

struct PairHandle {
    commands: Sender<LinkCommand>,
    events: Receiver<PairEvent>,
    peer: String,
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
        "library-move-pair" => {
            if PAIR.with(|pair| pair.borrow().is_some()) {
                return;
            }
            let Value::Map(map) = &payload else { return };
            let address = if let Some(id) = map_string(map, "id") {
                NEARBY.with(|nearby| {
                    nearby
                        .borrow()
                        .iter()
                        .find(|computer| computer.id == id)
                        .map(|computer| computer.address)
                })
            } else {
                map_string(map, "address").and_then(|typed| parse_address(&typed))
            };
            let Some(address) = address else {
                return update(
                    editor,
                    map_value([(
                        "message",
                        text("Type the other computer's address as shown in its window, like 192.168.1.20"),
                    )]),
                );
            };
            update(
                editor,
                map_value([("message", text(format!("Connecting to {address}…")))]),
            );
            start_link(editor, Role::Connect(address));
        }
        "library-move-match" => {
            send_to_pair(LinkCommand::Confirm);
            update(editor, map_value([("me-ok", Value::Bool(true))]));
        }
        "library-move-no-match" => {
            send_to_pair(LinkCommand::Decline);
            PAIR.with(|pair| pair.borrow_mut().take());
            update(
                editor,
                map_value([
                    ("step", text("find")),
                    ("paired", Value::Bool(false)),
                    (
                        "message",
                        text("Nothing was sent. If the codes differed, someone else may be on this network; try again."),
                    ),
                ]),
            );
        }
        "library-move-pair-go" => {
            let Value::Map(map) = &payload else { return };
            let direction = map_string(map, "direction").unwrap_or_else(|| "both".into());
            let kinds: Vec<Kind> = match map.get("kinds") {
                Some(list) => match &*list.borrow() {
                    Value::List(items) => items
                        .iter()
                        .filter_map(|item| match &*item.borrow() {
                            Value::String(name) => Kind::from_name(name),
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                },
                _ => vec![
                    Kind::Samples,
                    Kind::Instruments,
                    Kind::Presets,
                    Kind::Curation,
                ],
            };
            send_to_pair(LinkCommand::Move(MoveRequest {
                to_asker: direction != "there",
                to_other: direction != "here",
                kinds,
            }));
        }
        "library-move-cancel" => {
            PAIR.with(|pair| pair.borrow_mut().take());
            BEACON.with(|beacon| beacon.borrow_mut().take());
            NEARBY.with(|nearby| nearby.borrow_mut().clear());
        }
        _ => {}
    }
}

/// `192.168.1.20` or `192.168.1.20:47611`.
fn parse_address(typed: &str) -> Option<std::net::SocketAddr> {
    use std::net::ToSocketAddrs;
    let typed = typed.trim();
    if typed.is_empty() {
        return None;
    }
    let with_port = if typed.contains(':') {
        typed.to_string()
    } else {
        format!("{typed}:{}", pair::PREFERRED_PORT)
    };
    with_port.to_socket_addrs().ok()?.next()
}

fn send_to_pair(command: LinkCommand) {
    PAIR.with(|pair| {
        if let Some(handle) = pair.borrow().as_ref() {
            let _ = handle.commands.send(command);
        }
    });
}

enum Role {
    Connect(std::net::SocketAddr),
    Accept(std::net::TcpStream),
}

fn start_link(editor: &mut Editor, role: Role) {
    let (command_tx, command_rx) = std::sync::mpsc::channel();
    let (event_tx, event_rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("library-pair".into())
        .spawn(move || {
            let failed = event_tx.clone();
            if let Err(error) = link_worker(role, &command_rx, &event_tx) {
                let _ = failed.send(PairEvent::Ended(error));
            }
        });
    match spawned {
        Ok(_) => PAIR.with(|pair| {
            *pair.borrow_mut() = Some(PairHandle {
                commands: command_tx,
                events: event_rx,
                peer: String::new(),
            })
        }),
        Err(error) => editor.show_transient_message(format!("Move library: {error}")),
    }
}

/// The paired computer's side of a move, from handshake to the last file.
fn link_worker(
    role: Role,
    commands: &Receiver<LinkCommand>,
    events: &Sender<PairEvent>,
) -> Result<(), String> {
    let me = pair::computer_name();
    let mut link = match role {
        Role::Connect(address) => Link::connect(address, &me)?,
        Role::Accept(stream) => Link::accept(stream, &me)?,
    };
    let _ = events.send(PairEvent::Matching {
        peer: link.peer_name.clone(),
        glyphs: link.code.glyphs,
        notes: link.code.note_names(),
    });

    // Match: nothing but a yes or no crosses until both people say yes.
    let (mut mine_ok, mut theirs_ok) = (false, false);
    while !(mine_ok && theirs_ok) {
        match commands.try_recv() {
            Ok(LinkCommand::Confirm) if !mine_ok => {
                link.send(Tag::Confirm, false, &[])?;
                mine_ok = true;
            }
            Ok(LinkCommand::Decline) | Err(TryRecvError::Disconnected) => {
                let _ = link.send(Tag::Decline, false, &[]);
                return Ok(());
            }
            _ => {}
        }
        if link.wait_readable(Duration::from_millis(80))? {
            match link.recv()?.0 {
                Tag::Confirm => {
                    theirs_ok = true;
                    let _ = events.send(PairEvent::PeerConfirmed);
                }
                Tag::Decline => {
                    return Err(format!(
                        "{} said the codes didn't match, so nothing was sent.",
                        link.peer_name
                    ))
                }
                _ => return Err("the other computer answered out of turn".into()),
            }
        }
    }

    let layout = layout();
    let mine = inventory(&layout, false)?;
    link.send_json(Tag::Inventory, &mine)?;
    let (tag, more, data) = link.recv()?;
    if tag != Tag::Inventory {
        return Err("the other computer answered out of turn".into());
    }
    let theirs: Manifest = serde_json::from_slice(&link.finish_blob(tag, more, data)?)
        .map_err(|error| format!("couldn't read the other library's list: {error}"))?;
    let incoming = missing_from(&theirs, &mine);
    let outgoing = missing_from(&mine, &theirs);
    let report = preview_import(&layout, &incoming)?;
    let _ = events.send(PairEvent::Planned {
        incoming,
        report,
        outgoing,
    });

    // Choose: wait for either person to press Move.
    let (request, asked_here) = loop {
        match commands.try_recv() {
            Ok(LinkCommand::Move(request)) => {
                link.send_json(Tag::Request, &request)?;
                break (request, true);
            }
            Ok(LinkCommand::Decline) | Err(TryRecvError::Disconnected) => return Ok(()),
            _ => {}
        }
        if link.wait_readable(Duration::from_millis(80))? {
            let (tag, more, data) = link.recv()?;
            let data = link.finish_blob(tag, more, data)?;
            match tag {
                Tag::Request => {
                    let request: MoveRequest = serde_json::from_slice(&data)
                        .map_err(|error| format!("couldn't read the move request: {error}"))?;
                    break (request, false);
                }
                Tag::Decline => {
                    return Err(format!("{} closed the move.", link.peer_name));
                }
                _ => return Err("the other computer answered out of turn".into()),
            }
        }
    };

    // Move: first toward whoever pressed Move, then the other way.
    let mut order = Vec::new();
    if request.to_asker {
        order.push(asked_here);
    }
    if request.to_other {
        order.push(!asked_here);
    }
    let mut received = None;
    let mut sent = None;
    let mut problem = None;
    for receiving in order {
        let tx = events.clone();
        let last = std::sync::Mutex::new(std::time::Instant::now());
        let progress = Progress::new(move |done, total| {
            let mut last = last.lock().unwrap();
            if done == total || last.elapsed() > Duration::from_millis(50) {
                *last = std::time::Instant::now();
                let _ = tx.send(PairEvent::Moving {
                    receiving,
                    done,
                    total,
                });
            }
        });
        let _ = events.send(PairEvent::Moving {
            receiving,
            done: 0,
            total: 0,
        });
        let leg = if receiving {
            let options = ImportOptions {
                progress: Some(progress),
                ..ImportOptions::default()
            };
            link.receive_library(&layout, &options).map(|report| {
                if report.curation.changed() || report.added.contains_key("samples") {
                    let db = sequencer::app_paths::app_paths().sample_db_path();
                    if let Err(error) = sequencer::sample_db::SampleDb::open(&db) {
                        eprintln!("library move: sample index: {error}");
                    }
                }
                received = Some(report);
            })
        } else {
            // List this library again: a leg that just arrived may have
            // replaced an instrument the first list named.
            inventory(&layout, false).and_then(|now| {
                let manifest = only_kinds(&missing_from(&now, &theirs), &request.kinds);
                link.send_library(&layout, &manifest, &Some(progress))
                    .map(|summary| sent = Some(summary))
            })
        };
        if let Err(error) = leg {
            if received.is_none() && sent.is_none() {
                return Err(error);
            }
            // The first leg's files stay; say what the second couldn't do.
            problem = Some(error);
            break;
        }
    }
    let _ = events.send(PairEvent::Finished {
        received,
        sent,
        problem,
    });
    Ok(())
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

/// One row of the review: what arrives, what is already here and, when
/// paired, how many go the other way. `kind` is what leaves it out.
fn row(label: &str, kind: Kind, added: usize, out: usize, detail: String) -> Value {
    map_value([
        ("label", text(label)),
        ("kind", text(kind.name())),
        ("count", Value::Number(added as f64)),
        ("out", Value::Number(out as f64)),
        ("detail", text(detail)),
    ])
}

fn going_out(outgoing: &Manifest, kind: Kind) -> usize {
    match kind {
        Kind::Instruments => outgoing.units.len(),
        Kind::Samples => outgoing.count(Section::Samples),
        _ => outgoing
            .entries
            .iter()
            .filter(|entry| Kind::of(entry) == kind)
            .count(),
    }
}

fn review_rows(report: &ImportReport, manifest: &Manifest, outgoing: Option<&Manifest>) -> Value {
    let added = |section: Section| report.added.get(section.name()).copied().unwrap_or(0);
    let in_file = |section: Section| manifest.count(section);
    let out = |kind: Kind| {
        outgoing
            .map(|outgoing| going_out(outgoing, kind))
            .unwrap_or(0)
    };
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
    let samples_detail = if outgoing.is_some() {
        "matched by content, so copies already on both stay put".to_string()
    } else {
        format!(
            "{} already here, skipped",
            in_file(Section::Samples).saturating_sub(samples)
        )
    };
    let mut rows = vec![
        row(
            "Samples",
            Kind::Samples,
            samples,
            out(Kind::Samples),
            samples_detail,
        ),
        row(
            "Instruments and effects",
            Kind::Instruments,
            units,
            out(Kind::Instruments),
            "source only, compiled for this computer when they play".into(),
        ),
        row(
            "Presets, kits and grooves",
            Kind::Presets,
            other_added,
            out(Kind::Presets),
            String::new(),
        ),
        row(
            "Tags, titles, favorites, packs",
            Kind::Curation,
            0,
            0,
            "combined, never replaced".into(),
        ),
    ];
    if added(Section::Projects) > 0 {
        rows.push(row(
            "Projects",
            Kind::Projects,
            added(Section::Projects),
            0,
            String::new(),
        ));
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
    poll_pairing(editor);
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
                update(editor, map_value([("library", summary_fields(&manifest))]));
                start_beacon(editor, &manifest);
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
                        ("rows", review_rows(&report, &manifest, None)),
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

/// Start listening for and announcing to a computer nearby, describing
/// this library by `manifest`.
fn start_beacon(editor: &mut Editor, manifest: &Manifest) {
    if BEACON.with(|beacon| beacon.borrow().is_some()) {
        return;
    }
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let summary = format!(
        "{} · {}",
        plural(manifest.count(Section::Samples), "sample", "samples"),
        plural(
            manifest.units.len(),
            "instrument or effect",
            "instruments and effects"
        )
    );
    match Beacon::start(&pair::computer_name(), &summary) {
        Ok(beacon) => {
            let here = beacon
                .addresses()
                .iter()
                .map(|address| {
                    if address.port() == pair::PREFERRED_PORT {
                        address.ip().to_string()
                    } else {
                        address.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            let discovery = beacon.discovery_error.clone().unwrap_or_default();
            BEACON.with(|slot| *slot.borrow_mut() = Some(beacon));
            update(
                editor,
                map_value([
                    ("here", text(here)),
                    ("here-name", text(pair::computer_name())),
                    ("discovery", text(discovery)),
                ]),
            );
        }
        Err(error) => update(editor, map_value([("discovery", text(error))])),
    }
}

fn nearby_rows(nearby: &[Nearby]) -> Value {
    list_value(nearby.iter().map(|computer| {
        map_value([
            ("id", text(computer.id.clone())),
            ("name", text(computer.name.clone())),
            ("summary", text(computer.summary.clone())),
        ])
    }))
}

fn poll_pairing(editor: &mut Editor) {
    let paired = PAIR.with(|pair| pair.borrow().is_some());
    let (nearby, incoming) = BEACON.with(|beacon| {
        let mut beacon = beacon.borrow_mut();
        let Some(beacon) = beacon.as_mut() else {
            return (None, None);
        };
        let incoming = if paired { None } else { beacon.accept() };
        (Some(beacon.nearby()), incoming)
    });
    if let Some(nearby) = nearby {
        let changed = NEARBY.with(|last| *last.borrow() != nearby);
        if changed {
            update(editor, map_value([("nearby", nearby_rows(&nearby))]));
            NEARBY.with(|last| *last.borrow_mut() = nearby);
        }
    }
    if let Some(stream) = incoming {
        start_link(editor, Role::Accept(stream));
    }

    let mut events = Vec::new();
    let mut peer = String::new();
    PAIR.with(|pair| {
        let pair = pair.borrow();
        if let Some(handle) = pair.as_ref() {
            peer = handle.peer.clone();
            while let Ok(event) = handle.events.try_recv() {
                events.push(event);
            }
        }
    });
    let last_moving = events
        .iter()
        .rposition(|event| matches!(event, PairEvent::Moving { .. }));
    for (index, event) in events.into_iter().enumerate() {
        match event {
            PairEvent::Matching {
                peer: name,
                glyphs,
                notes,
            } => {
                PAIR.with(|pair| {
                    if let Some(handle) = pair.borrow_mut().as_mut() {
                        handle.peer = name.clone();
                    }
                });
                peer = name.clone();
                if let Err(error) = editor.runtime_mut().eval_str("(eseq.library-move/open)") {
                    editor.show_transient_message(format!("Move library: {error:?}"));
                }
                update(
                    editor,
                    map_value([
                        ("step", text("match")),
                        ("paired", Value::Bool(true)),
                        ("peer", text(name)),
                        (
                            "glyphs",
                            list_value(glyphs.iter().map(|seed| Value::Number(f64::from(*seed)))),
                        ),
                        ("notes", list_value(notes.iter().map(|note| text(*note)))),
                        ("me-ok", Value::Bool(false)),
                        ("peer-ok", Value::Bool(false)),
                        ("message", text("")),
                    ]),
                );
            }
            PairEvent::PeerConfirmed => update(editor, map_value([("peer-ok", Value::Bool(true))])),
            PairEvent::Planned {
                incoming,
                report,
                outgoing,
            } => {
                let out_bytes = outgoing.total_bytes();
                let nothing_in = report.added.is_empty() && report.replaced.is_empty();
                let nothing_out = going_out(&outgoing, Kind::Samples) == 0
                    && outgoing.units.is_empty()
                    && going_out(&outgoing, Kind::Presets) == 0;
                update(
                    editor,
                    map_value([
                        ("step", text("choose")),
                        ("message", text("")),
                        ("file-name", text(peer.clone())),
                        ("rows", review_rows(&report, &incoming, Some(&outgoing))),
                        ("replaced", strings(&display_names(&report.replaced))),
                        ("kept", strings(&display_names(&report.kept_here))),
                        ("arriving", text(human_bytes(report.bytes_added))),
                        ("leaving", text(human_bytes(out_bytes))),
                        ("nothing-new", Value::Bool(nothing_in && nothing_out)),
                        ("direction", text("both")),
                    ]),
                );
            }
            PairEvent::Moving {
                receiving,
                done,
                total,
            } => {
                if Some(index) != last_moving {
                    continue;
                }
                let fraction = if total == 0 {
                    0.0
                } else {
                    done as f64 / total as f64
                };
                update(
                    editor,
                    map_value([
                        ("step", text("move")),
                        (
                            "flow-heading",
                            text(if receiving {
                                format!("Arriving from {peer}")
                            } else {
                                format!("Sending to {peer}")
                            }),
                        ),
                        ("receiving", Value::Bool(receiving)),
                        ("progress", Value::Number(fraction)),
                        (
                            "moved",
                            text(format!("{} of {}", human_bytes(done), human_bytes(total))),
                        ),
                    ]),
                );
            }
            PairEvent::Finished {
                received,
                sent,
                problem,
            } => {
                PAIR.with(|pair| pair.borrow_mut().take());
                let report = received.clone().unwrap_or_default();
                let units = report.added.get("instruments").copied().unwrap_or(0)
                    + report.added.get("effects").copied().unwrap_or(0)
                    + report.replaced.len();
                let samples = report.added.get("samples").copied().unwrap_or(0);
                let sent_line = match &sent {
                    Some(sent) if sent.files > 0 => format!(
                        "{} gets {} from here · {}",
                        peer,
                        if sent.files == 1 {
                            "1 item".to_string()
                        } else {
                            format!("{} items", sent.files)
                        },
                        human_bytes(sent.bytes)
                    ),
                    Some(_) => format!("{peer} already had everything from here."),
                    None => String::new(),
                };
                update(
                    editor,
                    map_value([
                        ("step", text("arrive")),
                        ("progress", Value::Number(1.0)),
                        (
                            "arrived-title",
                            text(match (&received, &sent, &problem) {
                                (Some(_), Some(_), None) => "Both libraries match",
                                (Some(_), _, _) => "Your library is here",
                                _ => "Sent",
                            }),
                        ),
                        ("arrived-samples", Value::Number(samples as f64)),
                        ("arrived-units", Value::Number(units as f64)),
                        ("arrived-size", text(human_bytes(report.bytes_added))),
                        ("sent", text(sent_line)),
                        ("message", text(problem.unwrap_or_default())),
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
                        ("bloom", Value::Number(0.0)),
                    ]),
                );
                BLOOM.with(|bloom| *bloom.borrow_mut() = Some(std::time::Instant::now()));
                if let Some(report) = &received {
                    after_import(editor, report);
                }
            }
            PairEvent::Ended(reason) => {
                PAIR.with(|pair| pair.borrow_mut().take());
                update(
                    editor,
                    map_value([
                        ("step", text("find")),
                        ("paired", Value::Bool(false)),
                        ("message", text(reason)),
                    ]),
                );
            }
        }
    }
}
