use super::*;
use crate::sample_db::analysis_doc::AnalysisPatch;
use crate::sample_db::attrs::AttrValue;
use crate::sample_db::store;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

const FAKE_RECIPE: &str = "sep=fake-sep@1;key=keyheur@1";
const FAKE_STEM_RECIPE: &str = "fake-sep@1";

/// A library with one one-second stereo song in it; returns its hash.
fn library_with_song(root: &Path) -> String {
    let mut db = SampleDb::open(&root.join("samples.db")).unwrap();
    let samples: Vec<f32> = (0..88_200).map(|i| ((i as f32) * 0.03).sin() * 0.4).collect();
    let song = crate::sample_import::import_pcm_sample(
        samples,
        44_100,
        2,
        "Think",
        &[],
        &root.join("samples"),
        &mut db,
    )
    .unwrap();
    song.hash
}

/// A stand-in for `eseq-stems`: reads the request, reports progress, copies
/// four prepared FLAC stems and an analysis into `out_dir`, and finishes.
fn fake_tool(dir: &Path) -> PathBuf {
    let fixtures = dir.join("fixtures");
    fs::create_dir_all(&fixtures).unwrap();
    for (index, role) in ["vocals", "drums", "bass", "other"].iter().enumerate() {
        let samples: Vec<f32> = (0..8_000).map(|i| ((i * (index + 2)) as f32 * 0.01).sin() * 0.3).collect();
        store::write_flac(&fixtures.join(format!("{role}.flac")), 44_100, 2, &samples, 24).unwrap();
    }
    let script = dir.join("eseq-stems");
    fs::write(
        &script,
        format!(
            r#"#!/bin/sh
read -r request
out=$(printf '%s' "$request" | sed -E 's/.*"out_dir":"([^"]*)".*/\1/')
echo '{{"type":"progress","stage":"separate","progress":0.5}}'
cp "{fixtures}"/*.flac "$out"/
cat > "$out/analysis.json" <<'JSON'
{{"schema":1,"recipe":"{FAKE_RECIPE}","stem_recipe":"{FAKE_STEM_RECIPE}","bpm":120.0,"beats":[0.5,1.0,1.5,2.0],"downbeats":[0.5],"beat_positions":[1,2,3,4],"segments":[{{"start":0.5,"end":2.0,"label":"intro"}}],"key":{{"value":"Am","scores":{{"Am":4,"C":3}},"source":"keyheur@1"}},"loudness":{{"vocals":[-14.0],"mix":[null]}},"song":null,"stems":null,"notes_ref":null,"future_field":true}}
JSON
echo '{{"notes":[]}}' > "$out/notes.json"
echo 'not json'
echo '{{"type":"progress","stage":"analyse","progress":0.9}}'
echo '{{"event":"done","result":{{"recipe":"{FAKE_RECIPE}","stem_recipe":"{FAKE_STEM_RECIPE}"}}}}'
"#,
            fixtures = fixtures.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn wait_idle(host: &StemJobHost) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while host.is_working() {
        assert!(Instant::now() < deadline, "stem job did not finish");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn num(db: &SampleDb, hash: &str, name: &str) -> Option<f64> {
    db.attr(hash, name).unwrap().and_then(|attr| attr.value.as_num())
}

#[test]
fn stem_job_splits_imports_analyses_and_survives_a_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    fs::create_dir_all(&root).unwrap();
    let song = library_with_song(&root);
    let tool = fake_tool(dir.path());

    let host = StemJobHost::open(&root, Some(tool.clone()));
    assert!(host.enqueue(&song, Some("Think"), None, false).unwrap());
    wait_idle(&host);
    let job = host.jobs().pop().unwrap();
    assert_eq!(job.state.status, JobStatus::Done, "{:?}", job.state.error);
    assert_eq!(job.state.result_recipe.as_deref(), Some(FAKE_RECIPE));
    assert!(!host.enqueue(&song, None, None, false).unwrap(), "idempotent by (hash, recipe)");

    let mut db = SampleDb::open(&root.join("samples.db")).unwrap();
    let stems = db.song_stems(&song, None).unwrap();
    let roles: Vec<&str> = stems.iter().map(|stem| stem.role.as_str()).collect();
    assert_eq!(roles, ["vocals", "drums", "bass", "other"]);
    let vocals = stems[0].hash.clone();
    let stored = store::stored_sample_path(&root.join("samples"), &vocals).unwrap();
    assert_eq!(stored.extension().unwrap(), "flac");
    let derivation = db.derivation_for(&vocals).unwrap().unwrap();
    assert_eq!(derivation.method, "stem");
    assert_eq!(derivation.parent_hash.as_deref(), Some(song.as_str()));
    assert_eq!(derivation.role.as_deref(), Some("vocals"));
    assert_eq!(derivation.recipe.as_deref(), Some(FAKE_STEM_RECIPE));
    assert!(analysis_doc::doc_path(&root, &song, FAKE_RECIPE).is_file(), "the document is filed under the full recipe");
    assert_eq!(db.title_for_hash(&vocals).unwrap().as_deref(), Some("Think (vocals)"));

    // Projection onto the song; bpm and key reach the stems, nothing else does.
    assert_eq!(num(&db, &song, "bpm"), Some(120.0));
    assert_eq!(db.attr(&song, "key").unwrap().unwrap().value, AttrValue::Text("Am".into()));
    assert_eq!(db.attr(&song, "stems").unwrap().unwrap().value, AttrValue::Text("bass,drums,other,vocals".into()));
    assert_eq!(num(&db, &song, "duration_ms"), Some(1000.0));
    let inherited = db.attr(&vocals, "bpm").unwrap().unwrap();
    assert!(inherited.inherited);
    assert_eq!(inherited.origin, format!("detect:{FAKE_RECIPE}"));
    assert!(db.attr(&vocals, "stems").unwrap().is_none());
    assert!(db.attr(&vocals, "duration_ms").unwrap().is_none());

    let songs = db.songs_with_stems(None).unwrap();
    assert_eq!(songs.len(), 1);
    assert_eq!((songs[0].bpm, songs[0].key.as_deref()), (Some(120.0), Some("Am")));

    // The document, with unknown fields kept and the transcription beside it.
    let doc = db.song_analysis(&song, None).unwrap().unwrap();
    assert_eq!(doc.stems.len(), 4);
    assert_eq!(doc.beats, [0.5, 1.0, 1.5, 2.0]);
    assert!(doc.extra.contains_key("future_field"));
    let notes = doc.notes_ref.clone().unwrap();
    assert!(analysis_doc::song_dir(&root, &song).join(format!("notes-{notes}.json")).is_file());

    // Corrections: half time and a grid offset, then the user's bpm.
    db.patch_analysis(AnalysisPatch {
        song: song.clone(),
        recipe: FAKE_RECIPE.into(),
        downbeat_offset_s: Some(0.25),
        bpm_scale: Some(0.5),
        segments: None,
    })
    .unwrap();
    let doc = db.song_analysis(&song, None).unwrap().unwrap();
    assert_eq!(doc.beats, [0.75, 1.75]);
    assert_eq!(doc.downbeats, [0.75]);
    assert_eq!(num(&db, &song, "bpm"), Some(60.0));
    assert_eq!(num(&db, &vocals, "bpm"), Some(60.0));
    db.set_attr(&song, "bpm", Some(AttrValue::Num(95.0))).unwrap();
    assert_eq!(num(&db, &vocals, "bpm"), Some(95.0), "stems inherit the user's correction");
    drop(db);

    // A rebuilt index restores stems from the journal and re-projects.
    fs::remove_file(root.join("samples.db")).unwrap();
    let db = SampleDb::open(&root.join("samples.db")).unwrap();
    assert_eq!(db.song_stems(&song, Some(FAKE_STEM_RECIPE)).unwrap().len(), 4);
    assert_eq!(num(&db, &song, "bpm"), Some(95.0));
    let song_layers: f64 = db
        .connection()
        .query_row(
            "SELECT a.num FROM sample_attrs a JOIN samples s ON s.id = a.sample_id \
             WHERE s.hash = ? AND a.name = 'bpm' AND a.origin LIKE 'detect:%'",
            [&song],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(song_layers, 60.0, "the patched document is projected again");
    assert_eq!(num(&db, &vocals, "bpm"), Some(95.0));

    // A restarted host remembers the finished job.
    let host = StemJobHost::open(&root, Some(tool));
    assert_eq!(host.jobs()[0].state.status, JobStatus::Done);
}

#[test]
fn interrupted_jobs_are_queued_again_and_failures_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    fs::create_dir_all(&root).unwrap();
    let song = library_with_song(&root);
    let failing = dir.path().join("eseq-stems");
    fs::write(&failing, "#!/bin/sh\nread -r request\necho '{\"type\":\"error\",\"message\":\"model missing\"}'\nexit 3\n").unwrap();
    fs::set_permissions(&failing, fs::Permissions::from_mode(0o755)).unwrap();

    // A job left "running" by a crash.
    let job_dir = root.join(JOBS_DIR).join(format!("{song}-{DEFAULT_RECIPE}"));
    fs::create_dir_all(&job_dir).unwrap();
    write_json(&job_dir.join("request.json"), &JobRequest {
        song: song.clone(),
        recipe: DEFAULT_RECIPE.into(),
        title: None,
        created_unix_ms: 1,
    })
    .unwrap();
    write_json(&job_dir.join("state.json"), &JobState { status: JobStatus::Running, ..JobState::queued() }).unwrap();

    let host = StemJobHost::open(&root, Some(failing));
    assert_eq!(host.jobs()[0].state.status, JobStatus::Queued);
    host.resume();
    wait_idle(&host);
    let job = &host.jobs()[0];
    assert_eq!(job.state.status, JobStatus::Failed);
    assert_eq!(job.state.error.as_deref(), Some("model missing"));
    // A failed job may be asked for again.
    assert!(host.enqueue(&song, None, None, false).unwrap());
    wait_idle(&host);
}

/// The real `eseq-stems` on a song named by `ESEQ_STEM_E2E_SONG` (minutes of
/// work and ~16 GB of memory, so ignored):
/// `ESEQ_STEM_E2E_SONG=/abs/song.wav cargo nextest run -p sequencer --lib
/// --run-ignored only -E 'test(=stem_jobs::tests::real_stem_tool_end_to_end)'`
#[test]
#[ignore]
fn real_stem_tool_end_to_end() {
    let song_path = PathBuf::from(std::env::var("ESEQ_STEM_E2E_SONG").expect("ESEQ_STEM_E2E_SONG"));
    let tool = tool::resolve_tool().unwrap();
    // Kept for inspection: the library, the job's events and stderr.
    let root = std::env::temp_dir().join(format!("eseq-stem-e2e-{}", std::process::id())).join("library");
    eprintln!("e2e library: {}", root.display());
    fs::create_dir_all(&root).unwrap();
    let mut db = SampleDb::open(&root.join("samples.db")).unwrap();
    let audio = crate::sample_import::decode_audio_file(&song_path).unwrap();
    let song = crate::sample_import::import_pcm_sample(
        audio.samples,
        audio.sample_rate,
        audio.channels,
        "E2E Song",
        &[],
        &root.join("samples"),
        &mut db,
    )
    .unwrap()
    .hash;
    drop(db);

    let host = StemJobHost::open(&root, Some(tool));
    let started = Instant::now();
    assert!(host.enqueue(&song, Some("E2E Song"), None, false).unwrap());
    let deadline = started + Duration::from_secs(1800);
    while host.is_working() {
        assert!(Instant::now() < deadline, "stem job did not finish");
        std::thread::sleep(Duration::from_millis(500));
    }
    let job = host.jobs().pop().unwrap();
    assert_eq!(job.state.status, JobStatus::Done, "{:?}", job.state.error);

    let db = SampleDb::open(&root.join("samples.db")).unwrap();
    let stems = db.song_stems(&song, None).unwrap();
    assert_eq!(stems.len(), 4);
    let doc = db.song_analysis(&song, None).unwrap().unwrap();
    let derivation = db.derivation_for(&stems[0].hash).unwrap().unwrap();
    assert_eq!(derivation.recipe.as_deref(), doc.stem_recipe());
    assert_eq!(doc.stems.len(), 4);
    eprintln!(
        "e2e: {:.0}s; recipe {}; stem recipe {:?}; bpm {:?} key {:?} stems-inherit bpm {:?}; {} beats, {} segments",
        started.elapsed().as_secs_f64(),
        doc.recipe,
        derivation.recipe,
        num(&db, &song, "bpm"),
        db.attr(&song, "key").unwrap().map(|attr| attr.value),
        num(&db, &stems[0].hash, "bpm"),
        doc.beats.len(),
        doc.segments.len(),
    );
}
