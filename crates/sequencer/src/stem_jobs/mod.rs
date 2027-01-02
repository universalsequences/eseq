//! Durable host for stem-split and analysis jobs (spores-spec §3.8, §4.2).
//!
//! One job per `(song hash, recipe)`, in `<library>/stem-jobs/<hash>-<recipe
//! slug>/`: `request.json`, `state.json`, the tool's NDJSON in
//! `events.jsonl`, its stderr in `stderr.log`, and its output in `out/`.
//!
//! Jobs run in the stem server ([`server`]), a process of its own that
//! outlives the app: the app and the `eseq` CLI only write jobs to disk,
//! start the server when none is running, and read the jobs' state back.
//! The server runs one job at a time (separation is GPU-bound); a job that
//! was running when the server stopped runs again when it next starts, up
//! to [`MAX_INTERRUPTED_RUNS`] times. A running tool is killed when it
//! endangers the machine's memory, and over-long songs are refused up front
//! (see [`memory`]).
//!
//! The tool (`eseq-stems`, see [`tool`]) gets a JSON request on stdin
//! (`{"input", "out_dir", "recipe"}`) and answers with NDJSON on stdout:
//! `progress`, then `done` or `error`. `out_dir` receives one audio file per
//! stem role (`vocals.flac`, …), `analysis.json` and `notes.json`. On `done`
//! the stems go into the store as FLAC with `stem` derivations, the analysis
//! document is written beside the store, and its scalars are projected into
//! the song's attributes. The stem files are then removed from `out/`.

pub mod memory;
pub mod server;
pub mod tool;

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sample_db::analysis_doc::{self, AnalysisDoc};
use crate::sample_db::store::{StoreFormat, STEM_FLAC_BITS};
use crate::sample_db::SampleDb;

/// The job directory beside `samples.db`.
pub const JOBS_DIR: &str = "stem-jobs";

/// The recipe asked for when none is named: the tool's default pipeline.
pub const DEFAULT_RECIPE: &str = "fission-small";

/// The splitters offered in the UI: the tool's recipe name and its label.
/// The names match `RECIPES` in `tools/stem-tools/src/eseq_stems/pipeline.py`.
pub const SPLITTERS: &[(&str, &str)] =
    &[(DEFAULT_RECIPE, "Stem Fission Small"), ("hq", "BS-RoFormer")];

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
    /// How many runs of this job died with the server (found "running" on
    /// open). A job that takes the server (or the machine) down with it
    /// would otherwise rerun forever; see [`MAX_INTERRUPTED_RUNS`].
    #[serde(default, skip_serializing_if = "is_zero")]
    pub interrupted: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Runs a job may lose to a dying server before it is failed rather than
/// queued again. Asking for the job again starts the count over.
pub const MAX_INTERRUPTED_RUNS: u32 = 2;

impl JobState {
    fn queued() -> Self {
        Self {
            status: JobStatus::Queued,
            progress: 0.0,
            stage: String::new(),
            error: None,
            result_recipe: None,
            interrupted: 0,
        }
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

/// How a host gets its jobs run.
#[derive(Debug, Clone)]
enum HostMode {
    /// Jobs run on a worker thread in this process: the stem server, and
    /// tests.
    InProcess,
    /// Jobs run in the stem server; this host reads their state from disk.
    /// `server` is the command that starts one (none: never start it).
    Client { server: Option<(PathBuf, Vec<String>)> },
}

/// How stale a client's view of the jobs may get before it reads them again.
const CLIENT_RESCAN: Duration = Duration::from_millis(750);

struct HostState {
    mode: HostMode,
    /// When a client last read the jobs from disk.
    scanned: Option<Instant>,
    library_root: PathBuf,
    /// `None` resolves the tool when a job starts (so installing it while
    /// the app runs works); tests name a fake one.
    tool: Option<PathBuf>,
    jobs: Vec<(PathBuf, JobView)>,
    worker_running: bool,
    /// Bumped on every change, so the UI knows when to redraw.
    generation: u64,
    /// The hard memory ceiling for a running tool ([`memory::limit_bytes`]
    /// unless a test sets it); see [`memory::verdict`].
    memory_limit: Option<u64>,
    /// Longest song a job may split ([`memory::max_song_seconds`] unless a
    /// test sets it).
    max_song_seconds: f64,
}

impl StemJobHost {
    /// A host over `<library_root>/stem-jobs`, with the jobs left there by an
    /// earlier run: queued and interrupted ones are queued again (call
    /// [`Self::resume`] to start them), except that a job interrupted
    /// [`MAX_INTERRUPTED_RUNS`] times fails instead.
    ///
    /// Only the process that runs the jobs may open one this way: the stem
    /// server, holding its lock (or a test).
    pub fn open(library_root: &Path, tool: Option<PathBuf>) -> Self {
        let mut jobs = scan_jobs(library_root, &[]);
        for (dir, job) in &mut jobs {
            if job.state.status == JobStatus::Running {
                let interrupted = job.state.interrupted + 1;
                let stage = std::mem::take(&mut job.state.stage);
                job.state = JobState { interrupted, ..JobState::queued() };
                if interrupted >= MAX_INTERRUPTED_RUNS {
                    job.state.status = JobStatus::Failed;
                    job.state.error = Some(format!(
                        "stopped {interrupted} times while running (last in \"{stage}\"), so it is not run again \
                         automatically: it may be crashing the stem server or the machine"
                    ));
                }
                let _ = write_json(&dir.join("state.json"), &job.state);
            }
        }
        Self::with(HostMode::InProcess, library_root, tool, jobs)
    }

    /// A host that leaves running jobs to the stem server: enqueuing writes
    /// the job and starts the server with `server` (program and arguments)
    /// when none is running, and the jobs are read back from disk.
    pub fn open_client(library_root: &Path, server: Option<(PathBuf, Vec<String>)>) -> Self {
        let jobs = scan_jobs(library_root, &[]);
        let host = Self::with(HostMode::Client { server }, library_root, None, jobs);
        host.inner.lock().unwrap().scanned = Some(Instant::now());
        host
    }

    fn with(mode: HostMode, library_root: &Path, tool: Option<PathBuf>, jobs: Vec<(PathBuf, JobView)>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HostState {
                mode,
                scanned: None,
                library_root: library_root.to_path_buf(),
                tool,
                jobs,
                worker_running: false,
                generation: 0,
                memory_limit: memory::limit_bytes(),
                max_song_seconds: memory::max_song_seconds(),
            })),
        }
    }

    fn is_client(&self) -> bool {
        matches!(self.inner.lock().unwrap().mode, HostMode::Client { .. })
    }

    /// Read the jobs from disk again (another process may have queued,
    /// run or finished some); bumps the generation when anything moved.
    pub fn reload(&self) {
        // Scanned under the lock: a job updated during the scan would
        // otherwise be put back to the state read before the update.
        let mut state = self.inner.lock().unwrap();
        let jobs = scan_jobs(&state.library_root, &state.jobs);
        state.scanned = Some(Instant::now());
        if state.jobs != jobs {
            state.jobs = jobs;
            state.generation += 1;
        }
    }

    /// A client reads the jobs again once its view is stale.
    fn refresh_client(&self) {
        let stale = {
            let state = self.inner.lock().unwrap();
            matches!(state.mode, HostMode::Client { .. })
                && state.scanned.is_none_or(|scanned| scanned.elapsed() >= CLIENT_RESCAN)
        };
        if stale {
            self.reload();
        }
    }

    /// Get waiting jobs going: a client starts the stem server when none is
    /// running, an in-process host its worker thread.
    pub fn resume(&self) {
        let (client_server, root, waiting) = {
            let state = self.inner.lock().unwrap();
            let waiting = state.jobs.iter().any(|(_, job)| job.state.status == JobStatus::Queued);
            match &state.mode {
                HostMode::Client { server } => (Some(server.clone()), state.library_root.clone(), waiting),
                HostMode::InProcess => (None, state.library_root.clone(), waiting),
            }
        };
        if let Some(server) = client_server {
            if let (true, Some((program, args))) = (waiting, server) {
                if let Err(error) = server::ensure_running(&root, &program, &args) {
                    eprintln!("stem jobs: {error}");
                }
            }
            return;
        }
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
                .spawn(move || {
                    host.run_pending();
                    let mut state = host.inner.lock().unwrap();
                    state.worker_running = false;
                    state.generation += 1;
                })
                .expect("spawn stem job worker");
        }
    }

    /// Queue splitting `song` with `recipe`. Idempotent by `(song, recipe)`:
    /// a job already queued, running or done is left alone (false) unless
    /// `force` (Re-analyse), and a failed one is queued again. With no
    /// `recipe`, a split by any recipe counts ([`Self::has_split`]), so a
    /// new default does not split the library again.
    pub fn enqueue(&self, song: &str, title: Option<&str>, recipe: Option<&str>, force: bool) -> Result<bool, String> {
        let song = song.trim().to_ascii_lowercase();
        if !crate::sample_db::is_content_hash(&song) {
            return Err(format!("not a sample hash: {song}"));
        }
        let recipe = recipe.map(str::trim).filter(|recipe| !recipe.is_empty());
        if self.is_client() {
            self.reload();
        }
        if recipe.is_none() && !force && self.has_split(&song) {
            return Ok(false);
        }
        let recipe = recipe.unwrap_or(DEFAULT_RECIPE).to_string();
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

    /// Whether `song` has been split, or is about to be, by any recipe.
    pub fn has_split(&self, song: &str) -> bool {
        self.refresh_client();
        let state = self.inner.lock().unwrap();
        state.jobs.iter().any(|(_, job)| job.request.song == song && job.state.status != JobStatus::Failed)
    }

    /// Every job, oldest first.
    pub fn jobs(&self) -> Vec<JobView> {
        self.refresh_client();
        self.inner.lock().unwrap().jobs.iter().map(|(_, job)| job.clone()).collect()
    }

    pub fn generation(&self) -> u64 {
        self.refresh_client();
        self.inner.lock().unwrap().generation
    }

    /// Whether work is outstanding: for an in-process host, its worker is
    /// busy; for a client, some job is queued or running.
    pub fn is_working(&self) -> bool {
        self.refresh_client();
        let state = self.inner.lock().unwrap();
        match state.mode {
            HostMode::InProcess => state.worker_running,
            HostMode::Client { .. } => state
                .jobs
                .iter()
                .any(|(_, job)| matches!(job.state.status, JobStatus::Queued | JobStatus::Running)),
        }
    }

    fn update(&self, dir: &Path, change: impl FnOnce(&mut JobState)) {
        let mut state = self.inner.lock().unwrap();
        state.generation += 1;
        if let Some((_, job)) = state.jobs.iter_mut().find(|(job_dir, _)| job_dir == dir) {
            change(&mut job.state);
            let _ = write_json(&dir.join("state.json"), &job.state);
        }
    }

    /// Replace the memory budget for tools started after this.
    pub fn set_memory_limit(&self, limit: Option<u64>) {
        self.inner.lock().unwrap().memory_limit = limit;
    }

    /// Replace the longest song a job may split.
    pub fn set_max_song_seconds(&self, seconds: f64) {
        self.inner.lock().unwrap().max_song_seconds = seconds;
    }

    fn stage_of(&self, dir: &Path) -> Option<String> {
        let state = self.inner.lock().unwrap();
        state.jobs.iter().find(|(job_dir, _)| job_dir == dir).map(|(_, job)| job.state.stage.clone())
    }

    /// Run queued jobs, oldest first, until none is left; reads the jobs
    /// from disk before each one, so jobs other processes queued run too.
    pub fn run_pending(&self) {
        loop {
            self.reload();
            // Taken and marked running under one lock, so two workers never
            // run the same job.
            let next = {
                let mut state = self.inner.lock().unwrap();
                let (library_root, tool) = (state.library_root.clone(), state.tool.clone());
                if server::is_paused(&library_root) {
                    return;
                }
                let next = state.jobs.iter_mut().find(|(_, job)| job.state.status == JobStatus::Queued).map(|(dir, job)| {
                    job.state = JobState {
                        status: JobStatus::Running,
                        stage: "starting".into(),
                        interrupted: job.state.interrupted,
                        ..JobState::queued()
                    };
                    let _ = write_json(&dir.join("state.json"), &job.state);
                    (dir.clone(), job.request.clone(), library_root, tool)
                });
                state.generation += u64::from(next.is_some());
                next
            };
            let Some((dir, request, library_root, configured)) = next else {
                return;
            };
            let title = request.title.clone().unwrap_or_else(|| request.song.clone());
            eprintln!("stem job {title}: started ({})", request.recipe);
            let started = Instant::now();
            let outcome = configured
                .map(Ok)
                .unwrap_or_else(tool::resolve_tool)
                .and_then(|tool| self.run_job(&tool, &library_root, &dir, &request));
            match &outcome {
                Ok(_) => eprintln!("stem job {title}: done in {}s", started.elapsed().as_secs()),
                Err(_) => eprintln!("stem job {title}: failed after {}s", started.elapsed().as_secs()),
            }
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
        // Some stages hold the whole song at once and grow with its length;
        // refuse a song too long for them before spending minutes on it.
        let max_seconds = self.inner.lock().unwrap().max_song_seconds;
        if let Ok(info) = eseqlisp::audio::sample::wav_info(&input) {
            if info.seconds() > max_seconds {
                return Err(format!(
                    "the song is {:.1} minutes long; songs over {:.0} minutes are not split yet, because \
                     analysing one would exhaust memory (set {} to change the limit)",
                    info.seconds() / 60.0,
                    max_seconds / 60.0,
                    memory::MAX_SONG_MINUTES_ENV,
                ));
            }
        }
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
        let mut command = Command::new(tool);
        command.args(["--eseq-tool-protocol", "1"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::from(stderr));
        // Its own process group, so a pause stops the tool and anything it spawns.
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        let mut child = command.spawn().map_err(|error| format!("failed to launch {}: {error}", tool.display()))?;
        let watch = ToolWatch::start(library_root, dir, child.id(), self.clone());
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
        let (killed, peak) = watch.finish();
        if let Some(peak) = peak {
            eprintln!("stem job {}: peak memory {:.1} GiB", dir.display(), peak as f64 / memory::GIB);
        }
        if let Some(killed) = killed {
            return Err(killed);
        }
        if let Some(failure) = failure {
            return Err(failure);
        }
        let (Some(done), true) = (done, status.success()) else {
            return Err(format!("the stem tool exited ({status}) without finishing{}", stderr_tail(dir)));
        };
        self.update(dir, |state| state.stage = "importing".into());
        let mut db = SampleDb::open(&library_root.join("samples.db"))
            .map_err(|error| format!("failed to open the sample library: {error}"))?;
        let report = finalize_job(&mut db, library_root, &request.song, &request.recipe, &out_dir, &done)?;
        remove_imported_stems(&out_dir, &store, &report);
        Ok(report)
    }
}

/// Delete a finished job's stem audio, which the store now holds; the
/// analysis and transcription stay for inspection. Keeps everything when any
/// stem is missing from the store.
fn remove_imported_stems(out_dir: &Path, store: &Path, report: &FinalizeReport) {
    let stored = |hash: &String| crate::sample_db::store::stored_sample_path(store, hash).is_some();
    if !report.stems.values().all(stored) {
        return;
    }
    for role in report.stems.keys() {
        for ext in ["flac", "wav"] {
            let path = out_dir.join(format!("{role}.{ext}"));
            if path.is_file() {
                if let Err(error) = fs::remove_file(&path) {
                    eprintln!("stem job: failed to remove {}: {error}", path.display());
                }
            }
        }
    }
}

/// Watches a running tool's process group: holds it stopped while the
/// library is paused, and kills it when [`memory::verdict`] says it is
/// endangering the machine. Ended by [`Self::finish`] (or dropping it),
/// which resumes the tool if it was stopped.
struct ToolWatch {
    finished: Arc<std::sync::atomic::AtomicBool>,
    outcome: Arc<Mutex<WatchOutcome>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
struct WatchOutcome {
    killed: Option<String>,
    peak: Option<u64>,
}

impl ToolWatch {
    fn start(library_root: &Path, dir: &Path, pid: u32, host: StemJobHost) -> Self {
        use std::sync::atomic::Ordering;
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let outcome = Arc::new(Mutex::new(WatchOutcome::default()));
        let (root, dir, done, report) = (library_root.to_path_buf(), dir.to_path_buf(), finished.clone(), outcome.clone());
        let limit = host.inner.lock().unwrap().memory_limit;
        let physical = memory::physical_bytes();
        let thread = std::thread::spawn(move || {
            let mut stopped = false;
            while !done.load(Ordering::Relaxed) {
                if let Some(used) = memory::group_bytes(pid) {
                    let mut report = report.lock().unwrap();
                    report.peak = Some(report.peak.unwrap_or(0).max(used));
                    if report.killed.is_none() {
                        if let Some(reason) = memory::verdict(used, limit, physical, memory::pressure()) {
                            kill_group(pid);
                            let stage = host.stage_of(&dir).unwrap_or_default();
                            let message = format!("stopped in \"{stage}\" to keep the machine responsive: {reason}");
                            eprintln!("stem job {}: {message}", dir.display());
                            report.killed = Some(message);
                        }
                    }
                }
                let paused = server::is_paused(&root);
                if paused != stopped {
                    signal_group(pid, paused);
                    stopped = paused;
                    eprintln!("stem job {}: {}", dir.display(), if paused { "paused" } else { "resumed" });
                    host.update(&dir, |state| {
                        if paused {
                            state.stage = format!("paused ({})", state.stage);
                        } else if let Some(stage) = state.stage.strip_prefix("paused (").and_then(|s| s.strip_suffix(')')) {
                            state.stage = stage.to_string();
                        }
                    });
                }
                std::thread::sleep(server::PAUSE_POLL);
            }
            if stopped {
                signal_group(pid, false);
            }
        });
        Self { finished, outcome, thread: Some(thread) }
    }

    /// End the watch: why it killed the tool, if it did, and the most
    /// memory the tool was seen using.
    fn finish(mut self) -> (Option<String>, Option<u64>) {
        self.stop();
        let mut outcome = self.outcome.lock().unwrap();
        (outcome.killed.take(), outcome.peak)
    }

    fn stop(&mut self) {
        self.finished.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ToolWatch {
    fn drop(&mut self) {
        self.stop();
    }
}

/// SIGKILL the process group led by `pid` (a stopped group dies too).
fn kill_group(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

/// SIGSTOP (`stop`) or SIGCONT the process group led by `pid`.
fn signal_group(pid: u32, stop: bool) {
    #[cfg(unix)]
    unsafe {
        libc::kill(-(pid as i32), if stop { libc::SIGSTOP } else { libc::SIGCONT });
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

/// The configured library's root (the folder holding `samples.db`).
pub fn library_root() -> PathBuf {
    let db_path = crate::app_paths::app_paths().sample_db_path();
    db_path.parent().map(Path::to_path_buf).unwrap_or_default()
}

/// This process's client of the stem server over the configured library;
/// on first use it starts the server when jobs are waiting. The server is
/// this same executable run as `<exe> stem-server --library <root>` (both
/// `metal_seq` and `eseq` answer to it).
pub fn host() -> &'static StemJobHost {
    HOST.get_or_init(|| {
        let root = library_root();
        // `ESEQ_STEM_SERVER=manual`: queue only; whoever set it runs the server.
        let manual = std::env::var("ESEQ_STEM_SERVER").is_ok_and(|mode| mode == "manual");
        let server = std::env::current_exe().ok().filter(|_| !manual).map(|exe| {
            (exe, vec![server::SUBCOMMAND.to_string(), "--library".to_string(), root.display().to_string()])
        });
        let host = StemJobHost::open_client(&root, server);
        host.resume();
        host
    })
}

/// Returns the global stem job host if it has already been started, without
/// opening or resuming on-disk jobs.
pub fn try_host() -> Option<&'static StemJobHost> {
    HOST.get()
}

/// The jobs under `<library_root>/stem-jobs`, oldest first. A waiting job's
/// request is read every time (StemMenu reorders the queue by rewriting
/// `created_unix_ms`); the others no longer change, so those already in
/// `known` are not read again.
fn scan_jobs(library_root: &Path, known: &[(PathBuf, JobView)]) -> Vec<(PathBuf, JobView)> {
    let mut jobs = Vec::new();
    let Ok(entries) = fs::read_dir(library_root.join(JOBS_DIR)) else {
        return jobs;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let known = known.iter().find(|(known_dir, _)| *known_dir == dir).map(|(_, job)| job);
        let request = match known {
            Some(job) if job.state.status != JobStatus::Queued => job.request.clone(),
            _ => match (read_json::<JobRequest>(&dir.join("request.json")), known) {
                (Ok(request), _) => request,
                (Err(_), Some(job)) => job.request.clone(),
                (Err(_), None) => continue,
            },
        };
        let state = read_json::<JobState>(&dir.join("state.json")).unwrap_or_else(|_| JobState::queued());
        jobs.push((dir, JobView { request, state }));
    }
    jobs.sort_by(|(a_dir, a), (b_dir, b)| {
        a.request.created_unix_ms.cmp(&b.request.created_unix_ms).then_with(|| a_dir.cmp(b_dir))
    });
    jobs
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
