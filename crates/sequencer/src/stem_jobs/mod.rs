//! Durable host for stem-split and analysis jobs (spores-spec §3.8, §4.2).
//!
//! One job per `(song hash, recipe)`, in `<library>/stem-jobs/<hash>-<recipe
//! slug>/`: `request.json`, `state.json`, the tool's NDJSON in
//! `events.jsonl`, its stderr in `stderr.log`, and its output in `out/`. Jobs
//! run one at a time on a worker thread (separation is GPU-bound); a job that
//! was queued or running when the app quit runs again on the next start.
//!
//! The tool (`eseq-stems`, see [`tool`]) gets a JSON request on stdin
//! (`{"input", "out_dir", "recipe"}`) and answers with NDJSON on stdout:
//! `progress`, then `done` or `error`. `out_dir` receives one audio file per
//! stem role (`vocals.flac`, …), `analysis.json` and `notes.json`. On `done`
//! the stems go into the store as FLAC with `stem` derivations, the analysis
//! document is written beside the store, and its scalars are projected into
//! the song's attributes.

pub mod tool;

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sample_db::analysis_doc::{self, AnalysisDoc};
use crate::sample_db::store::{StoreFormat, STEM_FLAC_BITS};
use crate::sample_db::SampleDb;

/// The job directory beside `samples.db`.
pub const JOBS_DIR: &str = "stem-jobs";

/// The recipe asked for when none is named: the tool's default pipeline.
pub const DEFAULT_RECIPE: &str = "hq";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    Running,
    Done,
    Failed,
}

impl JobStatus {
    pub fn name(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobRequest {
    pub song: String,
    /// The recipe asked for; the stems record the one the tool reports.
    pub recipe: String,
    #[serde(default)]
    pub title: Option<String>,
    pub created_unix_ms: u128,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobState {
    pub status: JobStatus,
    #[serde(default)]
    pub progress: f64,
    #[serde(default)]
    pub stage: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The recipe the stems were recorded under, once done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_recipe: Option<String>,
}

impl JobState {
    fn queued() -> Self {
        Self { status: JobStatus::Queued, progress: 0.0, stage: String::new(), error: None, result_recipe: None }
    }
}

/// One job as the UI sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct JobView {
    pub request: JobRequest,
    pub state: JobState,
}

/// What finishing a job put in the library.
#[derive(Debug, Clone, PartialEq)]
pub struct FinalizeReport {
    pub recipe: String,
    /// role -> stem hash
    pub stems: BTreeMap<String, String>,
    pub doc_path: PathBuf,
}

/// The queue and its worker. Cheap to clone; clones share state.
#[derive(Clone)]
pub struct StemJobHost {
    inner: Arc<Mutex<HostState>>,
}

struct HostState {
    library_root: PathBuf,
    /// `None` resolves the tool when a job starts (so installing it while
    /// the app runs works); tests name a fake one.
    tool: Option<PathBuf>,
    jobs: Vec<(PathBuf, JobView)>,
    worker_running: bool,
    /// Bumped on every change, so the UI knows when to redraw.
    generation: u64,
}

impl StemJobHost {
    /// A host over `<library_root>/stem-jobs`, with the jobs left there by an
    /// earlier run: queued and interrupted ones are queued again (call
    /// [`Self::resume`] to start them).
    pub fn open(library_root: &Path, tool: Option<PathBuf>) -> Self {
        let mut jobs = Vec::new();
        if let Ok(entries) = fs::read_dir(library_root.join(JOBS_DIR)) {
            for entry in entries.flatten() {
                let dir = entry.path();
                let Ok(request) = read_json::<JobRequest>(&dir.join("request.json")) else {
                    continue;
                };
                let mut state = read_json::<JobState>(&dir.join("state.json")).unwrap_or_else(|_| JobState::queued());
                if state.status == JobStatus::Running {
                    state = JobState::queued();
                    let _ = write_json(&dir.join("state.json"), &state);
                }
                jobs.push((dir, JobView { request, state }));
            }
        }
        jobs.sort_by_key(|(_, job)| job.request.created_unix_ms);
        Self {
            inner: Arc::new(Mutex::new(HostState {
                library_root: library_root.to_path_buf(),
                tool,
                jobs,
                worker_running: false,
                generation: 0,
            })),
        }
    }

    /// Start the worker when jobs are waiting.
    pub fn resume(&self) {
        let start = {
            let mut state = self.inner.lock().unwrap();
            let waiting = state.jobs.iter().any(|(_, job)| job.state.status == JobStatus::Queued);
            let start = waiting && !state.worker_running;
            if start {
                state.worker_running = true;
            }
            start
        };
        if start {
            let host = self.clone();
            std::thread::Builder::new()
                .name("stem-jobs".into())
                .spawn(move || host.work())
                .expect("spawn stem job worker");
        }
    }

    /// Queue splitting `song` with `recipe`. Idempotent by `(song, recipe)`:
    /// a job already queued, running or done is left alone (false) unless
    /// `force` (Re-analyse), and a failed one is queued again.
    pub fn enqueue(&self, song: &str, title: Option<&str>, recipe: Option<&str>, force: bool) -> Result<bool, String> {
        let song = song.trim().to_ascii_lowercase();
        if !crate::sample_db::is_content_hash(&song) {
            return Err(format!("not a sample hash: {song}"));
        }
        let recipe = recipe.map(str::trim).filter(|recipe| !recipe.is_empty()).unwrap_or(DEFAULT_RECIPE).to_string();
        let queued = {
            let mut state = self.inner.lock().unwrap();
            let dir = state
                .library_root
                .join(JOBS_DIR)
                .join(format!("{song}-{}", analysis_doc::recipe_slug(&recipe)));
            let existing = state.jobs.iter().position(|(job_dir, _)| *job_dir == dir);
            if let Some(index) = existing {
                let status = state.jobs[index].1.state.status;
                let busy = matches!(status, JobStatus::Queued | JobStatus::Running);
                if busy || (status == JobStatus::Done && !force) {
                    return Ok(false);
                }
                state.jobs.remove(index);
            }
            fs::create_dir_all(&dir).map_err(|error| format!("failed to create {}: {error}", dir.display()))?;
            let request = JobRequest {
                song: song.clone(),
                recipe,
                title: title.map(str::to_string),
                created_unix_ms: unix_ms(),
            };
            let job_state = JobState::queued();
            write_json(&dir.join("request.json"), &request)?;
            write_json(&dir.join("state.json"), &job_state)?;
            state.jobs.push((dir, JobView { request, state: job_state }));
            state.generation += 1;
            true
        };
        self.resume();
        Ok(queued)
    }

    /// Every job, oldest first.
    pub fn jobs(&self) -> Vec<JobView> {
        self.inner.lock().unwrap().jobs.iter().map(|(_, job)| job.clone()).collect()
    }

    pub fn generation(&self) -> u64 {
        self.inner.lock().unwrap().generation
    }

    /// Whether the worker is busy (a job running or about to).
    pub fn is_working(&self) -> bool {
        self.inner.lock().unwrap().worker_running
    }

    fn update(&self, dir: &Path, change: impl FnOnce(&mut JobState)) {
        let mut state = self.inner.lock().unwrap();
        state.generation += 1;
        if let Some((_, job)) = state.jobs.iter_mut().find(|(job_dir, _)| job_dir == dir) {
            change(&mut job.state);
            let _ = write_json(&dir.join("state.json"), &job.state);
        }
    }

    fn work(&self) {
        loop {
            let next = {
                let mut state = self.inner.lock().unwrap();
                let next = state
                    .jobs
                    .iter()
                    .find(|(_, job)| job.state.status == JobStatus::Queued)
                    .map(|(dir, job)| (dir.clone(), job.request.clone()));
                if next.is_none() {
                    state.worker_running = false;
                    state.generation += 1;
                }
                next.map(|next| (next, state.library_root.clone(), state.tool.clone()))
            };
            let Some(((dir, request), library_root, configured)) = next else {
                return;
            };
            self.update(&dir, |state| {
                *state = JobState::queued();
                state.status = JobStatus::Running;
                state.stage = "starting".into();
            });
            let outcome = configured
                .map(Ok)
                .unwrap_or_else(tool::resolve_tool)
                .and_then(|tool| self.run_job(&tool, &library_root, &dir, &request));
            self.update(&dir, |state| match outcome {
                Ok(report) => {
                    state.status = JobStatus::Done;
                    state.progress = 1.0;
                    state.stage = "done".into();
                    state.error = None;
                    state.result_recipe = Some(report.recipe);
                }
                Err(error) => {
                    eprintln!("stem job {}: {error}", dir.display());
                    state.status = JobStatus::Failed;
                    state.error = Some(error);
                }
            });
        }
    }

    fn run_job(&self, tool: &Path, library_root: &Path, dir: &Path, request: &JobRequest) -> Result<FinalizeReport, String> {
        let store = library_root.join("samples");
        let input = crate::sample_db::store::stored_sample_path(&store, &request.song)
            .ok_or_else(|| format!("the song {} is not in the sample store", request.song))?;
        let out_dir = dir.join("out");
        let _ = fs::remove_dir_all(&out_dir);
        fs::create_dir_all(&out_dir).map_err(|error| format!("failed to create {}: {error}", out_dir.display()))?;
        let events_path = dir.join("events.jsonl");
        let mut events = File::create(&events_path)
            .map_err(|error| format!("failed to create {}: {error}", events_path.display()))?;
        let stderr = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(dir.join("stderr.log"))
            .map_err(|error| format!("failed to create stderr log: {error}"))?;
        let mut child = Command::new(tool)
            .args(["--eseq-tool-protocol", "1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr))
            .spawn()
            .map_err(|error| format!("failed to launch {}: {error}", tool.display()))?;
        let message = serde_json::json!({
            "input": input,
            "out_dir": out_dir,
            "recipe": request.recipe,
        });
        if let Some(mut stdin) = child.stdin.take() {
            writeln!(stdin, "{message}").map_err(|error| format!("failed to send the request: {error}"))?;
        }
        let mut done: Option<Value> = None;
        let mut failure: Option<String> = None;
        if let Some(stdout) = child.stdout.take() {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let _ = writeln!(events, "{line}");
                let Ok(event) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                match event_kind(&event) {
                    "progress" => {
                        let fraction = ["progress", "fraction", "value"]
                            .iter()
                            .find_map(|key| event.get(*key).and_then(Value::as_f64))
                            .map(|fraction| if fraction > 1.0 { fraction / 100.0 } else { fraction });
                        let stage = event.get("stage").and_then(Value::as_str).map(str::to_string);
                        self.update(dir, |state| {
                            if let Some(fraction) = fraction {
                                state.progress = fraction.clamp(0.0, 1.0);
                            }
                            if let Some(stage) = stage {
                                state.stage = stage;
                            }
                        });
                    }
                    "done" | "result" => done = Some(event),
                    "error" => {
                        failure = Some(
                            event.get("message").and_then(Value::as_str).unwrap_or("the stem tool failed").to_string(),
                        )
                    }
                    _ => {}
                }
            }
        }
        let status = child.wait().map_err(|error| format!("failed waiting for the stem tool: {error}"))?;
        if let Some(failure) = failure {
            return Err(failure);
        }
        let (Some(done), true) = (done, status.success()) else {
            return Err(format!("the stem tool exited ({status}) without finishing{}", stderr_tail(dir)));
        };
        self.update(dir, |state| state.stage = "importing".into());
        let mut db = SampleDb::open(&library_root.join("samples.db"))
            .map_err(|error| format!("failed to open the sample library: {error}"))?;
        finalize_job(&mut db, library_root, &request.song, &request.recipe, &out_dir, &done)
    }
}

/// The last lines of a job's stderr, for an error report.
fn stderr_tail(dir: &Path) -> String {
    let text = fs::read_to_string(dir.join("stderr.log")).unwrap_or_default();
    let lines: Vec<&str> = text.lines().rev().take(5).collect();
    if lines.is_empty() {
        return String::new();
    }
    let tail: Vec<&str> = lines.into_iter().rev().collect();
    format!(": {}", tail.join(" | "))
}

fn event_kind(event: &Value) -> &str {
    ["type", "event", "kind"].iter().find_map(|key| event.get(*key).and_then(Value::as_str)).unwrap_or("")
}

/// Put a finished job's output in the library: each stem into the store as
/// FLAC with a `stem` derivation of `song`, the transcription beside the
/// analysis, and the analysis document, projected into attributes.
pub fn finalize_job(
    db: &mut SampleDb,
    library_root: &Path,
    song: &str,
    requested_recipe: &str,
    out_dir: &Path,
    done: &Value,
) -> Result<FinalizeReport, String> {
    let store = library_root.join("samples");
    // The tool's `done` carries its result under `result`.
    let done = done.get("result").unwrap_or(done);
    let tool_doc: Option<AnalysisDoc> = match fs::read(out_dir.join("analysis.json")) {
        Ok(bytes) => Some(serde_json::from_slice(&bytes).map_err(|error| format!("invalid analysis.json: {error}"))?),
        Err(_) => None,
    };
    let recipe = done
        .get("recipe")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| tool_doc.as_ref().map(|doc| doc.recipe.clone()).filter(|recipe| !recipe.is_empty()))
        .unwrap_or_else(|| requested_recipe.to_string());
    // Stems record the separation recipe, so re-running only structure or
    // key never makes a new stem set; the document keeps the full recipe.
    let stem_recipe = done
        .get("stem_recipe")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| tool_doc.as_ref().and_then(|doc| doc.stem_recipe().map(str::to_string)))
        .unwrap_or_else(|| recipe.clone());
    let song_title = db.title_for_hash(song).ok().flatten();

    let mut stem_files: BTreeMap<String, PathBuf> = BTreeMap::new();
    if let Some(listed) = done.get("stems").and_then(Value::as_object) {
        for (role, path) in listed {
            if let Some(path) = path.as_str() {
                let path = PathBuf::from(path);
                stem_files.insert(role.clone(), if path.is_absolute() { path } else { out_dir.join(path) });
            }
        }
    } else if let Ok(entries) = fs::read_dir(out_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_audio = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "flac" | "wav"));
            let role = path.file_stem().and_then(|stem| stem.to_str()).map(str::to_string);
            if let (true, Some(role)) = (is_audio, role) {
                if role != "mix" {
                    stem_files.insert(role, path);
                }
            }
        }
    }
    if stem_files.is_empty() {
        return Err("the stem tool produced no stems".to_string());
    }

    let mut stems = BTreeMap::new();
    for (role, path) in &stem_files {
        let bytes = fs::read(path).map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        let hash = crate::sample_import::hex_sha256(&bytes);
        crate::sample_import::transcode_to_store_as(path, &hash, &store, StoreFormat::Flac(STEM_FLAC_BITS))?;
        let title = match &song_title {
            Some(title) => format!("{title} ({role})"),
            None => role.clone(),
        };
        db.insert_stem_sample(&hash, Some(&title), &[], song, role, &stem_recipe)
            .map_err(|error| format!("failed to add the {role} stem: {error}"))?;
        stems.insert(role.clone(), hash);
    }

    let mut doc = tool_doc.unwrap_or_default();
    doc.schema = analysis_doc::ANALYSIS_SCHEMA;
    doc.song = song.to_string();
    doc.recipe = recipe.clone();
    doc.stems = stems.clone();
    doc.extra.insert("stem_recipe".into(), Value::String(stem_recipe));
    if let Ok(notes) = fs::read(out_dir.join("notes.json")) {
        let hash = crate::sample_import::hex_sha256(&notes);
        let dir = analysis_doc::song_dir(library_root, song);
        fs::create_dir_all(&dir).map_err(|error| format!("failed to create {}: {error}", dir.display()))?;
        fs::write(dir.join(format!("notes-{hash}.json")), &notes)
            .map_err(|error| format!("failed to keep the transcription: {error}"))?;
        doc.notes_ref = Some(hash);
    }
    if doc.sample_rate.is_none() || doc.duration_frames.is_none() {
        if let Some(info) = crate::sample_db::store::stored_sample_path(&store, song)
            .and_then(|path| eseqlisp::audio::sample::wav_info(&path).ok())
        {
            doc.sample_rate.get_or_insert(info.sample_rate);
            doc.duration_frames.get_or_insert(info.frames as u64);
        }
    }
    let doc_path = analysis_doc::write_doc(library_root, &doc)?;
    db.project_analysis(song, &recipe).map_err(|error| format!("failed to project the analysis: {error}"))?;
    Ok(FinalizeReport { recipe, stems, doc_path })
}

static HOST: OnceLock<StemJobHost> = OnceLock::new();

/// The app's job host over the configured library, resumed on first use.
pub fn host() -> &'static StemJobHost {
    HOST.get_or_init(|| {
        let db_path = crate::app_paths::app_paths().sample_db_path();
        let root = db_path.parent().map(Path::to_path_buf).unwrap_or_default();
        let host = StemJobHost::open(&root, None);
        host.resume();
        host
    })
}

fn unix_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|duration| duration.as_millis()).unwrap_or(0)
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| format!("failed to encode {}: {error}", path.display()))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, bytes).map_err(|error| format!("failed to write {}: {error}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|error| format!("failed to write {}: {error}", path.display()))
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let bytes = fs::read(path).map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("failed to parse {}: {error}", path.display()))
}

#[cfg(test)]
mod tests;
