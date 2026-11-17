use std::path::Path;

use super::*;
use crate::sample_import::{import_staged_samples, stage_paths};

fn write_wav(path: &Path, seed: i16) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 44_100,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..64 {
        writer.write_sample(seed.wrapping_mul(i)).unwrap();
    }
    writer.finalize().unwrap();
}

/// A crate-digger export as the extension writes it: three recordings off one
/// video and one off another, whose audio file is missing.
fn write_session(dir: &Path) {
    std::fs::create_dir_all(dir.join("thumbs")).unwrap();
    for (index, seed) in [(1, 3), (2, 5), (3, 7)] {
        write_wav(&dir.join(format!("0{index}_Brain Sounds.wav")), seed);
        std::fs::write(dir.join(format!("thumbs/0{index}_Brain Sounds.jpg")), b"one jpeg").unwrap();
    }
    let dig = |index: usize, title: &str, video: &str, file: &str| {
        serde_json::json!({
            "index": index,
            "title": title,
            "channel": "The Sagegazers",
            "url": format!("https://www.youtube.com/watch?v={video}"),
            "videoId": video,
            "startedAt": "2026-11-16T15:39:46.218Z",
            "stoppedAt": "2026-11-16T15:39:50.991Z",
            "durationMs": 4773,
            "audioFile": format!("{file}.wav"),
            "thumbnailFile": format!("thumbs/{file}.jpg"),
        })
    };
    let manifest = serde_json::json!({
        "session": { "id": "mwjfj2hr", "startedAt": "2026-11-16T15:39:46.143Z", "totalDigs": 4 },
        "digs": [
            dig(1, "Brain Sounds (1988) — John Hurd", "dE_g4mKhC24", "01_Brain Sounds"),
            dig(2, "Brain Sounds (1988) — John Hurd", "dE_g4mKhC24", "02_Brain Sounds"),
            dig(3, "Brain Sounds (1988) — John Hurd", "dE_g4mKhC24", "03_Brain Sounds"),
            dig(4, "Another Video", "zzzzzzzzzzz", "04_Another Video"),
        ],
    });
    std::fs::write(dir.join("manifest.json"), serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
}

struct Library {
    _dir: tempfile::TempDir,
    db: SampleDb,
    samples: PathBuf,
    session: PathBuf,
}

fn library() -> Library {
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("downloads/crate-mwjfj2hr");
    write_session(&session);
    let root = dir.path().join("library");
    std::fs::create_dir_all(&root).unwrap();
    let db = SampleDb::open(&root.join("samples.db")).unwrap();
    Library { samples: root.join("samples"), db, session, _dir: dir }
}

/// Import everything under `paths` the way the dialog's commit does.
fn import(library: &mut Library, paths: &[PathBuf], packs: bool) -> (ImportPlan, Vec<(PathBuf, String)>) {
    let plan = plan_import(paths, &library.db);
    let staged = stage_paths(paths, &library.db);
    import_staged_samples(&staged, &[], &library.samples, &mut library.db);
    let in_library: Vec<(PathBuf, String)> =
        staged.iter().map(|sample| (sample.source_path.clone(), sample.hash.clone().unwrap())).collect();
    apply_plan(&plan, &in_library, packs, &library.samples, &mut library.db).unwrap();
    (plan, in_library)
}

#[test]
fn a_crate_digger_folder_plans_one_capture_per_video() {
    let library = library();
    let plan = plan_import(&[library.session.clone()], &library.db);

    assert_eq!(plan.captures.len(), 1, "three recordings of one video share its capture");
    let capture = &plan.captures[0];
    assert_eq!(capture.reference.as_deref(), Some("dE_g4mKhC24"));
    assert_eq!(capture.title.as_deref(), Some("Brain Sounds (1988) — John Hurd"));
    assert_eq!(capture.uploader.as_deref(), Some("The Sagegazers"));
    assert!(capture.image.as_ref().is_some_and(|image| image.is_file()));
    assert_eq!(capture.known, None);
    assert_eq!(plan.files_from(0), 3);

    // Recordings are named for the video, told apart by the order they were made.
    let title = |file: &str| plan.files[&library.session.join(file)].title.clone().unwrap();
    assert_eq!(title("01_Brain Sounds.wav"), "Brain Sounds (1988) — John Hurd");
    assert_eq!(title("03_Brain Sounds.wav"), "Brain Sounds (1988) — John Hurd (3)");

    assert_eq!(plan.sessions[0].pack, "Dig 2026-11-16");
    assert_eq!(plan.notes.len(), 1, "the recording with no audio file is reported");
    assert!(plan.notes[0].starts_with("1 recording listed in crate-mwjfj2hr's manifest has no audio"), "{:?}", plan.notes);
}

#[test]
fn importing_a_session_links_its_samples_and_gathers_them_in_a_pack() {
    let mut library = library();
    let session = library.session.clone();
    let (_, imported) = import(&mut library, &[session], true);
    assert_eq!(imported.len(), 3);

    let uid = library.db.capture_for_ref("youtube", "dE_g4mKhC24").unwrap().expect("the video is a capture");
    let capture = library.db.capture(&uid).unwrap().unwrap();
    assert_eq!(capture.title.as_deref(), Some("Brain Sounds (1988) — John Hurd"));
    assert_eq!(capture.url.as_deref(), Some("https://www.youtube.com/watch?v=dE_g4mKhC24"));
    let thumb = capture.thumb_hash.expect("the thumbnail came along");
    assert!(library.db.asset_path(&thumb).is_some_and(|path| path.is_file()), "stored once, by content hash");
    for (_, hash) in &imported {
        assert_eq!(library.db.effective_capture(hash).unwrap(), Some(uid.clone()));
    }
    let pack = library.db.packs().unwrap().into_iter().find(|pack| pack.name == "Dig 2026-11-16").unwrap();
    assert_eq!(pack.samples.len(), 3);
}

#[test]
fn dropping_a_session_again_gives_plain_samples_their_source() {
    let mut library = library();
    let session = library.session.clone();
    // Imported before the library knew about sources: audio only.
    let staged = stage_paths(&[session.clone()], &library.db);
    import_staged_samples(&staged, &[], &library.samples, &mut library.db);
    let hash = staged[0].hash.clone().unwrap();
    assert_eq!(library.db.effective_capture(&hash).unwrap(), None);

    let (plan, _) = import(&mut library, &[session.clone()], false);
    assert!(library.db.effective_capture(&hash).unwrap().is_some());
    assert!(library.db.packs().unwrap().is_empty(), "the pack is optional");

    // And once more: the plan now reports the capture as already known, and
    // nothing is duplicated.
    let again = plan_import(&[session], &library.db);
    assert_eq!(again.captures[0].known, library.db.capture_for_ref("youtube", "dE_g4mKhC24").unwrap());
    assert!(plan.captures[0].known.is_none());
    let captures: i64 = library.db.connection().query_row("SELECT COUNT(*) FROM captures", [], |row| row.get(0)).unwrap();
    assert_eq!(captures, 1);
}

#[test]
fn a_session_is_found_inside_a_dropped_folder_and_from_its_loose_files() {
    let library = library();
    let downloads = library.session.parent().unwrap().to_path_buf();
    let nested = plan_import(&[downloads], &library.db);
    assert_eq!(nested.files.len(), 3);

    let one = library.session.join("02_Brain Sounds.wav");
    let loose = plan_import(&[one.clone()], &library.db);
    assert_eq!(loose.files.keys().collect::<Vec<_>>(), [&one], "only the file that was dropped");
    assert!(loose.notes.is_empty(), "a missing recording is the folder's business");
}

#[test]
fn a_plain_folder_plans_nothing() {
    let library = library();
    let plain = library.session.parent().unwrap().join("drums");
    std::fs::create_dir_all(&plain).unwrap();
    write_wav(&plain.join("kick.wav"), 11);
    // A manifest that is not a crate-digger one is not mistaken for it.
    std::fs::write(plain.join("manifest.json"), br#"{"name": "something else"}"#).unwrap();
    assert!(plan_import(&[plain], &library.db).is_empty());
}

#[test]
fn a_recordings_position_in_the_video_is_kept_when_the_export_has_it() {
    let mut library = library();
    let manifest = library.session.join("manifest.json");
    let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    json["digs"][0]["videoStart"] = serde_json::json!(61.2);
    json["digs"][0]["videoEnd"] = serde_json::json!(65.973);
    std::fs::write(&manifest, serde_json::to_vec(&json).unwrap()).unwrap();

    let session = library.session.clone();
    let (plan, imported) = import(&mut library, &[session.clone()], false);
    let first = &plan.files[&session.join("01_Brain Sounds.wav")];
    assert_eq!((first.start_ms, first.end_ms), (Some(61_200), Some(65_973)));
    let hash = &imported.iter().find(|(path, _)| path.ends_with("01_Brain Sounds.wav")).unwrap().1;
    let stored: (Option<i64>, Option<i64>) = library
        .db
        .connection()
        .query_row(
            "SELECT c.start_ms, c.end_ms FROM sample_captures c JOIN samples s ON s.id = c.sample_id WHERE s.hash = ?",
            rusqlite::params![hash],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(stored, (Some(61_200), Some(65_973)));
}
