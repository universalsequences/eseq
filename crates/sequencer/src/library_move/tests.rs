use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::curation::{merge_journal_text, CurationReport};
use super::*;

fn write(root: &Path, path: &str, bytes: &[u8]) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, bytes).unwrap();
}

fn set_mtime(root: &Path, path: &str, secs: u64) {
    let file = fs::OpenOptions::new()
        .write(true)
        .open(root.join(path))
        .unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

/// A small library: two samples, a stem, an instrument folder, a flat
/// effect, a preset, curation, and things that must never move.
fn studio(root: &Path) {
    write(root, "samples/aaaa.wav", b"kick");
    write(root, "samples/bbbb.flac", b"long stem");
    write(root, "sample-assets/cccc.jpg", b"cover");
    write(root, "audio/dddd.wav", b"take");
    write(
        root,
        "samples.jsonl",
        b"{\"kind\":\"sample\",\"hash\":\"aaaa\",\"title\":\"Kick\",\"tags\":[\"drums\"],\"favorited\":false}\n\
{\"kind\":\"sample\",\"hash\":\"bbbb\",\"title\":null,\"tags\":[],\"favorited\":false}\n\
{\"kind\":\"derivation\",\"hash\":\"bbbb\",\"method\":\"stem\",\"parent\":\"eeee\",\"role\":\"drums\",\"recipe\":\"htdemucs\"}\n",
    );
    write(
        root,
        "sample-packs.json",
        br#"{"packs":[{"name":"Breaks","samples":["aaaa"]}]}"#,
    );
    write(
        root,
        "instruments/Synths/Wobble/dsp.lisp",
        b"(param cutoff)",
    );
    write(root, "instruments/Synths/Wobble/ui.lisp", b"(knob cutoff)");
    write(root, "instruments/Synths/Wobble/preview-1.wav", b"junk");
    write(root, "instruments/Synths/Wobble/build-cache/x.o", b"junk");
    write(root, "instruments/Synths/Wobble.presets", b"bank");
    write(root, "effects/grit.lisp", b"(def out (tanh in))");
    write(root, "presets/racks/kit.json", b"{}");
    write(root, "projects/song.json", b"{}");
    write(root, "samples.db", b"derived");
    write(root, "drag-exports/Kick.wav", b"copy");
}

fn export_to(layout: &LibraryLayout, dir: &Path, options: &ExportOptions) -> PathBuf {
    let out = dir.join("move.eseqlib");
    export_archive(layout, &out, options).unwrap();
    out
}

#[test]
fn inventory_lists_the_library_and_nothing_derived() {
    let dir = tempfile::tempdir().unwrap();
    studio(dir.path());
    let manifest = inventory(&LibraryLayout::single(dir.path()), false).unwrap();
    let paths: Vec<&str> = manifest
        .entries
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "audio/dddd.wav",
            "effects/grit.lisp",
            "instruments/Synths/Wobble.presets",
            "instruments/Synths/Wobble/dsp.lisp",
            "instruments/Synths/Wobble/ui.lisp",
            "presets/racks/kit.json",
            "sample-assets/cccc.jpg",
            "sample-packs.json",
            "samples.jsonl",
            "samples/aaaa.wav",
            "samples/bbbb.flac",
        ]
    );
    let units: Vec<(&str, bool)> = manifest
        .units
        .iter()
        .map(|unit| (unit.path.as_str(), unit.flat))
        .collect();
    assert_eq!(
        units,
        [
            ("effects/grit.lisp", true),
            ("instruments/Synths/Wobble", false)
        ]
    );
    let sample = manifest
        .entries
        .iter()
        .find(|entry| entry.path == "samples/aaaa.wav")
        .unwrap();
    assert_eq!(sample.sha256, None, "store files are listed by name");
    let with_projects = inventory(&LibraryLayout::single(dir.path()), true).unwrap();
    assert!(with_projects
        .entries
        .iter()
        .any(|entry| entry.path == "projects/song.json"));
}

#[test]
fn a_library_moves_whole_into_an_empty_one() {
    let (from, to, scratch) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    studio(from.path());
    let archive = export_to(
        &LibraryLayout::single(from.path()),
        scratch.path(),
        &ExportOptions::default(),
    );
    let report = import_archive(
        &LibraryLayout::single(to.path()),
        &archive,
        &ImportOptions::default(),
    )
    .unwrap();

    for path in [
        "samples/aaaa.wav",
        "samples/bbbb.flac",
        "audio/dddd.wav",
        "instruments/Synths/Wobble/ui.lisp",
        "effects/grit.lisp",
        "presets/racks/kit.json",
    ] {
        assert_eq!(
            fs::read(to.path().join(path)).unwrap(),
            fs::read(from.path().join(path)).unwrap(),
            "{path}"
        );
    }
    for never in [
        "samples.db",
        "drag-exports/Kick.wav",
        "projects/song.json",
        "instruments/Synths/Wobble/preview-1.wav",
    ] {
        assert!(!to.path().join(never).exists(), "{never} must not move");
    }
    assert_eq!(
        report.added.get("instruments"),
        Some(&1),
        "the folder counts once"
    );
    assert_eq!(
        report.added.get("presets"),
        Some(&2),
        "its preset bank counts as a preset"
    );
    assert_eq!(report.curation.samples_added, 2);
    assert_eq!(report.curation.other_facts, 1, "the stem link travels");
    assert_eq!(report.curation.packs_added, 1);
    assert!(report.previous_versions.is_none());
    assert!(fs::read_dir(to.path())
        .unwrap()
        .flatten()
        .all(|entry| !entry
            .file_name()
            .to_string_lossy()
            .starts_with(".library-move")));
}

#[test]
fn moving_twice_changes_nothing_the_second_time() {
    let (from, to, scratch) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    studio(from.path());
    let archive = export_to(
        &LibraryLayout::single(from.path()),
        scratch.path(),
        &ExportOptions::default(),
    );
    let layout = LibraryLayout::single(to.path());
    import_archive(&layout, &archive, &ImportOptions::default()).unwrap();
    let journal = fs::read_to_string(to.path().join("samples.jsonl")).unwrap();
    let again = import_archive(&layout, &archive, &ImportOptions::default()).unwrap();
    assert!(again.added.is_empty());
    assert!(!again.curation.changed());
    assert_eq!(
        fs::read_to_string(to.path().join("samples.jsonl")).unwrap(),
        journal
    );
}

#[test]
fn export_can_leave_out_what_the_other_library_has() {
    let (from, to, scratch) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    studio(from.path());
    // The other computer has the kick (as a FLAC, same hash), the effect,
    // and an older Wobble.
    write(to.path(), "samples/aaaa.flac", b"kick as flac");
    write(to.path(), "effects/grit.lisp", b"(def out (tanh in))");
    write(
        to.path(),
        "instruments/Synths/Wobble/dsp.lisp",
        b"(param old)",
    );
    let theirs = inventory(&LibraryLayout::single(to.path()), false).unwrap();
    let options = ExportOptions {
        missing_from: Some(theirs),
        ..ExportOptions::default()
    };
    let out = scratch.path().join("diff.eseqlib");
    let report = export_archive(&LibraryLayout::single(from.path()), &out, &options).unwrap();
    let manifest = read_archive_manifest(&out).unwrap();
    let paths: Vec<&str> = manifest
        .entries
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    assert!(!paths.contains(&"samples/aaaa.wav"));
    assert!(!paths.contains(&"effects/grit.lisp"));
    assert!(
        paths.contains(&"instruments/Synths/Wobble/dsp.lisp"),
        "a changed unit goes whole"
    );
    assert!(paths.contains(&"instruments/Synths/Wobble/ui.lisp"));
    assert!(paths.contains(&"samples.jsonl"));
    assert_eq!(report.already_there, 2);
}

#[test]
fn an_instrument_changed_on_both_keeps_both_versions() {
    let (from, to, scratch) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    studio(from.path());
    set_mtime(from.path(), "instruments/Synths/Wobble/dsp.lisp", 2_000);
    set_mtime(from.path(), "instruments/Synths/Wobble/ui.lisp", 2_000);
    write(
        to.path(),
        "instruments/Synths/Wobble/dsp.lisp",
        b"(param old)",
    );
    set_mtime(to.path(), "instruments/Synths/Wobble/dsp.lisp", 1_000);
    write(
        to.path(),
        "effects/grit.lisp",
        b"(def out in) ; mine, newer",
    );
    set_mtime(to.path(), "effects/grit.lisp", 9_000);
    set_mtime(from.path(), "effects/grit.lisp", 3_000);

    let archive = export_to(
        &LibraryLayout::single(from.path()),
        scratch.path(),
        &ExportOptions::default(),
    );
    let now = UNIX_EPOCH + Duration::from_secs(1_767_052_615);
    let report = import_archive(
        &LibraryLayout::single(to.path()),
        &archive,
        &ImportOptions {
            now: Some(now),
            ..ImportOptions::default()
        },
    )
    .unwrap();

    assert_eq!(report.replaced, ["instruments/Synths/Wobble"]);
    assert_eq!(report.kept_here, ["effects/grit.lisp"]);
    let previous = to.path().join("previous-versions/2025-12-29-235655");
    assert_eq!(
        report.previous_versions.as_deref(),
        Some(previous.as_path())
    );
    assert_eq!(
        fs::read(to.path().join("instruments/Synths/Wobble/dsp.lisp")).unwrap(),
        b"(param cutoff)"
    );
    assert_eq!(
        fs::read(previous.join("this-computer/instruments/Synths/Wobble/dsp.lisp")).unwrap(),
        b"(param old)"
    );
    assert_eq!(
        fs::read(to.path().join("effects/grit.lisp")).unwrap(),
        b"(def out in) ; mine, newer"
    );
    assert_eq!(
        fs::read(previous.join("other-computer/effects/grit.lisp")).unwrap(),
        b"(def out (tanh in))"
    );
}

#[test]
fn a_damaged_file_changes_nothing() {
    let (from, to, scratch) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    studio(from.path());
    let archive = export_to(
        &LibraryLayout::single(from.path()),
        scratch.path(),
        &ExportOptions::default(),
    );
    let mut bytes = fs::read(&archive).unwrap();
    let last = bytes.len() - 40;
    bytes[last] ^= 0xff;
    fs::write(&archive, &bytes).unwrap();
    let error = import_archive(
        &LibraryLayout::single(to.path()),
        &archive,
        &ImportOptions::default(),
    )
    .unwrap_err();
    assert!(error.contains("damaged"), "{error}");
    assert_eq!(
        fs::read_dir(to.path()).unwrap().count(),
        0,
        "nothing was written"
    );

    fs::write(&archive, &bytes[..bytes.len() / 2]).unwrap();
    let error = import_archive(
        &LibraryLayout::single(to.path()),
        &archive,
        &ImportOptions::default(),
    )
    .unwrap_err();
    assert!(
        error.contains("incomplete") || error.contains("damaged"),
        "{error}"
    );
}

#[test]
fn a_dry_run_reports_without_writing() {
    let (from, to, scratch) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    studio(from.path());
    let archive = export_to(
        &LibraryLayout::single(from.path()),
        scratch.path(),
        &ExportOptions::default(),
    );
    let report = import_archive(
        &LibraryLayout::single(to.path()),
        &archive,
        &ImportOptions {
            dry_run: true,
            ..ImportOptions::default()
        },
    )
    .unwrap();
    assert_eq!(report.added.get("samples"), Some(&2));
    assert_eq!(fs::read_dir(to.path()).unwrap().count(), 0);
}

#[test]
fn paths_that_leave_the_library_are_refused() {
    for bad in [
        "../evil",
        "/etc/passwd",
        "samples/../../x",
        "samples/a/b.wav",
        "caches/x",
        "samples.jsonl/x",
        "instruments",
        "",
    ] {
        assert!(check_library_path(bad).is_err(), "{bad:?} must be refused");
    }
    for good in [
        "samples/aaaa.wav",
        "samples.jsonl",
        "instruments/Synths/Wobble/dsp.lisp",
        "instruments/.package-presets/a/b.presets",
    ] {
        assert!(check_library_path(good).is_ok(), "{good:?}");
    }
    let scratch = tempfile::tempdir().unwrap();
    let archive = scratch.path().join("evil.eseqlib");
    let manifest =
        r#"{"format":1,"entries":[{"path":"../evil","section":"presets","size":1,"mtime":0}]}"#;
    fs::write(&archive, format!("eseqlib 1\n{manifest}\nx")).unwrap();
    assert!(import_archive(
        &LibraryLayout::single(scratch.path().join("lib")),
        &archive,
        &ImportOptions::default()
    )
    .is_err());
    fs::write(&archive, "PK\u{3}\u{4}not a library").unwrap();
    assert!(read_archive_manifest(&archive)
        .unwrap_err()
        .contains("not an eseq library file"));
}

#[test]
fn curation_combines_and_never_takes_away() {
    let local = "\
{\"kind\":\"sample\",\"hash\":\"a\",\"title\":\"Kick\",\"tags\":[\"drums\"],\"favorited\":false}
{\"kind\":\"add_tag\",\"hash\":\"a\",\"tag\":\"909\"}
{\"kind\":\"sample\",\"hash\":\"b\",\"title\":null,\"tags\":[],\"favorited\":false}
{\"kind\":\"sample\",\"hash\":\"gone\",\"title\":\"Old\",\"tags\":[],\"favorited\":false}
{\"kind\":\"forget\",\"hashes\":[\"gone\"]}
";
    // The other computer still has the original `a` fact, renamed nothing,
    // tagged `b`, favorited `a`, removed `drums`, and still has `gone`.
    let incoming = "\
{\"kind\":\"sample\",\"hash\":\"a\",\"title\":\"Kick\",\"tags\":[\"drums\"],\"favorited\":false}
{\"kind\":\"remove_tag\",\"hash\":\"a\",\"tag\":\"drums\"}
{\"kind\":\"set_favorite\",\"hash\":\"a\",\"favorited\":true}
{\"kind\":\"sample\",\"hash\":\"b\",\"title\":\"Snare\",\"tags\":[\"Drums\"],\"favorited\":false}
{\"kind\":\"sample\",\"hash\":\"gone\",\"title\":\"Old\",\"tags\":[],\"favorited\":false}
{\"kind\":\"sample\",\"hash\":\"new\",\"title\":\"Hat\",\"tags\":[\"hats\"],\"favorited\":true,\"region\":{\"parent\":\"p\"}}
{\"kind\":\"source\",\"id\":\"s1\",\"title\":\"In Flight\"}
not json
";
    let mut report = CurationReport::default();
    let lines = merge_journal_text(local, incoming, &mut report);
    let joined = lines.join("\n");
    assert!(
        !joined.contains("\"hash\":\"a\",\"title\""),
        "no stale snapshot of a: {joined}"
    );
    assert!(!joined.contains("remove_tag"));
    assert!(
        joined.contains(r#"{"favorited":true,"hash":"a","kind":"set_favorite"}"#)
            || joined.contains("\"set_favorite\"")
    );
    assert!(joined.contains("\"Drums\""), "b gains the tag");
    assert!(joined.contains("\"Snare\""), "b had no title here");
    assert!(!joined.contains("\"gone\""), "removed here stays removed");
    assert!(
        joined.contains("\"region\""),
        "a new sample keeps its region"
    );
    assert!(joined.contains("\"s1\""));
    assert_eq!(
        report,
        CurationReport {
            samples_added: 1,
            tags_added: 1,
            favorites_added: 1,
            titles_added: 1,
            other_facts: 1,
            kept_removed: 1,
            unreadable_lines: 1,
            ..CurationReport::default()
        }
    );
    // Applying the result and merging again adds nothing.
    let merged = format!("{local}{}\n", lines.join("\n"));
    let mut again = CurationReport::default();
    assert!(
        merge_journal_text(&merged, incoming, &mut again).is_empty(),
        "{again:?}"
    );
}

#[test]
fn packs_merge_by_name() {
    let (from, to, scratch) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    studio(from.path());
    write(
        from.path(),
        "sample-packs.json",
        br#"{"packs":[{"name":"Breaks","samples":["aaaa","bbbb"]},{"name":"Hats","samples":["cccc"]}]}"#,
    );
    write(
        to.path(),
        "sample-packs.json",
        br#"{"packs":[{"name":"Breaks","samples":["zzzz","aaaa"]}]}"#,
    );
    let archive = export_to(
        &LibraryLayout::single(from.path()),
        scratch.path(),
        &ExportOptions::default(),
    );
    let report = import_archive(
        &LibraryLayout::single(to.path()),
        &archive,
        &ImportOptions::default(),
    )
    .unwrap();
    assert_eq!(
        (report.curation.packs_added, report.curation.packs_extended),
        (1, 1)
    );
    let packs: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(to.path().join("sample-packs.json")).unwrap())
            .unwrap();
    assert_eq!(
        packs["packs"][0]["samples"],
        serde_json::json!(["zzzz", "aaaa", "bbbb"])
    );
    assert_eq!(packs["packs"][1]["name"], "Hats");
}

#[test]
fn a_separate_sample_root_is_honored() {
    let (from, to, scratch) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    studio(from.path());
    let target = LibraryLayout {
        data_root: to.path().join("data"),
        sample_root: to.path().join("library"),
    };
    let archive = export_to(
        &LibraryLayout::single(from.path()),
        scratch.path(),
        &ExportOptions::default(),
    );
    import_archive(&target, &archive, &ImportOptions::default()).unwrap();
    assert!(to.path().join("library/samples/aaaa.wav").is_file());
    assert!(to.path().join("library/samples.jsonl").is_file());
    assert!(to
        .path()
        .join("data/instruments/Synths/Wobble/dsp.lisp")
        .is_file());
    assert!(!to.path().join("data/samples").exists());
}

#[test]
fn absolute_paths_in_source_are_reported() {
    let (from, scratch) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write(
        from.path(),
        "instruments/Choir/dsp.lisp",
        b"(load-ir \"/Users/you/IRs/plate.wav\") (x \"rel/ok.wav\")",
    );
    let report = export_archive(
        &LibraryLayout::single(from.path()),
        &scratch.path().join("a.eseqlib"),
        &ExportOptions::default(),
    )
    .unwrap();
    assert_eq!(
        report.warnings,
        ["instruments/Choir/dsp.lisp reads /Users/you/IRs/plate.wav, which is outside the library"]
    );
}

#[test]
fn stamps_and_sizes_read_well() {
    assert_eq!(
        utc_stamp(UNIX_EPOCH + Duration::from_secs(1_767_052_615)),
        "2025-12-29-235655"
    );
    assert_eq!(utc_stamp(UNIX_EPOCH), "1970-01-01-000000");
    assert_eq!(human_bytes(640), "640 B");
    assert_eq!(human_bytes(3_512_000_000), "3.5 GB");
    let _ = SystemTime::now();
}

#[test]
fn progress_reaches_the_total() {
    use std::sync::{Arc, Mutex};
    let (from, to, scratch) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    studio(from.path());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let progress = Progress::new(move |done, total| log.lock().unwrap().push((done, total)));
    let out = scratch.path().join("p.eseqlib");
    export_archive(
        &LibraryLayout::single(from.path()),
        &out,
        &ExportOptions {
            progress: Some(progress.clone()),
            ..ExportOptions::default()
        },
    )
    .unwrap();
    let exported = seen.lock().unwrap().clone();
    assert!(exported.windows(2).all(|pair| pair[0].0 <= pair[1].0));
    assert_eq!(
        exported.last().map(|(done, total)| done == total),
        Some(true)
    );
    seen.lock().unwrap().clear();
    import_archive(
        &LibraryLayout::single(to.path()),
        &out,
        &ImportOptions {
            progress: Some(progress),
            ..ImportOptions::default()
        },
    )
    .unwrap();
    let imported = seen.lock().unwrap().clone();
    assert_eq!(
        imported.last().map(|(done, total)| done == total),
        Some(true)
    );
}

#[test]
fn two_paired_computers_see_one_code_and_move_only_what_is_missing() {
    use super::pair::{Link, Tag};
    let (from, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    studio(from.path());
    write(to.path(), "samples/aaaa.wav", b"RIFF-a");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let to_root = to.path().to_path_buf();
    let receiver = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut link = Link::accept(stream, "ThinkPad").unwrap();
        let layout = LibraryLayout::single(&to_root);
        let (tag, more, data) = link.recv().unwrap();
        assert_eq!(tag, Tag::Confirm);
        assert!(!more && data.is_empty());
        link.send(Tag::Confirm, false, &[]).unwrap();
        link.send_json(Tag::Inventory, &inventory(&layout, false).unwrap())
            .unwrap();
        let report = link
            .receive_library(&layout, &ImportOptions::default())
            .unwrap();
        (link.code, link.peer_name.clone(), report)
    });
    let mut link = Link::connect(address, "Studio Mac").unwrap();
    let layout = LibraryLayout::single(from.path());
    link.send(Tag::Confirm, false, &[]).unwrap();
    assert_eq!(link.recv().unwrap().0, Tag::Confirm);
    let (tag, more, data) = link.recv().unwrap();
    assert_eq!(tag, Tag::Inventory);
    let theirs: Manifest =
        serde_json::from_slice(&link.finish_blob(tag, more, data).unwrap()).unwrap();
    let mine = inventory(&layout, false).unwrap();
    let outgoing = missing_from(&mine, &theirs);
    let preview = preview_import(&LibraryLayout::single(to.path()), &outgoing).unwrap();
    let sent = link.send_library(&layout, &outgoing, &None).unwrap();
    let (code, peer, report) = receiver.join().unwrap();

    assert_eq!(code, link.code, "both screens show the same code");
    assert_eq!(peer, "Studio Mac");
    assert_eq!(link.peer_name, "ThinkPad");
    assert!(
        !outgoing
            .entries
            .iter()
            .any(|entry| entry.path == "samples/aaaa.wav"),
        "a sample the other computer has stays home"
    );
    assert_eq!(
        report.added, preview.added,
        "the review matches what arrives"
    );
    assert_eq!(sent.bytes, report.bytes_added);
    assert_eq!(
        fs::read(to.path().join("samples/bbbb.flac")).unwrap(),
        fs::read(from.path().join("samples/bbbb.flac")).unwrap()
    );
}

#[test]
fn kinds_leave_out_what_was_unticked() {
    let dir = tempfile::tempdir().unwrap();
    studio(dir.path());
    let manifest = inventory(&LibraryLayout::single(dir.path()), false).unwrap();
    let samples_only = only_kinds(&manifest, &[Kind::Samples]);
    assert!(samples_only.units.is_empty());
    assert!(samples_only
        .entries
        .iter()
        .all(|entry| Kind::of(entry) == Kind::Samples));
    assert!(samples_only
        .entries
        .iter()
        .any(|entry| entry.path == "samples/aaaa.wav"));
    let no_curation = only_kinds(
        &manifest,
        &[Kind::Samples, Kind::Instruments, Kind::Presets],
    );
    assert!(!no_curation
        .entries
        .iter()
        .any(|entry| entry.section == Section::Journal));
    assert_eq!(no_curation.units, manifest.units);
}
