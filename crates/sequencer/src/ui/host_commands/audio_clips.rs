//! Session audio clips from Lisp (docs/audio-session-clips-spec.md §7).
//!
//! The natives answer at call time from the board in the
//! `AudioSlotRegistry` (clip ids and launch tokens are allocated there, a
//! created clip is indexed there at once) and queue host commands the App
//! applies in order on its next frame, so `(audio-clip-launch t
//! (audio-clip-ensure t s))` works in one expression.
//!
//! - `(audio-clip-create track source :name s :scene n)` -> clip id
//! - `(audio-clip-ensure track source :name s)` -> the track's clip of
//!   `source`, created when it has none
//! - `(audio-clip-set! track clip :start f :loop (start end) :looping b
//!   :sample-bpm b :warp :beats|:repitch|:off :preserve n :fill n :decay f :anchor f :transpose st
//!   :gain-db db :name s :scene n|nil)`
//! - `(audio-clip-delete! track clip)`, `(audio-clips track)` (each
//!   clip's stored settings; an `audio-clip-set!` reads back at once)
//! - `(audio-clip-select! track clip)`: select it (one clip across the
//!   tracks), so the Clip View shows it; clip nil selects none
//! - host command `audio-clip-move {:track :id :to-track :scene n|nil}`:
//!   move a clip to a slot row of a (maybe other) audio track, swapping
//!   with the clip there (a row is only where it shows: scenes play the
//!   clips tied to them; rows past the last scene are slots too)
//! - host commands `audio-clip-duplicate {:track :id}` (into the slot
//!   under it, moving the clips below down one), `audio-clip-copy {:track
//!   :id}` and `audio-clip-paste {:track :scene n|nil}` (replacing the
//!   slot's clip; any audio track)
//! - `(audio-clip-launch track clip :quantize q :start f :loop (start end)
//!   :anchor f :sample-bpm b :legato b :from-beat b)` -> launch token
//! - `(audio-clip-stop track :quantize q)` -> launch token
//! - `(audio-clip-status track)`, `(audio-track-pitch! track semitones)`,
//!   `(audio-clip-preload source)`

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use eseqlisp::host::HostCommand;
use eseqlisp::vm::Value;
use eseqlisp::{Editor, HostEvent, NativeContext, Runtime};
use sequencer::app::{self, audio_clips::ClipLaunchOptions};
use sequencer::instruments::warp_map::{normalize_markers, WarpMarker};
use sequencer::quantized_launch::LaunchQuantize;
use sequencer::sequencer::{AudioClip, AudioClipId, ClipFollowAction, ClipId, EdgeMode, FadeDirection, SequencerState, SliceWarpMode, WarpMode};

use super::{map_number, map_string, map_usize};
use crate::LoopCtx;

pub(super) const COMMANDS: &[&str] = &[
    "audio-clip-create",
    "audio-clip-replace-source",
    "audio-clip-set",
    "audio-clip-delete",
    "audio-clip-launch",
    "audio-clip-preload",
    "audio-clip-select",
    "audio-clip-move",
    "audio-clip-duplicate",
    "audio-clip-copy",
    "audio-clip-paste",
    "audio-clip-copy-slice",
    "audio-clip-extract-selection",
    "audio-clip-reverse-range",
    "audio-clip-silence-range",
    "audio-clip-gain-range",
    "audio-clip-normalize-range",
    "audio-clip-fade-range",
    "audio-clip-duplicate-range",
    "audio-clip-paste-overwrite",
    "audio-clip-edit-bypass",
    "audio-clip-edit-delete",
    "audio-clip-edit-update-warp",
    "audio-clip-undo",
    "audio-clip-redo",
    "audio-clip-stamp-begin",
    "audio-clip-stamp-drop-sample",
    "audio-clip-lift-range",
    "audio-clip-stamp-update",
    "audio-clip-stamp-copy",
    "audio-clip-stamp-commit",
    "audio-clip-stamp-cancel",
    "audio-clip-stamp-to-track",
    "audio-clip-audition-range",
    "audio-clip-bake",
    "audio-clip-to-sampler",
    "group-resample-into-clip",
];

/// The `audio-clip-set!` keys a playing voice hears: an edit with any of
/// them relaunches the clip in place when it plays.
const SOUND_KEYS: &[&str] = &[
    "start", "loop", "looping", "follow", "sample-bpm", "anchor", "warp", "preserve", "fill", "decay", "transpose", "gain-db",
];

type Map = HashMap<String, Rc<RefCell<Value>>>;

fn cell(value: Value) -> Rc<RefCell<Value>> {
    Rc::new(RefCell::new(value))
}

/// `:quantize` names: the transport's labels ("1 bar", "1/4", "off") and
/// `:now`, `:off`, `:sixteenth`, `:eighth`, `:beat`, `:quarter`, `:half`,
/// `:bar`.
pub(crate) fn parse_quantize(name: &str) -> Option<LaunchQuantize> {
    match name.trim().trim_start_matches(':').to_ascii_lowercase().as_str() {
        "now" | "off" | "none" => Some(LaunchQuantize::Off),
        "sixteenth" | "16th" => Some(LaunchQuantize::Sixteenth),
        "eighth" | "8th" => Some(LaunchQuantize::Eighth),
        "beat" | "quarter" => Some(LaunchQuantize::Quarter),
        "half" => Some(LaunchQuantize::Half),
        "bar" => Some(LaunchQuantize::Bar),
        other => LaunchQuantize::from_transport_label(other),
    }
}

pub(super) fn map_pair(map: &Map, key: &str) -> Option<(f64, f64)> {
    value_pair(&map.get(key)?.borrow())
}

/// A two-number list `(a b)`.
fn value_pair(value: &Value) -> Option<(f64, f64)> {
    let Value::List(items) = value else {
        return None;
    };
    let num = |i: usize| match items.get(i).map(|v| v.borrow().clone()) {
        Some(Value::Number(n)) => Some(n),
        _ => None,
    };
    Some((num(0)?, num(1)?))
}

/// `key` as warp markers, `((frame beat) ...)` in source frames and the
/// clip's beats (0 = 1.1.1), normalized; `()` clears them.
pub(super) fn map_warp_markers(map: &Map, key: &str) -> Option<Vec<WarpMarker>> {
    let value = map.get(key)?.borrow().clone();
    let items = match value {
        Value::List(items) => items,
        Value::Nil => Vec::new(),
        _ => return None,
    };
    let mut markers: Vec<WarpMarker> = items
        .iter()
        .filter_map(|item| value_pair(&item.borrow()).map(|(frame, beat)| WarpMarker { frame, beat }))
        .collect();
    normalize_markers(&mut markers);
    Some(markers)
}

fn map_flag(map: &Map, key: &str) -> Option<bool> {
    map.get(key).map(|cell| match &*cell.borrow() {
        Value::Bool(value) => *value,
        Value::Nil => false,
        Value::Number(n) => *n != 0.0,
        _ => true,
    })
}

/// `audio-clip-set!`'s fields on `edit`: the App applies them to its store,
/// the native to the board's index at call time.
fn edit_fields(map: &Map, edit: &mut AudioClip) {
    if let Some(start) = map_number(map, "start") {
        edit.start_frame = start.max(0.0) as u64;
    }
    if let Some((start, end)) = map_pair(map, "loop") {
        edit.loop_start = start.max(0.0) as u64;
        edit.loop_end = end.max(0.0) as u64;
        edit.looping = true;
    }
    if let Some(looping) = map_flag(map, "looping") {
        edit.looping = looping;
    }
    if let Some(follow_val) = map.get("follow").map(|cell| cell.borrow().clone()) {
        match follow_val {
            Value::Nil | Value::Bool(false) => edit.follow = ClipFollowAction::None,
            Value::Number(id) => {
                edit.follow = if id >= 1.0 {
                    ClipFollowAction::Clip(AudioClipId(id as u64))
                } else {
                    ClipFollowAction::None
                };
            }
            Value::Keyword(s) | Value::Symbol(s) | Value::String(s) => {
                match s.trim().trim_start_matches(':').to_ascii_lowercase().as_str() {
                    "none" | "off" | "" => edit.follow = ClipFollowAction::None,
                    "next" => edit.follow = ClipFollowAction::Next,
                    "prev" | "previous" => edit.follow = ClipFollowAction::Previous,
                    "first" => edit.follow = ClipFollowAction::First,
                    "last" => edit.follow = ClipFollowAction::Last,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    let explicit_markers = map_warp_markers(map, "warp-marker-frames");
    let prev_bpm = edit.warp.sample_bpm.filter(|b| b.is_finite() && *b > 0.0);
    match map.get("sample-bpm").map(|cell| cell.borrow().clone()) {
        Some(Value::Number(bpm)) if bpm > 0.0 => {
            let next_bpm = bpm.clamp(20.0, 400.0) as f32;
            edit.warp.sample_bpm = Some(next_bpm);
            // Ableton behaviour (docs/warp-markers-spec.md §3): changing
            // sample BPM without explicit markers rescales every marker's
            // beat around the first marker so ÷2 / ×2 / BPM edits move the
            // audio between markers too.
            if explicit_markers.is_none() && edit.warp.markers.len() >= 2 {
                if let Some(old_bpm) = prev_bpm {
                    let scale = f64::from(next_bpm) / f64::from(old_bpm);
                    if (scale - 1.0).abs() > 1e-9 {
                        let pivot = edit.warp.markers[0].beat;
                        for marker in &mut edit.warp.markers {
                            marker.beat = pivot + (marker.beat - pivot) * scale;
                        }
                        normalize_markers(&mut edit.warp.markers);
                    }
                }
            }
        }
        // nil: back to the project tempo.
        Some(Value::Nil) => edit.warp.sample_bpm = None,
        _ => {}
    }
    if let Some(anchor) = map_number(map, "anchor") {
        edit.warp.anchor_frame = anchor.max(0.0) as u64;
    }
    if let Some(markers) = explicit_markers {
        edit.warp.markers = markers;
    }
    match map_string(map, "warp").as_deref() {
        Some("off") => edit.warp.enabled = false,
        Some("beats") => (edit.warp.enabled, edit.warp.mode) = (true, WarpMode::Beats),
        Some("complex") => (edit.warp.enabled, edit.warp.mode) = (true, WarpMode::Complex),
        Some("complex-pro" | "complex_pro" | "complex pro" | "pro") => {
            (edit.warp.enabled, edit.warp.mode) = (true, WarpMode::ComplexPro)
        }
        Some("repitch" | "re-pitch") => (edit.warp.enabled, edit.warp.mode) = (true, WarpMode::Repitch),
        _ => {}
    }
    // Beats mode's grain (the warp grid: 1/32 … 1 bar, transients), how a
    // segment fills its gap (off, loop, ping-pong) and its transient decay,
    // as an audio region's.
    if let Some(preserve) = map_number(map, "preserve") {
        edit.warp.preserve = (preserve.round() as i32).clamp(0, sequencer::instruments::warp_grid::PRESERVE_TRANSIENTS);
    }
    if let Some(fill) = map_number(map, "fill") {
        edit.warp.fill = (fill.round() as i32).clamp(0, sequencer::instruments::beats_warp::FILL_PINGPONG);
    }
    if let Some(decay) = map_number(map, "decay") {
        edit.warp.decay = decay.clamp(0.0, 1.0) as f32;
    }
    if let Some(transpose) = map_number(map, "transpose") {
        edit.transpose = transpose.clamp(-48.0, 48.0) as f32;
    }
    if let Some(gain) = map_number(map, "gain-db") {
        edit.gain_db = gain.clamp(-96.0, 24.0) as f32;
    }
    if let Some(name) = map_string(map, "name") {
        edit.name = name;
    }
    match map.get("scene").map(|cell| cell.borrow().clone()) {
        Some(Value::Number(index)) => edit.slot = Some(index.max(0.0) as usize),
        Some(Value::Nil) => edit.slot = None,
        _ => {}
    }
}

/// A clip's stored settings as `audio-clips` lists them.
fn clip_value(clip: &AudioClip) -> Value {
    let num = |n: f64| cell(Value::Number(n));
    let mut map = HashMap::new();
    map.insert("id".into(), num(clip.id.0 as f64));
    map.insert("source".into(), cell(Value::String(clip.source.clone())));
    map.insert("name".into(), cell(Value::String(clip.name.clone())));
    map.insert(
        "scene".into(),
        cell(clip.slot.map_or(Value::Nil, |slot| Value::Number(slot as f64))),
    );
    let bpm = clip.warp.sample_bpm.filter(|bpm| bpm.is_finite() && *bpm > 0.0);
    map.insert("sample-bpm".into(), cell(bpm.map_or(Value::Nil, |bpm| Value::Number(f64::from(bpm)))));
    let warp = if clip.warp.enabled { clip.warp.mode.name() } else { "off" };
    map.insert("warp".into(), cell(Value::String(warp.into())));
    map.insert("preserve".into(), num(f64::from(clip.warp.preserve)));
    map.insert("fill".into(), num(f64::from(clip.warp.fill)));
    map.insert("decay".into(), num(f64::from(clip.warp.decay)));
    map.insert("transpose".into(), num(f64::from(clip.transpose)));
    map.insert("gain-db".into(), num(f64::from(clip.gain_db)));
    map.insert("start".into(), num(clip.start_frame as f64));
    map.insert(
        "loop".into(),
        cell(Value::List(vec![num(clip.loop_start as f64), num(clip.loop_end as f64)])),
    );
    map.insert("looping".into(), cell(Value::Bool(clip.looping)));
    let follow_val = match clip.follow {
        ClipFollowAction::None => Value::Nil,
        ClipFollowAction::Next => Value::Keyword("next".into()),
        ClipFollowAction::Previous => Value::Keyword("prev".into()),
        ClipFollowAction::First => Value::Keyword("first".into()),
        ClipFollowAction::Last => Value::Keyword("last".into()),
        ClipFollowAction::Clip(id) => Value::Number(id.0 as f64),
    };
    map.insert("follow".into(), cell(follow_val));
    map.insert("anchor".into(), num(clip.warp.anchor_frame as f64));
    let markers = clip.warp.markers.iter().map(|marker| cell(Value::List(vec![num(marker.frame), num(marker.beat)])));
    map.insert("warp-marker-frames".into(), cell(Value::List(markers.collect())));
    Value::Map(map)
}

pub(super) fn parse_edge_mode(map: &Map) -> EdgeMode {
    match map_string(map, "edge").as_deref() {
        Some("zero-cross" | "zero_cross") => EdgeMode::ZeroCross,
        Some("hard-cut" | "hard_cut" | "hard") => EdgeMode::HardCut,
        _ => EdgeMode::MicroFade,
    }
}

fn apply(
    name: &str,
    map: &Map,
    app: &mut app::App,
    paste_cursor: &mut Option<(AudioClipId, f64)>,
) -> Result<Option<String>, String> {
    // Commands that do not require `:track`.
    match name {
        "audio-clip-undo" => {
            return match app::edit::undo(app) {
                app::history::HistoryReplay::Applied(mv) => Ok(Some(format!("Undid {}", mv.label))),
                app::history::HistoryReplay::Unavailable => Ok(Some("Nothing to undo".into())),
                app::history::HistoryReplay::Failed(err) => Err(format!("{err:?}")),
            };
        }
        "audio-clip-redo" => {
            return match app::edit::redo(app) {
                app::history::HistoryReplay::Applied(mv) => Ok(Some(format!("Redid {}", mv.label))),
                app::history::HistoryReplay::Unavailable => Ok(Some("Nothing to redo".into())),
                app::history::HistoryReplay::Failed(err) => Err(format!("{err:?}")),
            };
        }
        "audio-clip-stamp-update" => {
            app.audio_clip_stamp_apply(app::audio_clips::StampUpdate {
                at_sec: map_number(map, "at"),
                gain_db: map_number(map, "gain-db").map(|v| v as f32),
                pan: map_number(map, "pan").map(|v| v as f32),
                transpose: map_number(map, "transpose").map(|v| v as f32),
                reversed: map_flag(map, "reversed"),
                fade_ms: map_number(map, "fade-ms").map(|v| v as f32),
                trim_start_sec: map_number(map, "trim-start-sec"),
                trim_end_sec: map_number(map, "trim-end-sec"),
                slip_in_sec: map_number(map, "in-sec"),
                length_sec: map_number(map, "length-sec"),
                warp_mode: map_string(map, "warp-mode").and_then(|s| SliceWarpMode::from_name(&s)),
                slice_bpm: map_number(map, "slice-bpm").map(|v| v as f32),
            })?;
            return Ok(None);
        }
        "audio-clip-stamp-copy" => {
            let (dur, label) = app.audio_clip_stamp_copy()?;
            return Ok(Some(format!("Copied edit '{label}' ({dur:.2}s)")));
        }
        "audio-clip-stamp-commit" => {
            *paste_cursor = app.audio_clip_stamp_commit()?;
            return Ok(Some("Committed edit".into()));
        }
        "audio-clip-stamp-cancel" => {
            app.audio_clip_stamp_cancel();
            return Ok(None);
        }
        "group-resample-into-clip" => {
            let group_id = map_number(map, "group-id").ok_or("expected :group-id")? as u64;
            let target_track = map_usize(map, "target-track").ok_or("expected :target-track")?;
            let target_slot = map_usize(map, "scene");
            let cycles = map_usize(map, "cycles").unwrap_or(1).max(1);
            let preroll = map_flag(map, "preroll").unwrap_or(true);
            app.audio_clip_resample_group(group_id, target_track, target_slot, cycles, preroll)?;
            return Ok(Some(format!("Resampling group ({cycles}×)…")));
        }
        _ => {}
    }

    let track = map_usize(map, "track").ok_or("expected a track index")?;
    let clip = map_number(map, "id").map(|id| AudioClipId(id as u64));
    match name {
        "audio-clip-create" => {
            let source = map_string(map, "source").ok_or("expected a source")?;
            let slot = map_usize(map, "scene");
            let name = map_string(map, "name").unwrap_or_default();
            let id = clip.map(|clip| clip.0);
            match app.audio_clip_create(track, &source, &name, slot, id) {
                Ok(created) if map_flag(map, "guess-tempo") == Some(true) => app.audio_clip_guess_tempo(track, created).map(|()| None),
                Ok(_) => Ok(None),
                Err(error) => {
                    if let Some(id) = id {
                        app.state.audio_player_slots().board.remove(id);
                    }
                    Err(error)
                }
            }
        }
        "audio-clip-replace-source" => {
            let clip = clip.ok_or("expected a clip id")?;
            let source = map_string(map, "source").ok_or("expected a source")?;
            app.audio_clip_replace_source(track, clip, &source, &map_string(map, "name").unwrap_or_default()).map(|()| None)
        }
        "audio-clip-set" => {
            let clip = clip.ok_or("expected a clip id")?;
            let sounding = SOUND_KEYS.iter().any(|key| map.contains_key(*key));
            let edited = app.audio_clip_edit(track, clip, |edit| {
                edit_fields(map, edit);
            });
            if edited.is_ok() && sounding {
                app.audio_clip_refresh_playing(track, clip)?;
            }
            edited.map(|()| None)
        }
        // No :id: deselect (clicking an empty slot).
        "audio-clip-select" => match clip {
            Some(clip) => app.audio_clip_select(track, clip).map(|()| None),
            None => {
                app.audio_clip_set_selection(None);
                Ok(None)
            }
        },
        "audio-clip-move" => {
            let clip = clip.ok_or("expected a clip id")?;
            let to = map_usize(map, "to-track").unwrap_or(track);
            app.audio_clip_move(track, clip, to, map_usize(map, "scene")).map(|()| None)
        }
        "audio-clip-duplicate" => app.audio_clip_duplicate(track, clip.ok_or("expected a clip id")?).map(|_| None),
        "audio-clip-copy" => app.audio_clip_copy(track, clip.ok_or("expected a clip id")?).map(|()| None),
        "audio-clip-paste" => app.audio_clip_paste(track, map_usize(map, "scene")).map(|_| None),
        "audio-clip-delete" => app.audio_clip_delete(track, clip.ok_or("expected a clip id")?).map(|()| None),
        "audio-clip-launch" => {
            let quantize = map_string(map, "quantize").and_then(|q| parse_quantize(&q));
            let options = ClipLaunchOptions {
                token: map_number(map, "token").unwrap_or(0.0) as u64,
                quantize,
                legato: map_flag(map, "legato").unwrap_or(false),
                issued_beat: map_number(map, "issued-beat"),
                sync_anchor: None,
                start_frame: map_number(map, "start"),
                loop_window: map_pair(map, "loop"),
                sample_bpm: map_number(map, "sample-bpm"),
                anchor_frame: map_number(map, "anchor"),
            };
            app.audio_clip_launch(track, clip, options).map(|_| None)
        }
        "audio-clip-copy-slice" => {
            let clip = clip.ok_or("expected a clip id")?;
            let start = map_number(map, "start").ok_or("expected :start")?;
            let end = map_number(map, "end").ok_or("expected :end")?;
            let (dur, label) = app.audio_clip_copy_slice(track, clip, start, end)?;
            Ok(Some(format!("Copied slice ({label}, {dur:.2}s)")))
        }
        "audio-clip-extract-selection" => {
            let clip = clip.ok_or("expected a clip id")?;
            let start = map_number(map, "start").ok_or("expected :start")?;
            let end = map_number(map, "end").ok_or("expected :end")?;
            app.audio_clip_extract_selection(track, clip, start, end)?;
            Ok(Some("Extracted selection to next clip slot".into()))
        }
        "audio-clip-reverse-range" => {
            let clip = clip.ok_or("expected a clip id")?;
            let start = map_number(map, "start").ok_or("expected :start")?;
            let end = map_number(map, "end").ok_or("expected :end")?;
            app.audio_clip_reverse_range(track, clip, start, end, parse_edge_mode(map))?;
            Ok(Some("Reversed selection".into()))
        }
        "audio-clip-silence-range" => {
            let clip = clip.ok_or("expected a clip id")?;
            let start = map_number(map, "start").ok_or("expected :start")?;
            let end = map_number(map, "end").ok_or("expected :end")?;
            app.audio_clip_silence_range(track, clip, start, end, parse_edge_mode(map))?;
            Ok(Some("Silenced selection".into()))
        }
        "audio-clip-gain-range" => {
            let clip = clip.ok_or("expected a clip id")?;
            let start = map_number(map, "start").ok_or("expected :start")?;
            let end = map_number(map, "end").ok_or("expected :end")?;
            let gain_db = map_number(map, "gain-db").ok_or("expected :gain-db")? as f32;
            app.audio_clip_gain_range(track, clip, start, end, gain_db)?;
            Ok(Some(format!("Applied {gain_db:+.1} dB to selection")))
        }
        "audio-clip-normalize-range" => {
            let clip = clip.ok_or("expected a clip id")?;
            let start = map_number(map, "start").ok_or("expected :start")?;
            let end = map_number(map, "end").ok_or("expected :end")?;
            let gain_db = app.audio_clip_normalize_range(track, clip, start, end)?;
            Ok(Some(format!("Normalized selection ({gain_db:+.1} dB)")))
        }
        "audio-clip-fade-range" => {
            let clip = clip.ok_or("expected a clip id")?;
            let start = map_number(map, "start").ok_or("expected :start")?;
            let end = map_number(map, "end").ok_or("expected :end")?;
            let direction = match map_string(map, "direction").as_deref() {
                Some("out") => FadeDirection::Out,
                _ => FadeDirection::In,
            };
            app.audio_clip_fade_range(track, clip, start, end, direction)?;
            Ok(Some(if direction == FadeDirection::In { "Applied Fade In".into() } else { "Applied Fade Out".into() }))
        }
        "audio-clip-duplicate-range" => {
            let clip = clip.ok_or("expected a clip id")?;
            let range = match (map_number(map, "start"), map_number(map, "end")) {
                (Some(s), Some(e)) => Some((s, e)),
                _ => None,
            };
            app.audio_clip_duplicate_range(track, clip, range, parse_edge_mode(map))?;
            Ok(Some(if range.is_some() {
                "Duplicated selection".into()
            } else {
                "Duplicated clip (×2)".into()
            }))
        }
        "audio-clip-paste-overwrite" => {
            let clip = clip.ok_or("expected a clip id")?;
            let at = map_number(map, "at").unwrap_or(0.0);
            let end_sec = app.audio_clip_paste_overwrite(track, clip, at)?;
            *paste_cursor = Some((clip, end_sec));
            Ok(Some("Pasted slice (overwrite)".into()))
        }
        "audio-clip-edit-bypass" => {
            let clip = clip.ok_or("expected a clip id")?;
            let edit_id = map_number(map, "edit-id").ok_or("expected :edit-id")? as u64;
            app.audio_clip_toggle_edit_bypass(track, clip, edit_id)?;
            Ok(None)
        }
        "audio-clip-edit-delete" => {
            let clip = clip.ok_or("expected a clip id")?;
            let edit_id = map_number(map, "edit-id").ok_or("expected :edit-id")? as u64;
            app.audio_clip_delete_edit(track, clip, edit_id)?;
            Ok(Some("Deleted clip edit".into()))
        }
        "audio-clip-edit-update-warp" => {
            let clip = clip.ok_or("expected a clip id")?;
            let edit_id = map_number(map, "edit-id").ok_or("expected :edit-id")? as u64;
            let mode = match map_string(map, "warp").as_deref() {
                Some("beats") => Some(WarpMode::Beats),
                Some("complex") => Some(WarpMode::Complex),
                Some("complex-pro" | "complex_pro" | "complex pro" | "pro") => Some(WarpMode::ComplexPro),
                Some("repitch" | "re-pitch") => Some(WarpMode::Repitch),
                _ => None,
            };
            app.audio_clip_update_warp_edit(
                track,
                clip,
                edit_id,
                mode,
                map_number(map, "preserve").map(|v| v.round() as i32),
                map_number(map, "fill").map(|v| v.round() as i32),
                map_number(map, "decay").map(|v| v as f32),
                map_number(map, "sample-bpm").map(|v| v as f32),
            )?;
            Ok(None)
        }
        "audio-clip-stamp-begin" => {
            let clip = clip.ok_or("expected a clip id")?;
            let at = map_number(map, "at").unwrap_or(0.0);
            let edit_id = map_number(map, "edit-id").map(|v| v as u64);
            let overwrite = map_flag(map, "overwrite").unwrap_or(false);
            app.audio_clip_stamp_begin(track, clip, at, edit_id, overwrite)?;
            Ok(None)
        }
        "audio-clip-stamp-drop-sample" => {
            let clip = clip.ok_or("expected a clip id")?;
            let path = map_string(map, "path").ok_or("expected :path")?;
            let label = map_string(map, "name").unwrap_or_default();
            let at = map_number(map, "at").unwrap_or(0.0);
            app.audio_clip_stamp_from_file(track, clip, &path, &label, at)?;
            Ok(None)
        }
        "audio-clip-lift-range" => {
            let clip = clip.ok_or("expected a clip id")?;
            let start = map_number(map, "start").ok_or("expected :start")?;
            let end = map_number(map, "end").ok_or("expected :end")?;
            app.audio_clip_lift_range(track, clip, start, end, parse_edge_mode(map))?;
            Ok(None)
        }
        "audio-clip-bake" => {
            let clip = clip.ok_or("expected a clip id")?;
            let with_fx = map_flag(map, "with-fx").unwrap_or(true);
            let preroll = map_flag(map, "preroll").unwrap_or(true);
            match app.audio_clip_bake(track, clip, with_fx, preroll)? {
                Some(_) => Ok(Some("Resampled dry clip to next slot".into())),
                None => Ok(Some("Resampling clip with FX to next slot…".into())),
            }
        }
        "audio-clip-audition-range" => {
            let clip = clip.ok_or("expected a clip id")?;
            let start = map_number(map, "start").unwrap_or(0.0);
            let end = map_number(map, "end").unwrap_or(0.0);
            let track_id = app.audio_clip_track_id(track).ok_or("not an audio track")?;
            let stored = app
                .audio_clip_store()
                .get(track_id, clip)
                .ok_or("clip not found")?
                .clone();
            let pcm = app
                .audio_clip_effective_pcm(&stored)
                .ok_or("clip audio not loaded")?;
            let sr = pcm.sample_rate.max(1);
            let from = ((start.min(end).max(0.0) * f64::from(sr)).round() as usize).min(pcm.frames());
            let to = ((start.max(end) * f64::from(sr)).round() as usize).min(pcm.frames());
            if to > from {
                sequencer::audio::preview::play_region(Arc::new(pcm.samples.to_vec()), sr, from, to, false);
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// Dry-resample a dragged session audio clip or arrangement audio region (with
/// warp markers, stretch, edits, pitch, and gain baked in) and load the
/// resulting WAV into the requested sampler target.
fn handle_audio_clip_to_sampler(
    map: &Map,
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    let target = map_string(map, "target").unwrap_or_else(|| "load-track".to_string());
    if !matches!(
        target.as_str(),
        "load-track" | "add-track" | "add-rack-slot" | "replace-rack-slot"
    ) {
        editor.handle_host_event(HostEvent::Status(format!(
            "Unsupported sampler drop target: {target}"
        )));
        return;
    }

    let rendered = if let Some(region_id) = map_number(map, "region-id").filter(|id| id.is_finite() && *id >= 0.0) {
        app.audio_region_dry_resample_to_path(ClipId(region_id as u64))
    } else if let (Some(source_track), Some(clip_id)) = (
        map_usize(map, "source-track"),
        map_number(map, "clip-id").filter(|id| id.is_finite() && *id >= 1.0),
    ) {
        app.audio_clip_dry_resample_to_path(source_track, AudioClipId(clip_id as u64))
    } else {
        Err("Missing audio clip or region source".to_string())
    };

    let (path, _title) = match rendered {
        Ok(res) => res,
        Err(err) => {
            editor.handle_host_event(HostEvent::Status(format!(
                "Could not dry-resample audio clip: {err}"
            )));
            return;
        }
    };

    let _ = crate::edit_sessions::refresh_sample_browser_buffer(editor);

    let mut forwarded = HashMap::new();
    forwarded.insert("path".to_string(), cell(Value::String(path.display().to_string())));
    forwarded.insert("preserve-browser-context".to_string(), cell(Value::Bool(false)));
    for key in [
        "track",
        "slot",
        "group-id",
        "pad-note",
        "preserve-track-selection",
        "bank-id",
        "all-banks",
    ] {
        if let Some(value) = map.get(key) {
            forwarded.insert(key.to_string(), cell(value.borrow().clone()));
        }
    }
    let forwarded = Value::Map(forwarded);

    match target.as_str() {
        "load-track" => super::samples::handle("load-sample-into-track", forwarded, app, editor, ctx),
        "add-track" => super::tracks::handle("add-track-sample", forwarded, app, editor, ctx),
        "add-rack-slot" => super::rack::handle("add-rack-sample-slot", forwarded, app, editor, ctx),
        "replace-rack-slot" => super::rack::handle("replace-rack-slot-sample", forwarded, app, editor, ctx),
        _ => {}
    }
}

pub(super) fn handle(name: &str, payload: Value, app: &mut app::App, editor: &mut Editor, ctx: &mut LoopCtx<'_>) {
    let Value::Map(map) = &payload else {
        return;
    };
    if name == "audio-clip-preload" {
        if let Some(source) = map_string(map, "source") {
            app.audio_clip_preload(&source);
        }
        return;
    }
    if name == "audio-clip-to-sampler" {
        handle_audio_clip_to_sampler(map, app, editor, ctx);
        return;
    }
    if name == "audio-clip-stamp-to-track" {
        match app.audio_clip_stamp_to_new_track() {
            Ok(result) => {
                *ctx.track_names = app.tracks.clone();
                *ctx.shared.track_pan_ids.lock().unwrap() =
                    app.graph.track_node_ids.iter().map(|n| n.pan_id).collect();
                crate::sync_after_instrument_track_apply(
                    app,
                    editor,
                    ctx.shared,
                    result.new_track,
                    ctx.track_names,
                );
                let _ = crate::edit_sessions::refresh_sample_browser_buffer(editor);
                editor.handle_host_event(HostEvent::Status(format!(
                    "Sent '{}' to track {}: {}",
                    result.track_name,
                    result.new_track + 1,
                    app.tracks[result.new_track]
                )));
            }
            Err(err) => {
                editor.handle_host_event(HostEvent::Status(format!("Send to track failed: {err}")));
            }
        }
        return;
    }
    let mut paste_cursor = None;
    match apply(name, map, app, &mut paste_cursor) {
        Ok(msg) => {
            if let Some((clip_id, end_sec)) = paste_cursor {
                let _ = editor.runtime_mut().invoke_global(
                    "eseq.audio-clip/set-paste-cursor!",
                    vec![Value::Number(clip_id.0 as f64), Value::Number(end_sec)],
                );
            }
            if let Some(msg) = msg {
                editor.handle_host_event(HostEvent::Status(msg));
            }
            if matches!(
                name,
                "audio-clip-stamp-commit"
                    | "audio-clip-extract-selection"
                    | "audio-clip-paste-overwrite"
                    | "audio-clip-bake"
            ) {
                let _ = crate::edit_sessions::refresh_sample_browser_buffer(editor);
            }
            // Entering Wet-Stamp mode (including via a sample dragged from the
            // browser sidebar) activates the Clip View tile and focuses the
            // waveform so Enter, Esc, arrows, Cmd+C, and Cmd+Shift+V work
            // immediately without an extra click.
            if matches!(
                name,
                "audio-clip-stamp-drop-sample" | "audio-clip-stamp-begin" | "audio-clip-lift-range"
            ) {
                if editor.switch_active_tile_to_buffer_named("*piano-roll*") {
                    let _ = editor.focus_widget_by_stable_key(
                        "eseq.audio-clip/audio-clip-waveform",
                        Some("waveform"),
                    );
                }
            }
            if matches!(
                name,
                "audio-clip-select"
                    | "audio-clip-duplicate"
                    | "audio-clip-paste"
                    | "audio-clip-move"
                    | "audio-clip-delete"
            ) {
                let mut guard = ctx.shared.active_delete_target.lock().unwrap();
                let next = app.audio_clip_selection().and_then(|(track_id, clip_id)| {
                    let idx = app.track_registry.index_of(track_id)?;
                    Some(crate::ActiveDeleteTarget::TrackPattern {
                        track: idx,
                        pattern_id: sequencer::sequencer::PatternId(clip_id.0),
                    })
                });
                let should_write = match (&*guard, &next) {
                    (_, Some(_)) => true,
                    (Some(crate::ActiveDeleteTarget::TrackPattern { track: t, .. }), None) => {
                        app.is_audio_track(*t)
                    }
                    _ => false,
                };
                if should_write && *guard != next {
                    *guard = next;
                    ctx.shared
                        .active_delete_target_version
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
            if name == "audio-clip-copy" {
                if let (Some(track), Some(clip_id)) = (
                    map_usize(map, "track"),
                    map_number(map, "id").map(|id| AudioClipId(id as u64)),
                ) {
                    match app.session_audio_clip_to_clipboard(track, clip_id) {
                        Ok(copied) => {
                            *ctx.shared.arrangement_clipboard.lock().unwrap() = Some(copied);
                            editor.handle_host_event(HostEvent::Status("Copied audio clip".to_string()));
                        }
                        Err(_) => {
                            editor.handle_host_event(HostEvent::Status("Copied audio clip".to_string()));
                        }
                    }
                }
            }
        }
        Err(error) => editor.handle_host_event(HostEvent::Status(format!("{name}: {error}"))),
    }
    // Publish now, so a launch or edit swap lands before the next audio block.
    app.sync_audio_clips();
}

fn map_pattern_id(map: &Map) -> Option<u64> {
    map_number(map, "pattern-id").or_else(|| map_number(map, "pattern_id")).filter(|id| *id >= 1.0).map(|id| id as u64)
}

/// The mixer's cell commands on an audio track address its session clips
/// (spec §9): `set-scene-cell` / `launch-track-pattern` launch the clip
/// and tie the current scene to it, `clear-scene-cell :stop` stops the
/// track and unties the current scene, `delete-track-pattern` deletes the
/// clip. A scene launch (`switch-pattern`) launches each audio track's
/// clip tied to that scene (or stops a track with none) and returns false:
/// the note tracks still launch. Ties are left alone while an arrangement
/// pass records. True when the command was an
/// audio track's and is done. `payload` has its ids resolved.
pub(crate) fn route_scene_command(name: &str, payload: &Value, app: &mut app::App, editor: &mut Editor) -> bool {
    let Value::Map(map) = payload else {
        return false;
    };
    let playing = app.state.is_playing();
    let quantize = || {
        let quantize = map_string(map, "quantize").and_then(|q| parse_quantize(&q)).unwrap_or(LaunchQuantize::Off);
        Some(if playing { quantize } else { LaunchQuantize::Off })
    };
    let options = || ClipLaunchOptions { quantize: quantize(), ..ClipLaunchOptions::default() };
    if name == "switch-pattern" {
        let Some(scene) = map_usize(map, "idx").filter(|scene| *scene < app.state.scene_count()) else {
            return false;
        };
        if app.manual_launch_rejection().is_some() {
            return false;
        }
        let Some(scene_id) = app.state.with_project_scenes(|scenes| scenes.scene_id(scene)) else {
            return false;
        };
        for error in app.audio_clips_launch_scene(scene_id, options) {
            editor.handle_host_event(HostEvent::Status(format!("audio clip: {error}")));
        }
        app.sync_audio_clips();
        return false;
    }
    let Some(track) = map_usize(map, "track").filter(|track| app.is_audio_track(*track)) else {
        return false;
    };
    let result = match name {
        // A clip launched (or the track stopped) by hand is what the current
        // scene plays on this track from now on; a clip's row has no part.
        "set-scene-cell" | "launch-track-pattern" => match map_pattern_id(map) {
            Some(clip) => {
                let clip = AudioClipId(clip);
                app.audio_clip_launch(track, Some(clip), options())
                    .and_then(|_| app.audio_clip_tie_to_current_scene(track, Some(clip)))
            }
            None => Err("missing clip id".to_string()),
        },
        "clear-scene-cell" if map_flag(map, "stop").unwrap_or(false) => app
            .audio_clip_launch(track, None, options())
            .and_then(|_| app.audio_clip_tie_to_current_scene(track, None)),
        // Clearing scene N's cell: scene N plays nothing on the track.
        "clear-scene-cell" => match map_usize(map, "scene") {
            Some(scene) => {
                let scene = app
                    .state
                    .with_project_scenes(|scenes| scenes.scene_id(scene));
                if let (Some(stable), Some(scene)) = (app.audio_clip_track_id(track), scene) {
                    app.audio_clip_tie(stable, scene, None);
                }
                Ok(())
            }
            None => Ok(()),
        },
        "delete-track-pattern" => match map_pattern_id(map) {
            Some(clip) => app.audio_clip_delete(track, AudioClipId(clip)),
            None => Err("missing clip id".to_string()),
        },
        _ => return false,
    };
    if let Err(error) = result {
        editor.handle_host_event(HostEvent::Error(format!("{name}: {error}")));
    }
    app.sync_audio_clips();
    true
}

/// Headless capture: apply a clip command (`None`: not one) and wait for
/// the decodes it started, so the frame draws the clip's waveform.
pub(crate) fn apply_capture_command(name: &str, payload: &Value, app: &mut app::App) -> Option<Result<(), String>> {
    if !COMMANDS.contains(&name) {
        return None;
    }
    let Value::Map(map) = payload else {
        return Some(Err("expected a map".into()));
    };
    let result = if name == "audio-clip-preload" {
        map_string(map, "source").map(|source| app.audio_clip_preload(&source)).ok_or_else(|| "expected a source".into())
    } else {
        let mut paste_cursor = None;
        apply(name, map, app, &mut paste_cursor).map(|_| ())
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    app.sync_audio_clips();
    // ...and for their analyses, so the frame draws the transients too.
    while (loading() || app.audio_clip_analyses_pending()) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        app.sync_audio_clips();
    }
    Some(result)
}

/// Land clip decodes and publish; report load failures. Every frame.
pub(crate) fn poll(app: &mut app::App, editor: &mut Editor) {
    app.sync_audio_clips();
    for error in app.take_audio_clip_errors() {
        editor.handle_host_event(HostEvent::Status(format!("audio clip: {error}")));
    }
    let notices = app.take_audio_clip_bake_notices();
    let had_notices = !notices.is_empty();
    for notice in notices {
        editor.handle_host_event(HostEvent::Status(notice));
    }
    if had_notices {
        let _ = crate::edit_sessions::refresh_sample_browser_buffer(editor);
    }
}

/// Whether a clip source is decoding (the UI keeps drawing frames).
pub(crate) fn loading() -> bool {
    sequencer::app::audio_clips::decoding()
}

fn keyword_args(args: &[Value]) -> Map {
    let mut out = HashMap::new();
    let mut i = 0;
    while i + 1 < args.len() {
        if let Value::Keyword(key) | Value::Symbol(key) = &args[i] {
            out.insert(key.trim_start_matches(':').to_string(), cell(args[i + 1].clone()));
        }
        i += 2;
    }
    out
}

fn arg_track(name: &str, args: &[Value]) -> Result<usize, String> {
    match args.first() {
        Some(Value::Number(track)) if *track >= 0.0 => Ok(*track as usize),
        _ => Err(format!("{name}: expected a track index")),
    }
}

fn arg_string(name: &str, args: &[Value], index: usize, what: &str) -> Result<String, String> {
    match args.get(index) {
        Some(Value::String(s) | Value::Symbol(s)) if !s.trim().is_empty() => Ok(s.trim().to_string()),
        _ => Err(format!("{name}: expected {what}")),
    }
}

fn arg_clip(name: &str, args: &[Value]) -> Result<u64, String> {
    match args.get(1) {
        Some(Value::Number(id)) if *id >= 1.0 => Ok(*id as u64),
        _ => Err(format!("{name}: expected a clip id")),
    }
}

fn enqueue(ctx: &mut NativeContext, name: &str, payload: Map) {
    ctx.enqueue_command(HostCommand::Custom { name: name.to_string(), payload: Value::Map(payload) });
}

/// Queue a launch (`clip` 0: a stop) and return its token.
fn launch(
    state: &SequencerState,
    ctx: &mut NativeContext,
    track: usize,
    clip: u64,
    mut kw: Map,
) -> Result<Value, String> {
    let quantize = match map_string(&kw, "quantize") {
        Some(q) => Some(parse_quantize(&q).ok_or_else(|| format!("audio-clip-launch: unknown :quantize {q}"))?),
        None => None,
    };
    let board = &state.audio_player_slots().board;
    let token = board.next_token();
    board.note_requested(track, token);
    if state.is_playing() {
        let issued = map_number(&kw, "from-beat")
            .or_else(|| state.record_frontier_beats_at_instant(std::time::Instant::now()))
            .unwrap_or(0.0)
            .max(0.0);
        if map_flag(&kw, "in-phase").unwrap_or(false) {
            let grid = match quantize.unwrap_or(LaunchQuantize::Bar) {
                LaunchQuantize::Off => None,
                LaunchQuantize::Sixteenth => Some(0.25),
                LaunchQuantize::Eighth => Some(0.5),
                LaunchQuantize::Quarter => Some(1.0),
                LaunchQuantize::Half => Some(2.0),
                LaunchQuantize::Bar => Some(sequencer::quantized_launch::QUARTER_NOTES_PER_BAR),
            };
            let phase_beat = grid.map_or(issued, |g| (issued / g).floor() * g);
            kw.insert("issued-beat".into(), cell(Value::Number(phase_beat)));
            // Fire at once anchored to `phase_beat` (including bar 1, where
            // `phase_beat == 0.0` would otherwise wait for bar 2).
            kw.insert("quantize".into(), cell(Value::String("off".into())));
        } else {
            kw.insert("issued-beat".into(), cell(Value::Number(issued)));
        }
    }
    kw.insert("track".into(), cell(Value::Number(track as f64)));
    kw.insert("token".into(), cell(Value::Number(token as f64)));
    if clip != 0 {
        kw.insert("id".into(), cell(Value::Number(clip as f64)));
    }
    enqueue(ctx, "audio-clip-launch", kw);
    Ok(Value::Number(token as f64))
}

/// Queue the creation of a clip of `source` on `track`, indexed at once.
fn create(
    state: &SequencerState,
    ctx: &mut NativeContext,
    track: usize,
    source: String,
    mut kw: Map,
) -> u64 {
    let board = &state.audio_player_slots().board;
    let id = board.next_clip_id();
    let name = map_string(&kw, "name").unwrap_or_default();
    let slot = map_usize(&kw, "scene");
    board.add_pending(track, id, &source, &name, slot);
    kw.insert("track".into(), cell(Value::Number(track as f64)));
    kw.insert("id".into(), cell(Value::Number(id as f64)));
    kw.insert("source".into(), cell(Value::String(source)));
    enqueue(ctx, "audio-clip-create", kw);
    id
}

fn status_map(state: &SequencerState, track: usize) -> Value {
    let status = state.audio_player_slots().board.status(track);
    let mut map = HashMap::new();
    let num = |n: f64| cell(Value::Number(n));
    let clip_or_nil = |id: u64| if id == 0 { cell(Value::Nil) } else { num(id as f64) };
    map.insert("clip".into(), clip_or_nil(status.playing_clip));
    map.insert("armed-clip".into(), clip_or_nil(status.armed_clip));
    map.insert("requested".into(), num(status.requested as f64));
    map.insert("applied".into(), num(status.applied as f64));
    map.insert("armed".into(), num(status.armed as f64));
    map.insert("pending".into(), cell(Value::Bool(status.pending())));
    map.insert("loading".into(), cell(Value::Bool(status.loading)));
    map.insert("applied-beat".into(), num(status.boundary_beat));
    map.insert("anchor-beat".into(), num(status.anchor_beat));
    map.insert("position".into(), num(status.position_frame));
    map.insert("sample-rate".into(), num(f64::from(status.source_rate)));
    Value::Map(map)
}

pub(crate) fn register_natives(runtime: &mut Runtime, state: Arc<SequencerState>) {
    let s = Arc::clone(&state);
    runtime.register_native_with_docs(
        "audio-clip-create",
        "(audio-clip-create track source :name s :scene n :guess-tempo b)",
        "Add a session clip of `source` (a sample hash, `samples/<hash>.wav` \
         or a path) to audio track `track`, looping and Beats-warped; \
         :scene puts it in that slot row (where it shows: no scene plays it \
         until launched in one); :guess-tempo true gives it the \
         tempo analysis guesses once it lands (unless one is set first). \
         Returns its id.",
        move |args, ctx| {
            let track = arg_track("audio-clip-create", &args)?;
            let source = arg_string("audio-clip-create", &args, 1, "a source")?;
            Ok(Value::Number(create(&s, ctx, track, source, keyword_args(&args[2..])) as f64))
        },
    );
    let s = Arc::clone(&state);
    runtime.register_native_with_docs(
        "audio-clip-ensure",
        "(audio-clip-ensure track source :name s)",
        "The id of audio track `track`'s clip of `source`, creating one \
         when it has none.",
        move |args, ctx| {
            let track = arg_track("audio-clip-ensure", &args)?;
            let source = arg_string("audio-clip-ensure", &args, 1, "a source")?;
            if let Some(id) = s.audio_player_slots().board.find(track, &source) {
                return Ok(Value::Number(id as f64));
            }
            Ok(Value::Number(create(&s, ctx, track, source, keyword_args(&args[2..])) as f64))
        },
    );
    let s = Arc::clone(&state);
    runtime.register_native_with_docs(
        "audio-clip-set!",
        "(audio-clip-set! track clip :start f :loop (start end) :looping b :follow clip-id|:next|:prev|:first|:last|:none :sample-bpm b|nil :warp :beats|:repitch|:off :anchor f :warp-marker-frames ((f beat) ...) :transpose st :gain-db db :name s :scene n)",
        "Edit an audio clip. Frames are source frames. A launch waiting for \
         its boundary keeps what it resolved; the clip a track plays (or, \
         stopped, the one Play will start) takes the edit at once, keeping \
         its launch's overrides. :follow specifies what clip plays next when a \
         non-looping clip reaches its end (ignored while :looping is true). \
         :warp-marker-frames pins source frames to the \
         clip's beats (0 = 1.1.1); two or more warp the audio between them \
         (docs/warp-markers-spec.md), and a playing clip follows at once.",
        move |args, ctx| {
            let track = arg_track("audio-clip-set!", &args)?;
            let clip = arg_clip("audio-clip-set!", &args)?;
            let mut kw = keyword_args(&args[2..]);
            // `audio-clips` reads the edit back at once.
            s.audio_player_slots().board.edit(clip, |edit| edit_fields(&kw, edit));
            kw.insert("track".into(), cell(Value::Number(track as f64)));
            kw.insert("id".into(), cell(Value::Number(clip as f64)));
            enqueue(ctx, "audio-clip-set", kw);
            Ok(Value::Bool(true))
        },
    );
    runtime.register_native_with_docs(
        "audio-clip-select!",
        "(audio-clip-select! track clip|nil)",
        "Select `clip` of audio track `track`, the one clip selected across \
         the tracks: the Clip View (the lower panel's audio clip editor) \
         shows it, without launching it. Launching a clip selects it too. \
         `clip` nil selects no clip, whichever track's was selected.",
        move |args, ctx| {
            let track = arg_track("audio-clip-select!", &args)?;
            let mut kw = HashMap::new();
            kw.insert("track".into(), cell(Value::Number(track as f64)));
            if !matches!(args.get(1), Some(Value::Nil)) {
                let clip = arg_clip("audio-clip-select!", &args)?;
                kw.insert("id".into(), cell(Value::Number(clip as f64)));
            }
            enqueue(ctx, "audio-clip-select", kw);
            Ok(Value::Bool(true))
        },
    );
    let s = Arc::clone(&state);
    runtime.register_native_with_docs(
        "audio-clip-delete!",
        "(audio-clip-delete! track clip)",
        "Delete an audio clip (stopping it if it plays).",
        move |args, ctx| {
            let track = arg_track("audio-clip-delete!", &args)?;
            let clip = arg_clip("audio-clip-delete!", &args)?;
            s.audio_player_slots().board.remove(clip);
            let mut kw = HashMap::new();
            kw.insert("track".into(), cell(Value::Number(track as f64)));
            kw.insert("id".into(), cell(Value::Number(clip as f64)));
            enqueue(ctx, "audio-clip-delete", kw);
            Ok(Value::Bool(true))
        },
    );
    let s = Arc::clone(&state);
    runtime.register_native_with_docs(
        "audio-clips",
        "(audio-clips track)",
        "Audio track `track`'s clips: a list of {:id :source :name :scene \
         :sample-bpm (nil: the project tempo) :warp (\"beats\" \"complex\" \
         \"repitch\" \"off\") :transpose :gain-db :start :loop (start end) \
         :looping :anchor :frames :sample-rate} (frames are source frames; \
         a :loop end of 0 is the source's end). :frames and :sample-rate are \
         the source's length and rate, nil until it is decoded \
         (audio-clip-preload). An `audio-clip-set!` reads back at once.",
        move |args, _ctx| {
            let track = arg_track("audio-clips", &args)?;
            let clips = s
                .audio_player_slots()
                .board
                .clips(track)
                .into_iter()
                .map(|entry| {
                    let mut value = clip_value(&entry.clip);
                    if let Value::Map(map) = &mut value {
                        let info = s.audio_player_slots().board.source_info(&entry.source);
                        let number = |n: Option<f64>| cell(n.map_or(Value::Nil, Value::Number));
                        map.insert("frames".into(), number(info.map(|(_, frames)| frames as f64)));
                        map.insert("sample-rate".into(), number(info.map(|(rate, _)| f64::from(rate))));
                    }
                    cell(value)
                })
                .collect();
            Ok(Value::List(clips))
        },
    );
    let s = Arc::clone(&state);
    runtime.register_native_with_docs(
        "audio-clip-launch",
        "(audio-clip-launch track clip :quantize :bar|:half|:beat|:eighth|:sixteenth|:now :start f :loop (start end) :anchor f :sample-bpm b :legato b :from-beat b :in-phase b)",
        "Play `clip` on audio track `track` from its next quantize boundary \
         (default :bar), replacing what it plays with a short crossfade. \
         :start, :loop, :anchor (the beat grid's downbeat frame) and \
         :sample-bpm override the clip for this launch; \
         :legato keeps the outgoing clip's position; :in-phase (with :bar) \
         plays at once, where the clip would be had it launched on the \
         last bar. Launches made together \
         start together even if one source is still decoding: it joins \
         where it would have been. Stopped, the launch waits for Play, \
         which starts it from the top. Returns the launch token; see \
         audio-clip-status.",
        move |args, ctx| {
            let track = arg_track("audio-clip-launch", &args)?;
            let clip = arg_clip("audio-clip-launch", &args)?;
            launch(&s, ctx, track, clip, keyword_args(&args[2..]))
        },
    );
    let s = Arc::clone(&state);
    runtime.register_native_with_docs(
        "audio-clip-stop",
        "(audio-clip-stop track :quantize q)",
        "Stop audio track `track`'s clip at the quantize boundary. Returns \
         the launch token.",
        move |args, ctx| {
            let track = arg_track("audio-clip-stop", &args)?;
            launch(&s, ctx, track, 0, keyword_args(&args[1..]))
        },
    );
    let s = Arc::clone(&state);
    runtime.register_native_with_docs(
        "audio-clip-status",
        "(audio-clip-status track)",
        "What audio track `track`'s clips are doing: {:clip id-or-nil \
         :armed-clip :requested :applied :armed :pending :loading \
         :applied-beat :anchor-beat :position :sample-rate}. :position is \
         the playing clip's source frame; :pending is true from a launch \
         until it sounds.",
        move |args, _ctx| {
            let track = arg_track("audio-clip-status", &args)?;
            Ok(status_map(&s, track))
        },
    );
    let s = Arc::clone(&state);
    runtime.register_native_with_docs(
        "audio-track-pitch!",
        "(audio-track-pitch! track semitones)",
        "Transpose audio track `track`'s session clips live, independent of \
         tempo in Beats warp.",
        move |args, _ctx| {
            let track = arg_track("audio-track-pitch!", &args)?;
            let Some(Value::Number(semitones)) = args.get(1) else {
                return Err("audio-track-pitch!: expected semitones".into());
            };
            s.audio_player_slots().board.set_pitch(track, semitones.clamp(-48.0, 48.0) as f32);
            Ok(Value::Bool(true))
        },
    );
    let s = Arc::clone(&state);
    runtime.register_native_with_docs(
        "audio-clip-clock-beat",
        "(audio-clip-clock-beat)",
        "The transport's current rendered beat while playing (else nil), for \
         passing one shared :from-beat to several simultaneous \
         audio-clip-launch calls so they never straddle a quantize boundary.",
        move |_args, _ctx| {
            if !s.is_playing() {
                return Ok(Value::Nil);
            }
            let beat = s
                .record_frontier_beats_at_instant(std::time::Instant::now())
                .unwrap_or(0.0)
                .max(0.0);
            Ok(Value::Number(beat))
        },
    );
    runtime.register_native_with_docs(
        "audio-clip-preload",
        "(audio-clip-preload source)",
        "Decode `source` in the background so launching a clip of it is \
         instant.",
        move |args, ctx| {
            let source = arg_string("audio-clip-preload", &args, 0, "a source")?;
            let mut kw = HashMap::new();
            kw.insert("source".into(), cell(Value::String(source)));
            enqueue(ctx, "audio-clip-preload", kw);
            Ok(Value::Bool(true))
        },
    );
    let s = Arc::clone(&state);
    runtime.register_native_with_docs(
        "audio-clip-audition-slice",
        "(audio-clip-audition-slice track clip :offset frames :len frames :dur-sec secs :rate ratio :pitch st :gain g :fade ms)",
        "Immediately audition a slice of `clip` on audio track `track` \
         (plays on the next audio block even while transport is stopped).",
        move |args, ctx| {
            let track = arg_track("audio-clip-audition-slice", &args)?;
            let clip_id = arg_clip("audio-clip-audition-slice", &args)?;
            let kw = keyword_args(&args[2..]);
            let offset = map_number(&kw, "offset").unwrap_or(0.0).max(0.0);
            let frames = map_number(&kw, "len").filter(|v| *v > 0.0).unwrap_or(0.0);
            let max_seconds = map_number(&kw, "dur-sec").filter(|v| *v > 0.0).unwrap_or(0.0) as f32;
            let raw_rate = map_number(&kw, "rate").filter(|v| *v != 0.0).unwrap_or(1.0);
            let pitch = map_number(&kw, "pitch").unwrap_or(0.0);
            let gain = map_number(&kw, "gain").unwrap_or(1.0).max(0.0) as f32;
            let fade_s = map_number(&kw, "fade")
                .map(|ms| (ms.max(0.0) / 1000.0) as f32)
                .unwrap_or(sequencer::audio_track::slices::DEFAULT_SLICE_FADE_SECONDS);
            let slots = s.audio_player_slots();
            let resolved = slots.board.with_clip(track, clip_id, |clip| {
                let start_frame = clip.start_frame as f64 + offset;
                let end = clip.loop_end as f64;
                let slice = sequencer::audio_track::SliceStart {
                    sample_time: 0,
                    clip: clip_id,
                    start_frame,
                    frames,
                    limit_frame: end,
                    max_host_frames: 0,
                    max_seconds,
                    audition: true,
                    rate: (raw_rate * 2f64.powf(pitch / 12.0)) as f32 * 2f32.powf(clip.transpose / 12.0),
                    gain: gain * 10f32.powf(clip.gain_db / 20.0),
                    fade_in_seconds: fade_s,
                    fade_out_seconds: fade_s,
                    source_slot: 0,
                    cut: false,
                };
                (slice, clip.source.clone())
            });
            let Some((slice, source)) = resolved else {
                return Ok(Value::Bool(false));
            };
            if slots.board.source_info(&source).is_none() {
                let mut preload = HashMap::new();
                preload.insert("source".into(), cell(Value::String(source)));
                enqueue(ctx, "audio-clip-preload", preload);
            }
            Ok(Value::Bool(slots.push_slice(track, slice)))
        },
    );
    let s = Arc::clone(&state);
    runtime.register_native_with_docs(
        "audio-clip-onsets",
        "(audio-clip-onsets track clip)",
        "Detected onset positions of `clip` on audio track `track`, as a list \
         of source frames relative to the clip's start (empty until analysed).",
        move |args, _ctx| {
            let track = arg_track("audio-clip-onsets", &args)?;
            let clip_id = arg_clip("audio-clip-onsets", &args)?;
            let board = &s.audio_player_slots().board;
            let clip_meta = board.with_clip(track, clip_id, |clip| {
                (clip.source.clone(), clip.start_frame, clip.loop_end)
            });
            let Some((source, start, end)) = clip_meta else {
                return Ok(Value::List(Vec::new()));
            };
            let Some(onsets) = board.source_onsets(&source) else {
                return Ok(Value::List(Vec::new()));
            };
            let items = onsets
                .iter()
                .map(|&f| u64::from(f))
                .filter(|&f| f > start && (end == 0 || f < end))
                .map(|f| cell(Value::Number((f - start) as f64)))
                .collect();
            Ok(Value::List(items))
        },
    );
}
