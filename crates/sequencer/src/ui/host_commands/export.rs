use crate::presented::ExportView;
use crate::*;
use sequencer::bounce::{
    job::{ExportJob, ExportJobSettings, WorkerStatus},
};
use std::cell::RefCell;

pub(super) const COMMANDS: &[&str] = &[
    "export-song-open",
    "export-song-start",
    "export-song-cancel",
    "export-song-reveal",
];
thread_local! {
    static JOB: RefCell<Option<ExportJob>> = const { RefCell::new(None) };
    static LAST_POLL: RefCell<Option<Instant>> = const { RefCell::new(None) };
}

fn message(editor: &mut Editor, text: String) {
    present_export(editor.runtime_mut(), |x| x.message = text);
    refresh(editor);
}

fn refresh(editor: &mut Editor) {
    editor.runtime_mut().run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.mark_needs_redraw();
}

/// Present one complete job transition: the next tick's host-kinds push
/// repaints the open modal, with no transport/UI epoch or user gesture.
pub(crate) fn publish_job_status(editor: &mut Editor, status: &WorkerStatus, running: bool) {
    let text = match status {
        WorkerStatus::Preparing => "Preparing export…".into(),
        WorkerStatus::Rendering { percent } => format!("Exporting audio — {percent}%"),
        WorkerStatus::Completed { tail_warning, .. } => if *tail_warning {
            "Export complete. Audio remains at the end; consider a longer tail."
        } else {
            "Export complete."
        }
        .into(),
        WorkerStatus::Cancelled => "Export cancelled.".into(),
        WorkerStatus::Failed { message, .. } => format!("Export failed: {message}"),
    };
    let percent = match status {
        WorkerStatus::Rendering { percent } => *percent as f64,
        WorkerStatus::Completed { .. } => 100.0,
        _ => -1.0,
    };
    present_export(editor.runtime_mut(), |x| {
        x.busy = running;
        x.done = !running && matches!(status, WorkerStatus::Completed { .. });
        x.percent = percent;
    });
    message(editor, text);
}

pub(super) fn handle(
    name: &str,
    payload: Value,
    app: &mut app::App,
    editor: &mut Editor,
    _ctx: &mut LoopCtx<'_>,
) {
    let result = (|| -> Result<(), String> {
        match name {
            "export-song-open" => {
                let running = JOB.with(|job| job.borrow().as_ref().is_some_and(ExportJob::running));
                if !running {
                    let name = app.current_project_name.as_deref().unwrap_or("Untitled");
                    let paths = sequencer::app_paths::app_paths();
                    let end = app.state.committed_arrangement()
                        .ok_or("Project has no arrangement")?.end_beat;
                    let folder = paths.recordings_dir();
                    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
                    let filename = sequencer::bounce::job::next_name(&folder, name)
                        .map_err(|e| e.to_string())?;
                    JOB.with(|value| *value.borrow_mut() = None);
                    let rt = editor.runtime_mut();
                    // The view's drafts take these now: the kind fields land
                    // at the next tick.
                    let reset_args = vec![Value::String(filename.clone()), Value::Number(end)];
                    present_export(rt, |x| {
                        *x = ExportView {
                            default_name: filename,
                            project: name.to_owned(),
                            folder: folder.display().to_string(),
                            end,
                            reveal_label: if cfg!(target_os = "macos") {
                                "Show in Finder"
                            } else {
                                "Open folder"
                            }
                            .into(),
                            // Kept until the next export starts.
                            output_name: std::mem::take(&mut x.output_name),
                            ..ExportView::default()
                        }
                    });
                    let reset = rt
                        .global_value("eseq.export-song/reset")
                        .ok_or("Export UI is unavailable")?;
                    rt.invoke(reset, reset_args).map_err(|e| format!("{e:?}"))?;
                }
                if !editor.switch_active_tile_to_buffer_named("*arrangement*") {
                    editor.switch_active_tile_to_buffer_named("*sequencer*");
                }
                editor
                    .runtime_mut()
                    .eval_str("(eseq.export-song/open)")
                    .map_err(|e| format!("{e:?}"))?;
            }
            "export-song-start" => {
                if JOB.with(|job| job.borrow().as_ref().is_some_and(ExportJob::running)) {
                    return Err("An export is already running".into());
                }
                let Value::Map(map) = payload else {
                    return Err("Missing export settings".into());
                };
                let read = |key| map_string(&map, key).ok_or_else(|| format!("Missing {key}"));
                let filename = read("name")?;
                let rate: u32 = read("sample-rate")?
                    .parse()
                    .map_err(|_| "Invalid sample rate")?;
                let tail: f64 = read("tail")?.parse().map_err(|_| "Invalid tail duration")?;
                let selection = if read("range")? == "Beat range" {
                    Some((
                        read("start")?
                            .parse::<f64>()
                            .map_err(|_| "Invalid start beat")?,
                        read("end")?
                            .parse::<f64>()
                            .map_err(|_| "Invalid end beat")?,
                    ))
                } else {
                    None
                };
                pull_named_scratch_buffer_into_project(editor, app);
                let project = app.capture_export_project()?;
                let destination = sequencer::bounce::job::destination(
                    &sequencer::app_paths::app_paths().recordings_dir(),
                    &filename,
                )
                .map_err(|e| e.to_string())?;
                let job = ExportJob::start(
                    &std::env::current_exe().map_err(|e| e.to_string())?,
                    &project,
                    ExportJobSettings {
                        destination,
                        sample_rate: rate,
                        tail_seconds: tail,
                        selection,
                        target: sequencer::bounce::BounceTarget::Master,
                        audio_store_dir: Some(app.audio_store_dir()),
                    },
                )
                .map_err(|e| e.to_string())?;
                let output_name = job.destination.file_name().unwrap().to_string_lossy();
                present_export(editor.runtime_mut(), |x| {
                    x.output_name = output_name.into_owned()
                });
                JOB.with(|value| *value.borrow_mut() = Some(job));
                publish_job_status(editor, &WorkerStatus::Preparing, true);
            }
            "export-song-cancel" => {
                JOB.with(|job| job.borrow().as_ref().map(ExportJob::cancel).transpose())
                    .map_err(|e| e.to_string())?;
                message(editor, "Cancelling…".into());
            }
            "export-song-reveal" => {
                let path = JOB
                    .with(|job| {
                        job.borrow()
                            .as_ref()
                            .filter(|j| {
                                !j.running() && matches!(j.status, WorkerStatus::Completed { .. })
                            })
                            .map(|j| j.destination.clone())
                    })
                    .ok_or("No completed export to reveal")?;
                super::file_menu::reveal_in_file_manager(&path)?;
            }
            _ => {}
        }
        Ok(())
    })();
    if let Err(error) = result {
        message(editor, error.clone());
        editor.show_transient_message(error);
    }
    refresh(editor);
}

pub(crate) fn poll(editor: &mut Editor) {
    let due = LAST_POLL.with(|last| {
        let mut last = last.borrow_mut();
        if last.is_some_and(|t| t.elapsed() < Duration::from_millis(100)) {
            return false;
        }
        *last = Some(Instant::now());
        true
    });
    if !due {
        return;
    }
    JOB.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(job) = slot.as_mut().filter(|job| job.running()) else {
            return;
        };
        let before = job.status.clone();
        if let Err(error) = job.poll() {
            let _ = job.cancel();
            message(editor, format!("Export status error: {error}"));
            return;
        }
        if before == job.status && job.running() {
            return;
        }
        publish_job_status(editor, &job.status, job.running());
    });
}
