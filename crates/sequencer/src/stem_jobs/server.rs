//! The stem server: the one process that runs a library's stem jobs.
//!
//! It holds an exclusive lock on `<library>/stem-jobs/server.lock` (its pid
//! is written inside), runs whatever is queued, then keeps polling the job
//! folder for new jobs until it is stopped. It is detached from whoever
//! started it, so quitting the app does not stop a split half way through.
//!
//! Started on demand by [`super::host`] as `<exe> stem-server --library
//! <root>`, or by hand: `eseq stems serve`. Its log is
//! `<library>/stem-jobs/server.log` when started on demand.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use fs2::FileExt;

use super::{StemJobHost, JOBS_DIR};

/// The subcommand both `metal_seq` and `eseq` run the server under.
pub const SUBCOMMAND: &str = "stem-server";
pub const LOCK_FILE: &str = "server.lock";
pub const LOG_FILE: &str = "server.log";
/// While this file exists the server starts no job and holds the running
/// one stopped (SIGSTOP), so the GPU is free; removing it resumes.
pub const PAUSE_FILE: &str = "paused";

/// How often an idle server looks for new jobs.
const IDLE_POLL: Duration = Duration::from_secs(2);

pub fn lock_path(library_root: &Path) -> PathBuf {
    library_root.join(JOBS_DIR).join(LOCK_FILE)
}

pub fn pause_path(library_root: &Path) -> PathBuf {
    library_root.join(JOBS_DIR).join(PAUSE_FILE)
}

pub fn is_paused(library_root: &Path) -> bool {
    pause_path(library_root).exists()
}

/// Pause or resume the library's stem jobs; the server picks it up within
/// [`PAUSE_POLL`].
pub fn set_paused(library_root: &Path, paused: bool) -> Result<(), String> {
    let path = pause_path(library_root);
    let result = if paused {
        fs::create_dir_all(library_root.join(JOBS_DIR)).and_then(|_| fs::write(&path, b""))
    } else {
        match fs::remove_file(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        }
    };
    result.map_err(|error| format!("failed to update {}: {error}", path.display()))
}

/// How often a running job checks for a pause.
pub const PAUSE_POLL: Duration = Duration::from_millis(500);

/// The pid of the server running over `library_root`, if one is.
pub fn running_pid(library_root: &Path) -> Option<u32> {
    let mut file = OpenOptions::new().read(true).write(true).open(lock_path(library_root)).ok()?;
    if file.try_lock_exclusive().is_ok() {
        let _ = FileExt::unlock(&file);
        return None;
    }
    let mut text = String::new();
    let _ = file.read_to_string(&mut text);
    Some(text.trim().parse().unwrap_or(0))
}

/// Start a server over `library_root` with `program args` unless one is
/// running. The server is put in its own session, so it outlives the
/// starting process and its terminal. Returns whether one was started.
pub fn ensure_running(library_root: &Path, program: &Path, args: &[String]) -> Result<bool, String> {
    if running_pid(library_root).is_some() {
        return Ok(false);
    }
    let dir = library_root.join(JOBS_DIR);
    fs::create_dir_all(&dir).map_err(|error| format!("failed to create {}: {error}", dir.display()))?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(LOG_FILE))
        .map_err(|error| format!("failed to open the stem server log: {error}"))?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone().map_err(|error| error.to_string())?))
        .stderr(Stdio::from(log));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // A new session: no controlling terminal, no signals from the
        // starter's process group (Ctrl-C in the app's terminal).
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    command
        .spawn()
        .map_err(|error| format!("failed to start the stem server ({}): {error}", program.display()))?;
    Ok(true)
}

/// Run the server over `library_root` in this process: take the lock, run
/// every queued job, then (unless `until_idle`) wait for more forever.
/// Fails at once when another server holds the lock.
pub fn serve(library_root: &Path, tool: Option<PathBuf>, until_idle: bool) -> Result<(), String> {
    let dir = library_root.join(JOBS_DIR);
    fs::create_dir_all(&dir).map_err(|error| format!("failed to create {}: {error}", dir.display()))?;
    let mut lock: File = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path(library_root))
        .map_err(|error| format!("failed to open {}: {error}", lock_path(library_root).display()))?;
    if lock.try_lock_exclusive().is_err() {
        return Err(format!(
            "a stem server is already running over {} (pid {})",
            library_root.display(),
            running_pid(library_root).map_or("?".to_string(), |pid| pid.to_string())
        ));
    }
    let _ = lock.set_len(0);
    let _ = lock.seek(SeekFrom::Start(0));
    let _ = write!(lock, "{}", std::process::id());
    let _ = lock.flush();

    // Holding the lock, no one else runs jobs: a job left "running" was
    // interrupted, and `open` queues it again.
    let host = StemJobHost::open(library_root, tool);
    let waiting = |host: &StemJobHost| {
        host.jobs().iter().filter(|job| job.state.status == super::JobStatus::Queued).count()
    };
    log(&format!("serving {} (pid {}), {} job(s) queued", dir.display(), std::process::id(), waiting(&host)));
    let mut was_paused = false;
    loop {
        let paused = is_paused(library_root);
        if paused != was_paused {
            log(if paused { "paused" } else { "resumed" });
            was_paused = paused;
        }
        if paused {
            std::thread::sleep(PAUSE_POLL);
            continue;
        }
        let before = waiting(&host);
        host.run_pending();
        if before > 0 {
            let jobs = host.jobs();
            let failed = jobs.iter().filter(|job| job.state.status == super::JobStatus::Failed).count();
            let done = jobs.iter().filter(|job| job.state.status == super::JobStatus::Done).count();
            log(&format!("queue empty: {done} done, {failed} failed in all"));
        }
        if until_idle {
            return Ok(());
        }
        std::thread::sleep(IDLE_POLL);
        host.reload();
    }
}

fn log(message: &str) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    eprintln!("[stem-server {now}] {message}");
}

/// Parse `[--library DIR] [--once]` and serve; `default_root` when no
/// library is named.
pub fn run_cli(args: impl Iterator<Item = String>, default_root: impl FnOnce() -> PathBuf) -> Result<(), String> {
    let mut root: Option<PathBuf> = None;
    let mut once = false;
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--library" => root = Some(PathBuf::from(args.next().ok_or("--library needs a path")?)),
            "--once" => once = true,
            other => return Err(format!("unknown {SUBCOMMAND} option: {other}")),
        }
    }
    let root = root.unwrap_or_else(default_root);
    show_menubar(&root);
    serve(&root, None, once)
}

/// `ESEQ_STEM_MENUBAR=0` keeps [`show_menubar`] from opening the app.
pub const MENUBAR_ENV: &str = "ESEQ_STEM_MENUBAR";

/// Open StemMenu (`tools/stem-menubar`), the menu bar status for the
/// server, when it is installed: a job running in the background, out of
/// sight, should never be a surprise. `open` leaves a running copy alone.
fn show_menubar(library_root: &Path) {
    #[cfg(target_os = "macos")]
    {
        if std::env::var(MENUBAR_ENV).is_ok_and(|value| value.trim() == "0") {
            return;
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let candidates = [
            home.map(|home| home.join("Applications/StemMenu.app")),
            Some(PathBuf::from("/Applications/StemMenu.app")),
            // A dev checkout's own build (tools/stem-menubar/build.sh).
            Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/stem-menubar/build/StemMenu.app")),
        ];
        let Some(app) = candidates.into_iter().flatten().find(|app| app.is_dir()) else {
            return;
        };
        let result = Command::new("open")
            .arg("-g")
            .arg("--env")
            .arg(format!("ESEQ_STEM_LIBRARY={}", library_root.display()))
            .arg(&app)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match result {
            Ok(status) if status.success() => log(&format!("opened {}", app.display())),
            _ => log(&format!("could not open {}", app.display())),
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = library_root;
}
