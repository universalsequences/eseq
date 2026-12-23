//! Host commands for audio-track regions (docs/audio-tracks-spec.md §7,
//! §8.1). Each routes to one `App` method in `sequencer::app::audio_tracks`,
//! which edits the committed arrangement as one undo step; results land on
//! the status line like every arrangement edit (`song::song_edit_landed`).

use crate::*;

use sequencer::app::audio_tracks::{AudioRegionPatch, BounceToAudioSpec, FadeHandle, Place, RangeEdit};
use sequencer::bounce::job::{ExportJob, ExportJobSettings, WorkerStatus};
use sequencer::sequencer::{ChannelMode, ClipId, FadeDirection, WarpMode};
use std::cell::RefCell;

use super::song::{clip_ids, payload_map, require_number, require_whole};
use crate::history_commands::map_bool;

pub(super) const COMMANDS: &[&str] = &[
    "audio-regions-drop",
    "audio-region-move",
    "audio-regions-move",
    "audio-region-resize",
    "audio-region-slip",
    "audio-region-slip-end",
    "audio-region-split",
    "audio-region-duplicate",
    "audio-regions-delete",
    "audio-region-set",
    "audio-region-edit",
    "audio-region-edit-range",
    "audio-regions-normalize",
    "audio-region-audition",
    "audio-consolidate",
    "bounce-to-audio",
    "audio-region-set-window",
    "audio-region-fade",
    "audio-region-fade-end",
    "audio-regions-paste",
    "audio-lock-select",
    "audio-track-set-input",
    "audio-track-set-monitor",
    "audio-record-offset",
];

type PayloadMap = HashMap<String, Rc<RefCell<Value>>>;

fn optional_track(map: &PayloadMap) -> Result<Option<usize>, String> {
    match map.get("track").map(|cell| cell.borrow().clone()) {
        None | Some(Value::Nil) => Ok(None),
        Some(_) => require_whole(map, "track").map(|track| Some(track as usize)),
    }
}

fn region_id(map: &PayloadMap) -> Result<ClipId, String> {
    require_whole(map, "id").map(ClipId)
}

/// `:paths` (a list) or `:path` (one), as file paths.
fn drop_paths(map: &PayloadMap) -> Result<Vec<PathBuf>, String> {
    let text = |value: &Value| match value {
        Value::String(path) if !path.is_empty() => Some(PathBuf::from(path)),
        _ => None,
    };
    if let Some(Value::List(paths)) = map.get("paths").map(|cell| cell.borrow().clone()) {
        return Ok(paths.iter().filter_map(|path| text(&path.borrow())).collect());
    }
    map.get("path")
        .and_then(|path| text(&path.borrow()))
        .map(|path| vec![path])
        .ok_or_else(|| "Drop a sample file, not a folder".to_string())
}

fn optional_f32(map: &PayloadMap, key: &str) -> Option<f32> {
    map_number(map, key).map(|value| value as f32)
}

/// `:key` as a bool when present (`false` and absent differ).
fn optional_bool(map: &PayloadMap, key: &str) -> Option<bool> {
    match map.get(key).map(|cell| cell.borrow().clone()) {
        Some(Value::Bool(value)) => Some(value),
        _ => None,
    }
}

/// `:key` as a string when present (empty string is `Some("")` so callers can
/// distinguish clearing a name from omitting `:name`).
fn optional_string(map: &PayloadMap, key: &str) -> Option<String> {
    match map.get(key).map(|cell| cell.borrow().clone()) {
        Some(Value::String(value)) => Some(value),
        _ => None,
    }
}

fn track_indices(map: &HashMap<String, std::rc::Rc<std::cell::RefCell<Value>>>) -> Result<Vec<usize>, String> {
    if let Some(cell) = map.get("tracks") {
        let Value::List(items) = cell.borrow().clone() else {
            return Err("expected :tracks list".to_string());
        };
        let mut tracks = Vec::with_capacity(items.len());
        for item in items {
            let Value::Number(value) = item.borrow().clone() else {
                return Err("expected track index number in :tracks".to_string());
            };
            if !value.is_finite() || value < 0.0 || value.fract() != 0.0 {
                return Err(format!("invalid track index {value}"));
            }
            tracks.push(value as usize);
        }
        return Ok(tracks);
    }
    optional_track(map)?
        .map(|track| vec![track])
        .ok_or_else(|| "missing :track or :tracks".to_string())
}

fn run_consolidate(
    map: &HashMap<String, std::rc::Rc<std::cell::RefCell<Value>>>,
    app: &mut app::App,
    background: bool,
) -> Result<String, String> {
    if map.contains_key("ids") {
        let ids = clip_ids(map)?;
        if background {
            app.start_audio_consolidate_regions(&ids)?;
            Ok("Consolidating audio…".to_string())
        } else {
            let (_, had_locks) = app.consolidate_audio_regions(&ids)?;
            Ok(if had_locks {
                "Consolidated audio (region FX p-locks cleared)".to_string()
            } else {
                "Consolidated audio".to_string()
            })
        }
    } else {
        let tracks = track_indices(map)?;
        let start = require_number(map, "start")?;
        let end = require_number(map, "end")?;
        if tracks.is_empty() {
            return Err("No audio track selected to consolidate".to_string());
        }
        let mut started = 0usize;
        let mut any_locks = false;
        let mut last_err = None;
        for track in tracks {
            if !app.is_audio_track(track) {
                continue;
            }
            if background {
                match app.start_audio_consolidate_span(track, start, end) {
                    Ok(()) => started += 1,
                    Err(err) => last_err = Some(err),
                }
            } else {
                match app.consolidate_audio_span(track, start, end) {
                    Ok((_, had_locks)) => {
                        started += 1;
                        any_locks |= had_locks;
                    }
                    Err(err) => last_err = Some(err),
                }
            }
        }
        if started == 0 {
            return Err(last_err.unwrap_or_else(|| {
                "No audio regions in the selected range to consolidate".to_string()
            }));
        }
        if background {
            Ok("Consolidating audio…".to_string())
        } else if any_locks {
            Ok("Consolidated audio (region FX p-locks cleared)".to_string())
        } else {
            Ok("Consolidated audio".to_string())
        }
    }
}

fn run(name: &str, payload: &Value, app: &mut app::App) -> Result<String, String> {
    let map = payload_map(payload)?;
    match name {
        "audio-regions-drop" => {
            let track = optional_track(map)?.ok_or_else(|| "missing :track".to_string())?;
            // No beat (a drop on the mixer strip): the arrangement cursor.
            let beat = map_number(map, "beat").unwrap_or(app.arrangement_cursor_beat);
            let paths = drop_paths(map)?;
            let ids = app.audio_regions_drop(track, beat, &paths)?;
            Ok(match ids.len() {
                1 => "Added audio region".to_string(),
                n => format!("Added {n} audio regions"),
            })
        }
        "audio-track-set-input" => {
            let track = require_whole(map, "track")? as usize;
            let device = match map.get("device").map(|cell| cell.borrow().clone()) {
                Some(Value::String(device)) if !device.is_empty() => Some(device),
                _ => None,
            };
            let Some(device) = device else {
                app.set_audio_track_input(track, None)?;
                return Ok(format!("Track {}: no input", track + 1));
            };
            let left = require_whole(map, "left")? as u16;
            let right = match map.get("right").map(|cell| cell.borrow().clone()) {
                None | Some(Value::Nil) => None,
                Some(_) => Some(require_whole(map, "right")? as u16),
            };
            app.set_audio_track_input(track, Some((device.clone(), left, right)))?;
            Ok(format!("Track {} records from {device}", track + 1))
        }
        "audio-track-set-monitor" => {
            let track = require_whole(map, "track")? as usize;
            let mode = match map.get("mode").map(|cell| cell.borrow().clone()) {
                Some(Value::String(mode)) => sequencer::audio_input::MonitorMode::parse(&mode),
                _ => None,
            }
            .ok_or_else(|| "expected :mode \"off\", \"auto\" or \"in\"".to_string())?;
            app.set_audio_track_monitor(track, mode)?;
            Ok(format!("Track {} monitor: {}", track + 1, mode.name()))
        }
        "audio-record-offset" => {
            app.set_audio_record_offset_ms(require_number(map, "ms")? as f32);
            Ok(String::new())
        }
        "audio-region-move" => {
            let id = region_id(map)?;
            let start = require_number(map, "start")?;
            let track = optional_track(map)?;
            if map_bool(map, "copy") {
                app.audio_region_place(id, start, track, Place::Copy)?;
                Ok("Copied audio region".to_string())
            } else {
                app.audio_region_place(id, start, track, Place::Move)?;
                Ok("Moved audio region".to_string())
            }
        }
        "audio-regions-move" => {
            let ids = clip_ids(map)?;
            let track = optional_track(map)?;
            let copy = map_bool(map, "copy");
            app.audio_regions_move(&ids, require_number(map, "delta")?, track, copy)?;
            let verb = if copy { "Copied" } else { "Moved" };
            Ok(format!("{verb} {} audio region(s)", ids.len()))
        }
        "audio-region-resize" => {
            let id = region_id(map)?;
            if map_bool(map, "stretch") {
                app.audio_region_stretch(id, require_number(map, "end")?, map_bool(map, "live"))?;
                Ok("Stretched audio region".to_string())
            } else {
                app.audio_region_resize(id, require_number(map, "start")?, require_number(map, "end")?)?;
                Ok("Resized audio region".to_string())
            }
        }
        "audio-region-slip" => {
            let id = region_id(map)?;
            app.audio_region_slip(id, require_number(map, "delta")?, map_bool(map, "live"))?;
            Ok("Slipped audio region".to_string())
        }
        "audio-region-slip-end" => {
            sequencer::app::edit::finish_active_gesture(app);
            Ok("Slipped audio region".to_string())
        }
        "audio-region-split" => {
            let id = region_id(map)?;
            app.audio_region_split(id, require_number(map, "beat")?)?;
            Ok("Split audio region".to_string())
        }
        "audio-region-duplicate" => {
            app.audio_region_duplicate(region_id(map)?)?;
            Ok("Duplicated audio region".to_string())
        }
        "audio-regions-delete" => {
            let ids = clip_ids(map)?;
            app.audio_regions_delete(&ids)?;
            Ok(match ids.len() {
                1 => "Deleted audio region".to_string(),
                n => format!("Deleted {n} audio regions"),
            })
        }
        "audio-region-set" => {
            let ids = if map.contains_key("ids") {
                clip_ids(map)?
            } else {
                vec![region_id(map)?]
            };
            if let Some(enabled) = optional_bool(map, "loop") {
                for &id in &ids {
                    app.audio_region_set_loop(id, enabled)?;
                }
            }
            let channel_mode = match map.get("channel-mode").map(|cell| cell.borrow().clone()) {
                None | Some(Value::Nil) => None,
                Some(Value::String(name)) | Some(Value::Keyword(name)) => Some(
                    ChannelMode::parse(&name)
                        .ok_or_else(|| format!("unknown :channel-mode {name:?}"))?,
                ),
                Some(_) => return Err("expected :channel-mode string or keyword".to_string()),
            };
            let warp_mode = match map.get("warp-mode").map(|cell| cell.borrow().clone()) {
                None | Some(Value::Nil) => None,
                Some(Value::String(name)) | Some(Value::Keyword(name)) => Some(
                    WarpMode::parse(&name)
                        .ok_or_else(|| format!("unknown :warp-mode {name:?}"))?,
                ),
                Some(_) => return Err("expected :warp-mode string or keyword".to_string()),
            };
            let patch = AudioRegionPatch {
                gain_db: optional_f32(map, "gain"),
                fade_in_seconds: optional_f32(map, "fade-in"),
                fade_out_seconds: optional_f32(map, "fade-out"),
                muted: optional_bool(map, "muted"),
                transpose: optional_f32(map, "pitch"),
                name: optional_string(map, "name"),
                reversed: optional_bool(map, "reversed"),
                polarity_invert: optional_bool(map, "polarity-invert"),
                channel_mode,
                warp_enabled: optional_bool(map, "warp"),
                warp_mode,
                sample_bpm: optional_f32(map, "sample-bpm"),
                warp_scale: optional_f32(map, "warp-scale"),
                warp_preserve: map_number(map, "warp-preserve").map(|v| v.round() as i32),
                warp_fill: map_number(map, "warp-fill").map(|v| v.round() as i32),
                warp_decay: optional_f32(map, "warp-decay"),
                warp_anchor_frame: map_number(map, "warp-anchor-frame")
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(|v| v.round() as u64),
                warp_markers: super::audio_clips::map_warp_markers(map, "warp-marker-frames"),
                source_offset: map_number(map, "start-frame").map(|v| v.max(0.0).round() as u64),
                loop_frames: super::audio_clips::map_pair(map, "loop-frames")
                    .map(|(start, end)| (start.max(0.0).round() as u64, end.max(0.0).round() as u64)),
            };
            if patch != AudioRegionPatch::default() {
                app.audio_regions_update(&ids, patch, map_bool(map, "live"))?;
            }
            Ok("Audio region updated".to_string())
        }
        // The clip editor shows this region (no :id: none).
        "audio-region-edit" => {
            app.set_edited_audio_region(map_number(map, "id").filter(|id| *id >= 0.0).map(|id| ClipId(id as u64)));
            Ok(String::new())
        }
        "audio-region-edit-range" => {
            let (edit, message) = match map_string(map, "op").as_deref() {
                Some("reverse") => (RangeEdit::Reverse, "Reversed selection"),
                Some("silence") => (RangeEdit::Silence, "Silenced selection"),
                Some("fade-in") => (RangeEdit::Fade(FadeDirection::In), "Faded selection in"),
                Some("fade-out") => (RangeEdit::Fade(FadeDirection::Out), "Faded selection out"),
                Some("normalize") => (RangeEdit::Normalize, "Normalized selection"),
                other => return Err(format!("unknown range edit {other:?}")),
            };
            app.audio_region_edit_range(
                region_id(map)?,
                require_number(map, "start")?,
                require_number(map, "end")?,
                edit,
                super::audio_clips::parse_edge_mode(map),
            )?;
            Ok(message.to_string())
        }
        "audio-regions-normalize" => {
            let ids = if map.contains_key("ids") {
                clip_ids(map)?
            } else {
                vec![region_id(map)?]
            };
            let target_db = optional_f32(map, "target-db").unwrap_or(-0.3);
            let count = app.audio_regions_normalize(&ids, target_db)?;
            Ok(match count {
                0 => "Audio region is silent; nothing to normalize".to_string(),
                1 => format!("Normalized audio region to {target_db:.1} dB"),
                n => format!("Normalized {n} audio regions to {target_db:.1} dB"),
            })
        }
        "audio-region-audition" => {
            if map_bool(map, "stop") {
                app.audio_region_audition(ClipId(0), None, true)?;
                return Ok(String::new());
            }
            let id = region_id(map)?;
            let range = match (map_number(map, "start"), map_number(map, "end")) {
                (Some(start), Some(end)) if end > start => Some((start, end)),
                _ => None,
            };
            app.audio_region_audition(id, range, false)?;
            Ok(String::new())
        }
        "audio-consolidate" => run_consolidate(map, app, false),
        "audio-regions-paste" => {
            let ids = clip_ids(map)?;
            let pasted = app.audio_regions_paste(&ids, require_number(map, "beat")?, optional_track(map)?)?;
            Ok(format!("Pasted {} audio region(s)", pasted.len()))
        }
        "audio-region-set-window" => {
            let id = region_id(map)?;
            app.audio_region_set_window(
                id,
                require_number(map, "offset")?,
                require_number(map, "length")?,
                map_bool(map, "live"),
            )?;
            Ok("Audio clip window set".to_string())
        }
        "audio-region-fade" => {
            let id = region_id(map)?;
            let handle = match map.get("handle").map(|cell| cell.borrow().clone()) {
                Some(Value::Keyword(name)) | Some(Value::String(name)) => FadeHandle::parse(&name),
                _ => None,
            }
            .ok_or_else(|| "audio-region-fade needs a :handle".to_string())?;
            app.audio_region_fade(id, handle, require_number(map, "value")?, map_bool(map, "live"))?;
            Ok("Audio fade set".to_string())
        }
        // A released fade handle: the next drag of the same region's fades is
        // its own undo step.
        "audio-region-fade-end" => {
            sequencer::app::edit::finish_active_gesture(app);
            Ok("Audio fade set".to_string())
        }
        "audio-lock-select" => {
            let ids = clip_ids(map)?;
            app.set_audio_lock_selection(optional_track(map)?.map(|track| (track, ids)));
            Ok("Selected regions for locking".to_string())
        }
        _ => Err(format!("unknown audio command {name}")),
    }
}

/// Apply an audio-region command outside the event loop (capture setup):
/// `None` when `name` is not one.
pub(crate) fn apply_audio_track_command(
    name: &str,
    payload: &Value,
    app: &mut app::App,
) -> Option<Result<String, String>> {
    if !COMMANDS.contains(&name) {
        return None;
    }
    let result = run(name, payload, app);
    app.sync_audio_track_playback();
    Some(result)
}

struct ActiveBounceToAudio {
    job: ExportJob,
    spec: BounceToAudioSpec,
    _temp_dir: tempfile::TempDir,
    last_percent: Option<u64>,
}

thread_local! {
    static BOUNCE_AUDIO_JOB: RefCell<Option<ActiveBounceToAudio>> = const { RefCell::new(None) };
    static BOUNCE_AUDIO_LAST_POLL: RefCell<Option<Instant>> = const { RefCell::new(None) };
}

fn start_bounce_to_audio(
    payload: &Value,
    app: &mut app::App,
    editor: &mut Editor,
) -> Result<String, String> {
    if BOUNCE_AUDIO_JOB.with(|slot| slot.borrow().as_ref().is_some_and(|j| j.job.running())) {
        return Err("A bounce to audio is already running".to_string());
    }
    let map = payload_map(payload)?;
    let mute_source = map_bool(map, "mute-source");
    let pre_fx = map_bool(map, "pre-fx");
    let tail_seconds = map_number(map, "tail").unwrap_or(4.0).clamp(0.0, 60.0);
    let selection = match (map_number(map, "start"), map_number(map, "end")) {
        (Some(start), Some(end)) if end > start => Some((start.max(0.0), end)),
        _ => None,
    };
    let start_beat = selection.map(|(s, _)| s).unwrap_or(0.0);
    let spec = if let Some(group_id) = map_number(map, "group-id") {
        app.resolve_bounce_to_audio_group(group_id.round() as u64, start_beat, mute_source)?
    } else if let Some(track) = optional_track(map)? {
        app.resolve_bounce_to_audio_track(track, pre_fx, start_beat, mute_source)?
    } else {
        return Err("bounce-to-audio requires :track or :group-id".to_string());
    };
    pull_named_scratch_buffer_into_project(editor, app);
    let project = app.capture_export_project()?;
    let temp_dir = tempfile::tempdir().map_err(|e| format!("Failed to create bounce tempdir: {e}"))?;
    let destination = temp_dir.path().join("bounce.wav");
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let job = ExportJob::start(
        &executable,
        &project,
        ExportJobSettings {
            destination,
            sample_rate: app.graph.sample_rate.max(1),
            tail_seconds,
            selection,
            target: spec.target,
            audio_store_dir: Some(app.audio_store_dir()),
        },
    )
    .map_err(|e| e.to_string())?;
    let label = spec.name.clone();
    BOUNCE_AUDIO_JOB.with(|slot| {
        *slot.borrow_mut() = Some(ActiveBounceToAudio {
            job,
            spec,
            _temp_dir: temp_dir,
            last_percent: None,
        });
    });
    Ok(format!("Bouncing {label}…"))
}

pub(crate) fn poll_bounce_to_audio(
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    let has_job = BOUNCE_AUDIO_JOB.with(|slot| slot.borrow().is_some());
    if !has_job {
        return;
    }
    let due = BOUNCE_AUDIO_LAST_POLL.with(|last| {
        let mut last = last.borrow_mut();
        if last.is_some_and(|t| t.elapsed() < Duration::from_millis(80)) {
            return false;
        }
        *last = Some(Instant::now());
        true
    });
    if !due {
        return;
    }
    enum Action {
        None,
        Progress(String),
        Finished(ActiveBounceToAudio),
        Failed(String),
    }
    let action = BOUNCE_AUDIO_JOB.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(active) = slot.as_mut() else {
            return Action::None;
        };
        if let Err(error) = active.job.poll() {
            let _ = active.job.cancel();
            *slot = None;
            return Action::Failed(format!("Bounce to audio failed: {error}"));
        }
        if active.job.running() {
            if let WorkerStatus::Rendering { percent } = active.job.status {
                if active.last_percent != Some(percent) {
                    active.last_percent = Some(percent);
                    return Action::Progress(format!("Bouncing {} — {percent}%", active.spec.name));
                }
            }
            return Action::None;
        }
        let finished = slot.take().unwrap();
        match &finished.job.status {
            WorkerStatus::Completed { .. } => Action::Finished(finished),
            WorkerStatus::Cancelled => Action::Failed("Bounce to audio cancelled".to_string()),
            WorkerStatus::Failed { message, .. } => {
                Action::Failed(format!("Bounce to audio failed: {message}"))
            }
            _ => Action::Failed("Bounce to audio stopped unexpectedly".to_string()),
        }
    });
    match action {
        Action::None => {}
        Action::Progress(msg) => {
            editor.show_transient_message(msg);
            editor.mark_needs_redraw();
        }
        Action::Failed(err) => {
            editor.handle_host_event(HostEvent::Error(err));
            editor.mark_needs_redraw();
        }
        Action::Finished(finished) => {
            let result = app
                .commit_bounced_audio_track(&finished.job.destination, &finished.spec)
                .map(|_| Some(format!("Bounced to '{}'", finished.spec.name)));
            *ctx.track_names = app.tracks.clone();
            crate::param_words::set_track_word_names(ctx.track_names);
            ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
            ctx.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
            super::song::song_edit_landed(app, editor, ctx, "bounce-to-audio", result);
        }
    }
}

pub(crate) fn poll_consolidates(
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    if !app.has_pending_audio_consolidates() {
        return;
    }
    let finished = app.poll_audio_consolidates();
    for outcome in finished {
        super::song::song_edit_landed(app, editor, ctx, "audio-consolidate", outcome.map(Some));
    }
}

pub(super) fn handle(
    name: &str,
    payload: Value,
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    if name == "bounce-to-audio" {
        match start_bounce_to_audio(&payload, app, editor) {
            Ok(msg) => editor.show_transient_message(msg),
            Err(error) => editor.handle_host_event(HostEvent::Error(format!("{name} failed: {error}"))),
        }
        return;
    }
    if name == "audio-consolidate" {
        let result = payload_map(&payload).and_then(|map| run_consolidate(map, app, true));
        match result {
            Ok(msg) => editor.show_transient_message(msg),
            Err(error) => editor.handle_host_event(HostEvent::Error(format!("{name} failed: {error}"))),
        }
        return;
    }
    let result = run(name, &payload, app);
    if name == "audio-lock-select" {
        // Mirrors the arrangement's clip selection: no status line, no song
        // edit; the knobs re-read the locks they show.
        match result {
            Ok(_) => {
                ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
            }
            Err(error) => editor.handle_host_event(HostEvent::Error(format!("{name} failed: {error}"))),
        }
        return;
    }
    if name == "audio-record-offset" || name == "audio-region-audition" {
        // A setting or preview, not a song edit: nothing for the status line.
        if let Err(error) = result {
            editor.handle_host_event(HostEvent::Error(format!("{name} failed: {error}")));
        }
        return;
    }
    let result = result.map(Some);
    // Publish at once rather than on the next frame, so playback started
    // right after an edit already hears it.
    app.sync_audio_track_playback();
    super::song::song_edit_landed(app, editor, ctx, name, result);
}
