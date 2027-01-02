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
    let out = fs::read_dir(root.join(JOBS_DIR)).unwrap().flatten().map(|entry| entry.path().join("out")).find(|out| out.is_dir()).unwrap();
    assert!(!out.join("vocals.flac").exists(), "the store holds the stems; the job keeps no second copy");
    assert!(out.join("analysis.json").is_file());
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

/// A job that keeps dying with the server (say it exhausts the machine's
/// memory and the Mac panics) is failed after its second interrupted run
/// instead of being queued again on every start; asking again resets it.
#[test]
fn a_job_interrupted_twice_fails_instead_of_looping() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    fs::create_dir_all(&root).unwrap();
    let song = library_with_song(&root);
    let job_dir = root.join(JOBS_DIR).join(format!("{song}-{DEFAULT_RECIPE}"));
    fs::create_dir_all(&job_dir).unwrap();
    write_json(&job_dir.join("request.json"), &JobRequest {
        song: song.clone(),
        recipe: DEFAULT_RECIPE.into(),
        title: None,
        created_unix_ms: 1,
    })
    .unwrap();
    let running = |interrupted| JobState { status: JobStatus::Running, stage: "structure".into(), interrupted, ..JobState::queued() };

    write_json(&job_dir.join("state.json"), &running(0)).unwrap();
    let host = StemJobHost::open(&root, None);
    assert_eq!(host.jobs()[0].state.status, JobStatus::Queued);
    assert_eq!(host.jobs()[0].state.interrupted, 1);

    // The rerun dies the same way: the count survived the restart.
    write_json(&job_dir.join("state.json"), &running(1)).unwrap();
    let host = StemJobHost::open(&root, None);
    let job = &host.jobs()[0];
    assert_eq!(job.state.status, JobStatus::Failed);
    assert!(job.state.error.as_deref().unwrap().contains("structure"), "{:?}", job.state.error);

    let failing = dir.path().join("eseq-stems");
    fs::write(&failing, "#!/bin/sh\nexit 3\n").unwrap();
    fs::set_permissions(&failing, fs::Permissions::from_mode(0o755)).unwrap();
    let host = StemJobHost::open(&root, Some(failing));
    assert!(host.enqueue(&song, None, None, false).unwrap());
    assert_eq!(host.jobs()[0].state.interrupted, 0, "asking again starts the count over");
    wait_idle(&host);
}

/// A tool that outgrows its memory budget is killed and its job fails with
/// the reason, rather than running the machine out of memory.
#[test]
fn a_tool_over_its_memory_budget_is_killed() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    fs::create_dir_all(&root).unwrap();
    let song = library_with_song(&root);
    // Touches 256 MiB (in a child, so the whole process group is counted)
    // and would then sit for a minute.
    let hog = dir.path().join("eseq-stems");
    fs::write(
        &hog,
        "#!/bin/sh\nread -r request\necho '{\"event\":\"progress\",\"stage\":\"structure\",\"fraction\":0.6}'\n\
         python3 -c 'import time; b = bytearray(b\"x\" * (256 << 20)); time.sleep(60)'\n\
         echo '{\"event\":\"error\",\"message\":\"not killed\"}'\n",
    )
    .unwrap();
    fs::set_permissions(&hog, fs::Permissions::from_mode(0o755)).unwrap();

    let host = StemJobHost::open(&root, Some(hog));
    host.set_memory_limit(Some(64 << 20));
    let started = Instant::now();
    assert!(host.enqueue(&song, None, None, false).unwrap());
    wait_idle(&host);
    assert!(started.elapsed() < Duration::from_secs(30), "killed well before the tool's minute was up");
    let job = &host.jobs()[0];
    assert_eq!(job.state.status, JobStatus::Failed);
    let error = job.state.error.as_deref().unwrap();
    assert!(error.contains("ceiling") && error.contains("structure"), "{error}");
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

/// A client only writes the job; the server (another host over the same
/// library, holding the lock) runs it, and the client reads the result back.
#[test]
fn client_queues_and_the_server_runs_its_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    fs::create_dir_all(&root).unwrap();
    let song = library_with_song(&root);
    let tool = fake_tool(dir.path());

    let client = StemJobHost::open_client(&root, None);
    assert!(client.enqueue(&song, Some("Think"), None, false).unwrap());
    assert!(client.is_working(), "a queued job is outstanding");
    assert!(!client.enqueue(&song, None, None, false).unwrap(), "idempotent across the client too");
    assert_eq!(server::running_pid(&root), None);

    server::serve(&root, Some(tool.clone()), true).unwrap();
    assert_eq!(server::running_pid(&root), None, "the lock goes with the server");

    client.reload();
    let job = client.jobs().pop().unwrap();
    assert_eq!(job.state.status, JobStatus::Done, "{:?}", job.state.error);
    assert!(!client.is_working());
    assert_eq!(SampleDb::open(&root.join("samples.db")).unwrap().song_stems(&song, None).unwrap().len(), 4);
}

/// One server per library: a second one refuses while the first holds the
/// lock, and a client leaves a job another process has running alone.
#[test]
fn a_second_server_refuses_and_clients_keep_running_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    fs::create_dir_all(root.join(JOBS_DIR)).unwrap();
    let lock = fs::OpenOptions::new().create(true).write(true).open(server::lock_path(&root)).unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    let error = server::serve(&root, None, true).unwrap_err();
    assert!(error.contains("already running"), "{error}");
    assert!(server::running_pid(&root).is_some());

    let job_dir = root.join(JOBS_DIR).join(format!("{}-{DEFAULT_RECIPE}", "a".repeat(64)));
    fs::create_dir_all(&job_dir).unwrap();
    write_json(&job_dir.join("request.json"), &JobRequest {
        song: "a".repeat(64),
        recipe: DEFAULT_RECIPE.into(),
        title: None,
        created_unix_ms: 1,
    })
    .unwrap();
    write_json(&job_dir.join("state.json"), &JobState { status: JobStatus::Running, ..JobState::queued() }).unwrap();
    let client = StemJobHost::open_client(&root, None);
    assert_eq!(client.jobs()[0].state.status, JobStatus::Running, "only the server requeues interrupted jobs");
}

/// A paused library starts no job, holds a running one stopped, and finishes
/// it once resumed.
#[test]
fn pause_stops_the_running_tool_and_holds_the_queue() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    fs::create_dir_all(&root).unwrap();
    let song = library_with_song(&root);
    let inner = fake_tool(dir.path());
    let (pid_file, go) = (dir.path().join("tool.pid"), dir.path().join("go"));
    let tool = dir.path().join("gated-stems");
    fs::write(
        &tool,
        format!(
            "#!/bin/sh\necho $$ > \"{pid}\"\nwhile [ ! -e \"{go}\" ]; do sleep 0.02; done\nexec \"{inner}\" \"$@\"\n",
            pid = pid_file.display(),
            go = go.display(),
            inner = inner.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();

    server::set_paused(&root, true).unwrap();
    let host = StemJobHost::open(&root, Some(tool));
    host.enqueue(&song, None, None, true).unwrap();
    host.run_pending();
    assert_eq!(host.jobs()[0].state.status, JobStatus::Queued, "a paused library starts nothing");

    server::set_paused(&root, false).unwrap();
    let worker = {
        let host = host.clone();
        std::thread::spawn(move || host.run_pending())
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while !pid_file.exists() {
        assert!(Instant::now() < deadline, "the tool never started");
        std::thread::sleep(Duration::from_millis(10));
    }
    let pid = fs::read_to_string(&pid_file).unwrap().trim().to_string();
    let process_state = || {
        let out = Command::new("ps").args(["-o", "stat=", "-p", &pid]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    server::set_paused(&root, true).unwrap();
    while !process_state().starts_with('T') {
        assert!(Instant::now() < deadline, "the tool was not stopped: {}", process_state());
        std::thread::sleep(Duration::from_millis(20));
    }
    host.reload();
    assert!(host.jobs()[0].state.stage.starts_with("paused"), "{}", host.jobs()[0].state.stage);

    fs::write(&go, b"").unwrap();
    server::set_paused(&root, false).unwrap();
    worker.join().unwrap();
    // `enqueue` started a worker too, and either may have taken the job.
    wait_idle(&host);
    let job = host.jobs().pop().unwrap();
    assert_eq!(job.state.status, JobStatus::Done, "{:?}", job.state.error);
}

/// A song longer than the limit fails at once, before the tool starts.
/// StemMenu's queue window edits the job folders under a running server.
#[test]
fn an_open_host_follows_reordered_and_removed_jobs() {
    let dir = tempfile::tempdir().unwrap();
    server::set_paused(dir.path(), true).unwrap();
    let host = StemJobHost::open(dir.path(), None);
    let songs: Vec<String> = ["a", "b", "c"].iter().map(|c| c.repeat(64)).collect();
    for song in &songs {
        host.enqueue(song, None, None, false).unwrap();
    }
    let folder = |song: &str| dir.path().join(JOBS_DIR).join(format!("{song}-{DEFAULT_RECIPE}"));
    let request_path = folder(&songs[2]).join("request.json");
    let mut request: JobRequest = read_json(&request_path).unwrap();
    request.created_unix_ms = 1;
    write_json(&request_path, &request).unwrap();
    fs::remove_dir_all(folder(&songs[0])).unwrap();

    host.reload();
    let order: Vec<String> = host.jobs().into_iter().map(|job| job.request.song).collect();
    assert_eq!(order, [songs[2].clone(), songs[1].clone()]);
}

#[test]
fn a_song_over_the_length_limit_fails_before_the_tool_runs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("library");
    fs::create_dir_all(&root).unwrap();
    let song = library_with_song(&root);
    let started = dir.path().join("started");
    let tool = dir.path().join("eseq-stems");
    fs::write(&tool, format!("#!/bin/sh\ntouch \"{}\"\nexit 3\n", started.display())).unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();

    let host = StemJobHost::open(&root, Some(tool));
    host.set_max_song_seconds(0.5);
    assert!(host.enqueue(&song, None, None, false).unwrap());
    wait_idle(&host);
    let job = &host.jobs()[0];
    assert_eq!(job.state.status, JobStatus::Failed);
    assert!(job.state.error.as_deref().unwrap().contains("minutes long"), "{:?}", job.state.error);
    assert!(!started.exists(), "the tool never ran");
}

/// A song split by another recipe is not split again by the default one,
/// unless that recipe is named or the split is forced.
#[test]
fn a_split_by_any_recipe_counts_when_none_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let song = "a".repeat(64);
    let job_dir = dir.path().join(JOBS_DIR).join(format!("{song}-hq"));
    fs::create_dir_all(&job_dir).unwrap();
    let request = JobRequest { song: song.clone(), recipe: "hq".into(), title: None, created_unix_ms: 1 };
    write_json(&job_dir.join("request.json"), &request).unwrap();
    write_json(&job_dir.join("state.json"), &JobState { status: JobStatus::Done, ..JobState::queued() }).unwrap();

    let host = StemJobHost::open_client(dir.path(), None);
    assert!(host.has_split(&song));
    assert!(!host.enqueue(&song, None, None, false).unwrap());
    assert!(host.enqueue(&song, None, Some(DEFAULT_RECIPE), false).unwrap());
    let other = "b".repeat(64);
    assert!(!host.has_split(&other));
    assert!(host.enqueue(&other, None, None, false).unwrap());
}
