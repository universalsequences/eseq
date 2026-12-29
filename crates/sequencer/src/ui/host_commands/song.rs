//! Host commands wrapping the song-mode editing primitives
//! (docs/song-mode-spec.md 5.6/12). Each command routes to one `App` method
//! in `sequencer::app::song_edit`, which validates, applies atomically, and
//! commits exactly one undo entry; success and failure surface on the status
//! line.

use crate::*;

use sequencer::sequencer::{
    ClipId, LaneSource, PatternId, ProjectSongTrackOverride, TakeId, TrackId,
};
use sequencer::app::song_edit::SongRowSpec;

pub(super) const COMMANDS: &[&str] = &[
    // Arrangement editing primitives (lane spec 8). Scene-lane ops address
    // scene changes by beat; clip ops address a clip by id, or by the
    // (track, beat) a timeline gesture drew on.
    "arrangement-scene-insert",
    "arrangement-scene-patterns-place",
    "arrangement-scene-move",
    "arrangement-scene-set",
    "arrangement-scene-remove",
    "arrangement-clip-create",
    "arrangement-pattern-place",
    "arrangement-empty-take-create",
    "arrangement-rack-member-bind",
    "arrangement-rack-clip-place",
    "arrangement-rack-clip-move",
    "arrangement-rack-clip-resize",
    "arrangement-rack-clip-split",
    "arrangement-rack-clip-set",
    "arrangement-rack-clip-delete",
    "arrangement-rack-clip-duplicate",
    "arrangement-clip-delete",
    "arrangement-clip-move",
    "arrangement-clip-resize",
    "arrangement-clip-split",
    // Recorded scene pushes (eseq-vum0): `:ids` / `:clip-id :start-beat`.
    "arrangement-push-delete",
    "arrangement-push-move",
    "arrangement-push-resize",
    "arrangement-push-clear",
    "arrangement-push-edit",
    // The automation lane (docs/arrangement-automation-spec.md §6).
    "automation-show",
    "automation-restore",
    "automation-release",
    "automation-pick",
    "automation-edit",
    "song-set-end",
    "song-set-loop",
    "song-set-loop-range",
    "song-toggle-loop",
    "song-update-session-loop-length",
    // Row path: the declarative/capture commit surface only (lane spec 9 —
    // capture still stages rows).
    "song-replace",
    "song-clear",
    // Declarative authoring: `def-song` lowers to the arrangement (lane
    // spec 8), not to the row primitives.
    "arrangement-replace",
    "arrangement-clear",
    // Take lifecycle (takes spec 6.4) + the Phase C region→take harness.
    "song-take-delete",
    "song-region-to-take",
    // Transport authority (docs/song-mode-spec.md 12/13): routed through the
    // state machine in app/song_transport.rs.
    "song-transport-toggle-play",
    "song-transport-set-playing",
    "song-transport-play",
    "song-capture-arm",
    "song-capture-cancel",
    "song-back-to-song",
    "song-back-to-song-track",
    "song-toggle-record",
    "song-status",
    // The arrangement edit cursor mirror (region spec 5.3). The clip binding
    // and the region selection are the arrangement kinds' setters (`set-song`
    // :bound-clip, `set-song-region`; host_commands/arrangement.rs).
    "song-set-arr-cursor",
    // Region copy/paste/delete (region spec 5.2). Copy and paste need the
    // clipboard handle, so all three are applied in `handle` below where the
    // loop context is in scope, not in `run`/`run_transport`.
    "song-region-copy",
    "song-region-paste",
    "song-region-delete",
    "song-region-duplicate",
    // Region move (region spec 6.2) needs no clipboard, so it runs with the
    // other arrangement primitives in `run`.
    "song-region-move",
    // Edit-focus loop bar (clip-edit-target spec 5): pinned-pattern length,
    // its gesture seal, and the band-body loop-window slide.
    "focus-set-num-steps",
    "focus-set-loop",
    "focus-finish-num-steps",
    "focus-slide-band",
    // Clip panel (clip-edit-target spec 6): Start/End + Start-offset fields,
    // and the take-focus Length field.
    "focus-clip-resize",
    "focus-set-offset",
    "focus-take-set-length",
    "sound-push-to-pattern",
    "sound-apply-to-all-takes",
    // Sound palette (takes spec §17.6/§18.3). Apply/fork route through the
    // single repoint seam (`after_sound_repoint`); open/close drive the
    // `sound-palette` kind.
    "sound-palette-open",
    "sound-palette-close",
    "sound-apply",
    "sound-apply-with-mix",
    "sound-fork",
    "sound-rename",
    "sound-cleanup-unused",
];

/// The track a palette command names: by its stable `:track-id` (resolved
/// now, so a reorder before the command landed cannot retarget it; the
/// `sound` kind's actions send it), else by its `:track` position.
fn palette_track(
    app: &app::App,
    map: &HashMap<String, Rc<RefCell<Value>>>,
) -> Result<usize, String> {
    if map.contains_key("track-id") {
        return super::track_settings::command_track(app, map);
    }
    map_usize(map, "track").ok_or_else(|| "missing or invalid :track".to_string())
}

/// Palette gesture target from a payload's `:target-kind`/`:target-id`
/// (§17.6): `take`/`pattern` with an id, `cell` for the track's effective
/// sound here and now, or absent (`None`) — the caller falls back to the
/// open overlay's target or the track's binding.
fn parse_palette_target(
    map: &HashMap<String, Rc<RefCell<Value>>>,
) -> Result<Option<sequencer::app::sound_palette::PaletteTarget>, String> {
    use sequencer::app::sound_palette::PaletteTarget;
    let Some(kind) = map_string(map, "target-kind") else {
        return Ok(None);
    };
    match kind.as_str() {
        "cell" => Ok(Some(PaletteTarget::Cell)),
        "take" => Ok(Some(PaletteTarget::Take(TakeId(map_entity_id(
            map,
            "target-id",
        )?)))),
        "pattern" => Ok(Some(PaletteTarget::Pattern(PatternId(map_entity_id(
            map,
            "target-id",
        )?)))),
        other => Err(format!("unknown palette target kind: {other}")),
    }
}

/// A pool entity id from a payload: a finite non-negative integer. `as u64`
/// alone would fold a negative or fractional number onto a real id
/// (saturating to 0 / truncating) and silently retarget entity 0.
fn map_entity_id(
    map: &HashMap<String, Rc<RefCell<Value>>>,
    key: &str,
) -> Result<u64, String> {
    let id = map_number(map, key).ok_or_else(|| format!("missing or invalid :{key}"))?;
    if !id.is_finite() || id < 0.0 || id.fract() != 0.0 {
        return Err(format!(":{key} is not a valid entity id: {id}"));
    }
    Ok(id as u64)
}

pub(super) fn payload_map(payload: &Value) -> Result<&HashMap<String, Rc<RefCell<Value>>>, String> {
    match payload {
        Value::Map(map) => Ok(map),
        _ => Err("invalid payload: expected a map".to_string()),
    }
}

pub(super) fn require_number(
    map: &HashMap<String, Rc<RefCell<Value>>>,
    key: &str,
) -> Result<f64, String> {
    map_number(map, key).ok_or_else(|| format!("missing or non-numeric :{key}"))
}

fn require_scene(map: &HashMap<String, Rc<RefCell<Value>>>) -> Result<usize, String> {
    map_usize(map, "scene").ok_or_else(|| "missing or invalid :scene".to_string())
}

/// Parse one override from either a `(track pattern-id)` pair list or a
/// `{track, pattern-id}` map. A pattern-id of `nil` or `0` is an
/// explicit-empty override (the track plays nothing for the row); positive
/// integers are pool ids.
fn parse_override(value: &Value) -> Result<ProjectSongTrackOverride, String> {
    match value {
        Value::List(items) => {
            if items.len() != 2 {
                return Err(
                    "override entries must be (track pattern-id) pairs".to_string()
                );
            }
            let track = match &*items[0].borrow() {
                Value::Number(n) => *n,
                _ => return Err("override track must be a number".to_string()),
            };
            let pattern_id = match &*items[1].borrow() {
                Value::Number(n) => Some(*n),
                Value::Nil => None,
                _ => {
                    return Err(
                        "override pattern-id must be a number or nil (explicit-empty)"
                            .to_string(),
                    )
                }
            };
            override_from_numbers(track, pattern_id, 0.0)
        }
        Value::Map(map) => {
            let track = map_number(map, "track")
                .ok_or_else(|| "override entry is missing :track".to_string())?;
            let has_key = map.contains_key("pattern-id") || map.contains_key("pattern_id");
            let pattern_id = map_number(map, "pattern-id")
                .or_else(|| map_number(map, "pattern_id"));
            if pattern_id.is_none() && !has_key {
                return Err("override entry is missing :pattern-id".to_string());
            }
            // Optional clip start offset in pattern steps (takes spec 6.2).
            let offset_steps = map_number(map, "offset-steps").unwrap_or(0.0);
            // Optional take source (takes spec 6.2): mutually exclusive with
            // a pattern id per validation 6.3.
            if let Some(take_id) = map_number(map, "take-id") {
                if !take_id.is_finite() || take_id < 0.0 || take_id.fract() != 0.0 {
                    return Err("override take-id must be a non-negative integer".to_string());
                }
                if pattern_id.is_some_and(|id| id != 0.0) {
                    return Err(
                        "an override cannot carry both :take-id and :pattern-id".to_string()
                    );
                }
                if !track.is_finite() || track < 0.0 || track.fract() != 0.0 {
                    return Err("override track must be a non-negative integer".to_string());
                }
                if !offset_steps.is_finite() || offset_steps < 0.0 {
                    return Err(
                        "override offset-steps must be a finite, non-negative number".to_string()
                    );
                }
                return Ok(ProjectSongTrackOverride::new_take(
                    track as usize,
                    take_id as u64,
                    offset_steps,
                ));
            }
            override_from_numbers(track, pattern_id, offset_steps)
        }
        _ => Err("override entries must be (track pattern-id) pairs or maps".to_string()),
    }
}

fn override_from_numbers(
    track: f64,
    pattern_id: Option<f64>,
    offset_steps: f64,
) -> Result<ProjectSongTrackOverride, String> {
    if !track.is_finite() || track < 0.0 || track.fract() != 0.0 {
        return Err("override track must be a non-negative integer".to_string());
    }
    let pattern_id = match pattern_id {
        None => None,
        Some(id) if id == 0.0 => None,
        Some(id) => {
            if !id.is_finite() || id < 1.0 || id.fract() != 0.0 {
                return Err(
                    "override pattern-id must be a positive integer, or 0/nil for \
                     explicit-empty"
                        .to_string(),
                );
            }
            Some(id as u64)
        }
    };
    if !offset_steps.is_finite() || offset_steps < 0.0 {
        return Err("override offset-steps must be a finite, non-negative number".to_string());
    }
    Ok(ProjectSongTrackOverride {
        track: track as usize,
        pattern_id,
        take_id: None,
        offset_steps,
    })
}

/// An edit of a drawn curve, `:type` and its fields as the timeline's
/// `:curve` sends them.
fn curve_edit(map: &HashMap<String, Rc<RefCell<Value>>>) -> Result<sequencer::app::automation_lane::CurveEdit, String> {
    use sequencer::app::automation_lane::CurveEdit;
    let number = |key| require_number(map, key);
    let point = || Ok::<_, String>((
        ClipId(require_whole(map, "span")?),
        require_whole(map, "index")? as usize,
    ));
    Ok(match map_string(map, "type").as_deref() {
        Some("add-point") => {
            CurveEdit::AddPoint { beat: number("time")?, value: number("value")? as f32 }
        }
        Some("move-point") => {
            let (span, index) = point()?;
            let (beat, value) = (number("time")?, number("value")? as f32);
            CurveEdit::MovePoint { span, index, beat, value }
        }
        Some("delete-point") => {
            let (span, index) = point()?;
            CurveEdit::DeletePoint { span, index }
        }
        Some("clear") => CurveEdit::Clear { start: number("start")?, end: number("end")? },
        other => return Err(format!("unknown automation edit {other:?}")),
    })
}

/// Whose automation `map` is about: a `:group` (its bus) or a `:track`.
fn automation_scope(
    app: &app::App,
    map: &HashMap<String, Rc<RefCell<Value>>>,
) -> Result<sequencer::macro_engine::ParamScope, String> {
    if map.contains_key("group") {
        let gid = require_whole(map, "group")?;
        return app.group_automation_scope(gid).ok_or_else(|| format!("no group {gid}"));
    }
    Ok(require_track(map)?.into())
}

fn require_track(map: &HashMap<String, Rc<RefCell<Value>>>) -> Result<usize, String> {
    let track = require_number(map, "track")?;
    if !track.is_finite() || track < 0.0 || track.fract() != 0.0 {
        return Err("track must be a non-negative integer".to_string());
    }
    Ok(track as usize)
}

/// A clip source from `{pattern-id, take-id}`: a positive pool id or a take
/// id. nil/0/absent yields `LaneSource::Empty`, which means "silence over
/// this span" — the callers clear or delete rather than storing a sourceless
/// clip (lane spec 6.1/6.2).
fn parse_source(map: &HashMap<String, Rc<RefCell<Value>>>) -> Result<LaneSource, String> {
    if let Some(take_id) = map_number(map, "take-id") {
        if !take_id.is_finite() || take_id < 0.0 || take_id.fract() != 0.0 {
            return Err("take-id must be a non-negative integer".to_string());
        }
        return Ok(LaneSource::Take(TakeId(take_id as u64)));
    }
    match map.get("pattern-id").map(|cell| cell.borrow().clone()) {
        None | Some(Value::Nil) => Ok(LaneSource::Empty),
        Some(Value::Number(id)) if id == 0.0 => Ok(LaneSource::Empty),
        Some(Value::Number(id)) if id.is_finite() && id >= 1.0 && id.fract() == 0.0 => {
            Ok(LaneSource::Pattern(PatternId(id as u64)))
        }
        _ => Err("pattern-id must be a positive integer, or 0/nil for silence".to_string()),
    }
}

/// Address a clip by its stable id. The lane read surface publishes stored
/// clip ids (lane spec 12), so every gesture names the object it edits —
/// there is no positional fallback to be stale about.
fn resolve_clip(map: &HashMap<String, Rc<RefCell<Value>>>) -> Result<ClipId, String> {
    require_whole(map, "clip-id").map(ClipId)
}

/// A non-negative integer field (an id).
pub(super) fn require_whole(map: &HashMap<String, Rc<RefCell<Value>>>, key: &str) -> Result<u64, String> {
    let value = require_number(map, key)?;
    if !value.is_finite() || value < 0.0 || value.fract() != 0.0 {
        return Err(format!("{key} must be a non-negative integer"));
    }
    Ok(value as u64)
}

/// `:ids` as a list of arrangement clip ids (regions, pushes).
pub(super) fn clip_ids(map: &HashMap<String, Rc<RefCell<Value>>>) -> Result<Vec<ClipId>, String> {
    Ok(whole_list(map, "ids")?.into_iter().map(ClipId).collect())
}

fn whole_list(map: &HashMap<String, Rc<RefCell<Value>>>, key: &str) -> Result<Vec<u64>, String> {
    let Some(Value::List(ids)) = map.get(key).map(|cell| cell.borrow().clone()) else {
        return Err(format!("missing :{key} list"));
    };
    ids.iter()
        .map(|id| match &*id.borrow() {
            Value::Number(n) if n.is_finite() && *n >= 0.0 && n.fract() == 0.0 => Ok(*n as u64),
            other => Err(format!("id must be a non-negative integer, got {other:?}")),
        })
        .collect()
}

fn parse_overrides(
    map: &HashMap<String, Rc<RefCell<Value>>>,
) -> Result<Vec<ProjectSongTrackOverride>, String> {
    let Some(cell) = map.get("overrides") else {
        return Ok(Vec::new());
    };
    match &*cell.borrow() {
        Value::Nil => Ok(Vec::new()),
        Value::List(items) => items
            .iter()
            .map(|item| parse_override(&item.borrow()))
            .collect(),
        _ => Err("overrides must be a list".to_string()),
    }
}

fn parse_row_spec(value: &Value) -> Result<SongRowSpec, String> {
    let Value::Map(map) = value else {
        return Err("song rows must be maps with :start-beat/:scene/:overrides".to_string());
    };
    Ok(SongRowSpec {
        start_beat: require_number(map, "start-beat")?,
        scene: require_scene(map)?,
        overrides: parse_overrides(map)?,
    })
}

fn parse_rows(map: &HashMap<String, Rc<RefCell<Value>>>) -> Result<Vec<SongRowSpec>, String> {
    let Some(cell) = map.get("rows") else {
        return Err("missing :rows".to_string());
    };
    match &*cell.borrow() {
        Value::List(items) => items
            .iter()
            .map(|item| parse_row_spec(&item.borrow()))
            .collect(),
        _ => Err(":rows must be a list".to_string()),
    }
}

fn run(name: &str, payload: &Value, app: &mut app::App) -> Result<String, String> {
    match name {
        // --- scene lane (lane spec 8) --------------------------------
        "arrangement-scene-insert" => {
            let map = payload_map(payload)?;
            let beat = require_number(map, "beat")?;
            let scene = require_scene(map)?;
            if map_bool(map, "place-patterns") {
                app.arr_scene_event_insert_placing(beat, scene)?;
            } else {
                app.arr_scene_event_insert(beat, scene)?;
            }
            Ok(format!(
                "Inserted scene {} at beat {beat}",
                scene + 1
            ))
        }
        "arrangement-scene-move" => {
            let map = payload_map(payload)?;
            let from_beat = require_number(map, "from-beat")?;
            let to_beat = require_number(map, "to-beat")?;
            if map_bool(map, "place-patterns") && map_bool(map, "span-move") {
                app.arr_scene_span_move_placing(from_beat, to_beat)?;
            } else if map_bool(map, "place-patterns") {
                app.arr_scene_event_move_placing(from_beat, to_beat)?;
            } else {
                app.arr_scene_event_move(from_beat, to_beat)?;
            }
            Ok(format!("Moved the scene change to beat {to_beat}"))
        }
        "arrangement-scene-set" => {
            let map = payload_map(payload)?;
            let beat = require_number(map, "beat")?;
            let scene = require_scene(map)?;
            app.arr_scene_event_set(beat, scene)?;
            Ok(format!(
                "Set the scene change at beat {beat} to scene {}",
                scene + 1
            ))
        }
        "arrangement-scene-patterns-place" => {
            let map = payload_map(payload)?;
            let beat = require_number(map, "beat")?;
            app.arr_scene_patterns_place(beat)?;
            Ok(format!("Placed scene patterns at beat {beat}"))
        }
        "arrangement-scene-remove" => {
            let map = payload_map(payload)?;
            let beat = require_number(map, "beat")?;
            app.arr_scene_event_remove(beat)?;
            Ok(format!("Removed the scene change at beat {beat}"))
        }
        // --- track lanes (lane spec 8) -------------------------------
        "arrangement-pattern-place" => {
            let map = payload_map(payload)?;
            let track = require_track(map)?;
            // `:track-id` is the stable `TrackId` (`track.tid`) the pattern
            // was picked on, as the mixer's pattern drags carry it.
            let track_id = TrackId(map_entity_id(map, "track-id")?);
            if live_track_index(app, track_id) != Some(track) {
                return Err("The target track changed; select the pattern again".to_string());
            }
            let pattern = PatternId(map_entity_id(map, "pattern-id")?);
            let start = require_number(map, "start-beat")?;
            app.arr_pattern_place(track, pattern, start)?;
            Ok(format!("Placed linked pattern on track {} at beat {start}", app.track_number(track)))
        }
        "arrangement-clip-create" => {
            let map = payload_map(payload)?;
            let track = require_track(map)?;
            let start_beat = require_number(map, "start-beat")?;
            let end_beat = require_number(map, "end-beat")?;
            let source = parse_source(map)?;
            if matches!(source, LaneSource::Empty) {
                // "Draw an empty clip here" asks for silence over a span, and
                // silence is an absence (lane spec 6.2): clear the span rather
                // than refusing a gesture the user meant sensibly.
                app.arr_clip_clear_span(track, start_beat, end_beat)?;
                return Ok(format!(
                    "Silenced track {} over beats {start_beat}-{end_beat}",
                    app.track_number(track)
                ));
            }
            let offset_steps = map_number(map, "offset-steps").unwrap_or(0.0);
            app.arr_clip_create(track, start_beat, end_beat, source, offset_steps)?;
            Ok(format!(
                "Created a clip on track {} over beats {start_beat}-{end_beat}",
                app.track_number(track)
            ))
        }
        "arrangement-empty-take-create" => {
            let map = payload_map(payload)?;
            let track = require_track(map)?;
            let start_beat = require_number(map, "start-beat")?;
            let end_beat = require_number(map, "end-beat")?;
            app.arr_empty_take_clip_create(track, start_beat, end_beat)?;
            Ok(format!(
                "Created an empty take clip on track {} over beats \
                 {start_beat}-{end_beat}",
                app.track_number(track)
            ))
        }
        "arrangement-rack-member-bind" => {
            let map = payload_map(payload)?;
            let track = require_track(map)?;
            let clip_id = resolve_clip(map)?;
            app.select_rack_member_pattern(track, clip_id)?;
            Ok(app
                .track_binding_label(track)
                .map(|label| format!("Bound: {label}"))
                .unwrap_or_default())
        }
        "arrangement-rack-clip-move" => {
            let map = payload_map(payload)?;
            let clip_id = resolve_clip(map)?;
            let start_beat = require_number(map, "start-beat")?;
            app.arr_rack_clip_move(clip_id, start_beat)?;
            Ok(format!("Moved rack clip {} to beat {start_beat}", clip_id.0))
        }
        "arrangement-rack-clip-resize" => {
            let map = payload_map(payload)?;
            let clip_id = resolve_clip(map)?;
            let start_beat = require_number(map, "start-beat")?;
            let end_beat = require_number(map, "end-beat")?;
            app.arr_rack_clip_resize(clip_id, start_beat, end_beat)?;
            Ok(format!(
                "Resized rack clip {} to beats {start_beat}-{end_beat}",
                clip_id.0
            ))
        }
        "arrangement-rack-clip-split" => {
            let map = payload_map(payload)?;
            let clip_id = resolve_clip(map)?;
            let beat = require_number(map, "beat")?;
            let right = app.arr_rack_clip_split(clip_id, beat)?;
            Ok(format!(
                "Split rack clip {} at beat {beat} (right half {})",
                clip_id.0, right.0
            ))
        }
        "arrangement-rack-clip-place" => {
            let map = payload_map(payload)?;
            let group_id = require_whole(map, "group")?;
            let rack_clip = require_whole(map, "rack-clip")?;
            let start_beat = require_number(map, "start-beat")?;
            let id = app.arr_rack_clip_place(group_id, rack_clip, start_beat)?;
            Ok(format!("Placed rack clip {} at beat {start_beat}", id.0))
        }
        "arrangement-rack-clip-set" => {
            let map = payload_map(payload)?;
            let clip_id = resolve_clip(map)?;
            let rack_clip = require_whole(map, "rack-clip")?;
            app.arr_rack_clip_set(clip_id, rack_clip)?;
            Ok(format!("Rack clip {} now plays clip {rack_clip}", clip_id.0))
        }
        "arrangement-rack-clip-delete" => {
            let map = payload_map(payload)?;
            let clip_id = resolve_clip(map)?;
            app.arr_rack_clip_delete(clip_id)?;
            Ok(format!("Deleted rack clip {}", clip_id.0))
        }
        "arrangement-rack-clip-duplicate" => {
            let map = payload_map(payload)?;
            let clip_id = resolve_clip(map)?;
            let copy = app.arr_rack_clip_duplicate(clip_id)?;
            Ok(format!("Duplicated rack clip {} as {}", clip_id.0, copy.0))
        }
        "arrangement-push-delete" => {
            let ids = clip_ids(payload_map(payload)?)?;
            app.scene_pushes_delete(&ids)?;
            Ok(match ids.len() {
                1 => "Deleted scene push".to_string(),
                n => format!("Deleted {n} scene pushes"),
            })
        }
        "arrangement-push-move" => {
            let map = payload_map(payload)?;
            let clip_id = resolve_clip(map)?;
            let start_beat = require_number(map, "start-beat")?;
            app.scene_push_move(clip_id, start_beat)?;
            Ok(format!("Moved scene push to beat {start_beat}"))
        }
        "arrangement-push-resize" => {
            let map = payload_map(payload)?;
            let clip_id = resolve_clip(map)?;
            let (start, end) = (require_number(map, "start")?, require_number(map, "end")?);
            app.scene_push_resize(clip_id, start, end)?;
            Ok(format!("Resized scene push to beats {start}-{end}"))
        }
        "arrangement-push-clear" => {
            let map = payload_map(payload)?;
            let (start, end) = (require_number(map, "start")?, require_number(map, "end")?);
            app.scene_pushes_clear_span(start, end)?;
            Ok(format!("Cleared scene pushes from beat {start} to {end}"))
        }
        "arrangement-push-edit" => {
            app.edit_scene_push_curve(curve_edit(payload_map(payload)?)?)?;
            Ok("Edited scene push".to_string())
        }
        "automation-show" => {
            let map = payload_map(payload)?;
            let open = map_bool(map, "open");
            app.set_automation_lane_open(automation_scope(app, map)?, open);
            Ok(if open { "Automation shown" } else { "Automation hidden" }.to_string())
        }
        // A project's saved view: `:ids`, the tracks with a lane shown, and
        // `:groups`, the groups.
        "automation-restore" => {
            let map = payload_map(payload)?;
            let tracks = whole_list(map, "ids")?;
            let groups = if map.contains_key("groups") { whole_list(map, "groups")? } else { Vec::new() };
            app.restore_automation_lanes(
                tracks.into_iter().map(sequencer::sequencer::TrackId),
                groups,
            );
            Ok(String::new())
        }
        // Back to Arrangement for what is set by hand over one track's or
        // group's automation.
        "automation-release" => {
            let scope = automation_scope(app, payload_map(payload)?)?;
            app.release_automation_overrides(Some(scope));
            Ok(String::new())
        }
        "automation-pick" => {
            let map = payload_map(payload)?;
            let scope = automation_scope(app, map)?;
            let device = map_string(map, "device").ok_or("missing :device")?;
            let param = map_string(map, "param");
            app.pick_automation(scope, &device, param.as_deref())?;
            Ok(format!("Automation of {}", param.unwrap_or(device)))
        }
        "automation-edit" => {
            let map = payload_map(payload)?;
            let scope = automation_scope(app, map)?;
            app.edit_shown_automation(scope, curve_edit(map)?)?;
            Ok("Edited automation".to_string())
        }
        "arrangement-clip-delete" => {
            let map = payload_map(payload)?;
            let clip_id = resolve_clip(map)?;
            app.arr_clip_delete(clip_id)?;
            Ok(format!("Deleted clip {}", clip_id.0))
        }
        "arrangement-clip-move" => {
            let map = payload_map(payload)?;
            let clip_id = resolve_clip(map)?;
            let start_beat = require_number(map, "start-beat")?;
            app.arr_clip_move(clip_id, start_beat)?;
            // The clip the selection names just moved, so its one-clip region
            // moves with it (region spec 6.1).
            app.refresh_song_region_for_clip(clip_id);
            Ok(format!("Moved clip {} to beat {start_beat}", clip_id.0))
        }
        // Rigid move of the whole selected rectangle (region spec 6.2): one
        // primitive, one undo entry, and the region follows the move.
        "song-region-move" => {
            let map = payload_map(payload)?;
            let delta_beats = require_number(map, "delta-beats")?;
            app.song_region_move(delta_beats)
        }
        // --- edit-focus loop bar (clip-edit-target spec 5) -------------
        "focus-set-num-steps" => {
            let map = payload_map(payload)?;
            let track = require_track(map)?;
            let length = require_number(map, "length")?;
            app.set_pinned_pattern_num_steps(track, length.round().max(1.0) as usize)?;
            Ok(format!("Pattern loop: {} steps", length.round()))
        }
        // The pinned pattern's loop window (clip-edit-target spec §5.2):
        // staged like the length drag, sealed by focus-finish-num-steps.
        "focus-set-loop" => {
            let map = payload_map(payload)?;
            let track = require_track(map)?;
            let start = require_number(map, "start")?.round().max(0.0) as usize;
            let end = require_number(map, "end")?.round().max(1.0) as usize;
            app.set_pinned_pattern_loop(track, start, end)?;
            Ok(format!("Pattern loop: steps {start}-{end}"))
        }
        "focus-finish-num-steps" => {
            let map = payload_map(payload)?;
            let track = require_track(map)?;
            app.finish_focused_pattern_num_steps(track);
            Ok("Pattern loop resize committed".to_string())
        }
        "focus-slide-band" => {
            let map = payload_map(payload)?;
            let track = require_track(map)?;
            let delta_steps = require_number(map, "delta-steps")?;
            app.slide_focused_clip_offset(track, delta_steps)?;
            Ok(format!("Loop window slid by {delta_steps} step(s)"))
        }
        "focus-clip-resize" => {
            let map = payload_map(payload)?;
            let track = require_track(map)?;
            let start_beat = require_number(map, "start-beat")?;
            let end_beat = require_number(map, "end-beat")?;
            app.resize_focused_clip(track, start_beat, end_beat)?;
            Ok(format!("Clip resized to beats {start_beat}-{end_beat}"))
        }
        "focus-take-set-length" => {
            let map = payload_map(payload)?;
            let track = require_track(map)?;
            let length = require_number(map, "length")?;
            app.set_focused_take_length(track, length)?;
            Ok(format!("Take length: {} steps", length.round()))
        }
        "focus-set-offset" => {
            let map = payload_map(payload)?;
            let track = require_track(map)?;
            let offset_steps = require_number(map, "offset-steps")?;
            app.set_focused_clip_offset(track, offset_steps)?;
            Ok(format!("Clip start offset set to {offset_steps}"))
        }
        "arrangement-clip-resize" => {
            let map = payload_map(payload)?;
            let clip_id = resolve_clip(map)?;
            let start_beat = require_number(map, "start-beat")?;
            let end_beat = require_number(map, "end-beat")?;
            app.arr_clip_resize(clip_id, start_beat, end_beat)?;
            Ok(format!(
                "Resized clip {} to beats {start_beat}-{end_beat}",
                clip_id.0
            ))
        }
        "arrangement-clip-split" => {
            let map = payload_map(payload)?;
            let clip_id = resolve_clip(map)?;
            let beat = require_number(map, "beat")?;
            let right = app.arr_clip_split(clip_id, beat)?;
            Ok(format!(
                "Split clip {} at beat {beat} (new clip {})",
                clip_id.0, right.0
            ))
        }
        "song-set-end" => {
            let map = payload_map(payload)?;
            let end_beat = require_number(map, "end-beat")?;
            if map_bool(map, "place-patterns") {
                app.arr_set_end_placing(end_beat)?;
            } else {
                app.arr_set_end(end_beat)?;
            }
            Ok(format!("Set song end to beat {end_beat}"))
        }
        "song-set-loop" => {
            let map = payload_map(payload)?;
            let enabled = map_bool(map, "enabled");
            app.arr_set_loop(enabled)?;
            Ok(format!(
                "Song loop {}",
                if enabled { "enabled" } else { "disabled" }
            ))
        }
        "song-set-loop-range" => {
            let map = payload_map(payload)?;
            let start = require_number(map, "start")?;
            let end = require_number(map, "end")?;
            let enabled = map
                .get("enabled")
                .map(|value| matches!(&*value.borrow(), Value::Bool(true)));
            app.arr_set_loop_range(start, end, enabled)?;
            Ok(format!("Loop from beat {start} to {end}"))
        }
        "song-toggle-loop" => {
            let map = payload_map(payload)?;
            let length_beats = require_number(map, "length-beats")?;
            app.arr_toggle_transport_loop(length_beats)
        }
        "song-update-session-loop-length" => {
            let map = payload_map(payload)?;
            let length_beats = require_number(map, "length-beats")?;
            Ok(app.arr_update_session_loop_length(length_beats)?.unwrap_or_default())
        }
        // `seq-song-replace` / `seq-song-clear` keep their names (spec 5,
        // non-goal: renaming the natives) but lower to the arrangement like
        // every other authoring path.
        "song-replace" => {
            let map = payload_map(payload)?;
            let rows = parse_rows(map)?;
            let row_count = rows.len();
            let end_beat = require_number(map, "end-beat")?;
            let loop_enabled = map_bool(map, "loop");
            let name = map_string(map, "name");
            app.arr_replace_rows(rows, end_beat, loop_enabled)?;
            Ok(match name {
                Some(name) => format!(
                    "Committed song \"{name}\": {row_count} row(s), end beat {end_beat}"
                ),
                None => format!("Replaced song: {row_count} row(s), end beat {end_beat}"),
            })
        }
        "song-clear" => {
            app.arr_clear()?;
            Ok("Cleared song".to_string())
        }
        "arrangement-replace" => {
            let map = payload_map(payload)?;
            let rows = parse_rows(map)?;
            let row_count = rows.len();
            let end_beat = require_number(map, "end-beat")?;
            let loop_enabled = map_bool(map, "loop");
            let name = map_string(map, "name");
            app.arr_replace_rows(rows, end_beat, loop_enabled)?;
            Ok(match name {
                Some(name) => format!(
                    "Committed song \"{name}\": {row_count} row(s), end beat {end_beat}"
                ),
                None => format!("Replaced song: {row_count} row(s), end beat {end_beat}"),
            })
        }
        "arrangement-clear" => {
            app.arr_clear()?;
            Ok("Cleared song".to_string())
        }
        "song-take-delete" => {
            let map = payload_map(payload)?;
            let track = require_number(map, "track")?;
            let take_id = require_number(map, "take-id")?;
            if track < 0.0 || track.fract() != 0.0 || take_id < 0.0 || take_id.fract() != 0.0 {
                return Err("track and take-id must be non-negative integers".to_string());
            }
            app.song_take_delete(track as usize, take_id as u64)?;
            Ok(format!(
                "Deleted take {} on track {}",
                take_id as u64,
                track as usize + 1
            ))
        }
        "song-region-to-take" => {
            let map = payload_map(payload)?;
            let track = require_number(map, "track")?;
            if track < 0.0 || track.fract() != 0.0 {
                return Err("track must be a non-negative integer".to_string());
            }
            let start_beat = require_number(map, "start-beat")?;
            let end_beat = require_number(map, "end-beat")?;
            let take_id = app.song_region_to_take(track as usize, start_beat, end_beat)?;
            Ok(format!(
                "Converted track {} beats {start_beat}-{end_beat} into take {}",
                track as usize + 1,
                take_id.0
            ))
        }
        _ => Err(format!("unknown song command: {name}")),
    }
}

/// Whether the record signal selects arrangement capture at Play time
/// (docs/song-mode-spec.md section 1): the explicit capture arm or the
/// existing pattern/note record toggle.
fn transport_record_signal(app: &app::App, ctx: &LoopCtx<'_>) -> bool {
    app.song_capture_armed || ctx.shared.recording.load(Ordering::Relaxed)
}

fn run_transport(
    name: &str,
    payload: &Value,
    app: &mut app::App,
    ctx: &mut LoopCtx<'_>,
) -> Result<Option<String>, String> {
    match name {
        "song-transport-toggle-play" => {
            let record = transport_record_signal(app, ctx);
            app.song_transport_toggle_play(record)
        }
        // Absolute Play/Stop (`seq-set-playing`): a no-op when the transport
        // already is where the caller wants it.
        "song-transport-set-playing" => {
            let record = transport_record_signal(app, ctx);
            app.song_transport_set_playing(matches!(payload, Value::Bool(true)), record)
        }
        "song-transport-play" => {
            let record = transport_record_signal(app, ctx);
            app.song_transport_play(record).map(|mode| match mode {
                sequencer::app::song_transport::SongTransportMode::SongPlayback => {
                    Some(match app.recording_kind {
                        Some(sequencer::app::song_transport::RecordingKind::Overdub) => {
                            "Recording into patterns started".to_string()
                        }
                        _ => "Song playback started".to_string(),
                    })
                }
                sequencer::app::song_transport::SongTransportMode::ArrangementCapture => {
                    Some("Arrangement capture started".to_string())
                }
                _ => None,
            })
        }
        "song-capture-arm" => {
            let map = payload_map(payload)?;
            let armed = map_bool(map, "armed");
            app.set_song_capture_armed(armed)?;
            Ok(Some(format!(
                "Arrangement capture {}",
                if armed { "armed" } else { "disarmed" }
            )))
        }
        "song-capture-cancel" => app.song_capture_cancel().map(Some),
        // Back to Song (takes spec 10): clear the manual-override latch so
        // the song resumes launch authority with anchored phase.
        "song-back-to-song" => app.back_to_song().map(Some),
        // Per-track Back to Song (takes spec 10 UX): one lane returns to the
        // song's launch authority; other latched lanes stay manual.
        "song-back-to-song-track" => {
            let map = payload_map(payload)?;
            let track = map_usize(map, "track").ok_or("missing or invalid :track")?;
            app.back_to_song_track(track).map(Some)
        }
        // The record button during playback (unified-transport spec 5):
        // punch in mid-pass, punch out without stopping. Stopped this is a
        // no-op — the arm flag the native already toggled is what Play reads.
        "song-toggle-record" => {
            let engaged = matches!(payload, Value::Bool(true));
            app.set_song_record_engaged(engaged)
        }
        "song-status" => Ok(Some(song_status_summary(app))),
        // Arrangement edit-cursor mirror (region spec 5.3): the paste target
        // for the Rust-side Cmd-V seam. Pure state, no undo entry.
        "song-set-arr-cursor" => {
            let map = payload_map(payload)?;
            let beat = require_number(map, "time")?;
            let track = map_number(map, "track").unwrap_or(-1.0);
            app.set_arrangement_cursor(beat, track as isize);
            Ok(None)
        }
        "sound-push-to-pattern" => {
            let map = payload_map(payload)?;
            let track = map_usize(map, "track").ok_or("missing or invalid :track")?;
            app.push_bound_sound_to_pattern(track).map(Some)
        }
        "sound-apply-to-all-takes" => {
            let map = payload_map(payload)?;
            let track = map_usize(map, "track").ok_or("missing or invalid :track")?;
            app.apply_bound_sound_to_all_takes(track).map(Some)
        }
        // Sound palette (takes spec §17.6/§18.3). Every arm that can change
        // what the badge or panels show bumps the fx epoch — the palette
        // list itself diffs by value each tick and needs no push.
        "sound-palette-open" => {
            let map = payload_map(payload)?;
            let track = palette_track(app, map)?;
            let target = parse_palette_target(map)?;
            let target = app.palette_target_or_binding(track, target);
            app.sound_palette_open = Some((track, target));
            Ok(None)
        }
        "sound-palette-close" => {
            app.sound_palette_open = None;
            Ok(None)
        }
        "sound-apply" | "sound-apply-with-mix" => {
            let map = payload_map(payload)?;
            let track = palette_track(app, map)?;
            let target = parse_palette_target(map)?.or_else(|| {
                app.sound_palette_open
                    .filter(|(open_track, _)| *open_track == track)
                    .map(|(_, target)| target)
            });
            let target = app.palette_target_or_binding(track, target);
            let patch = sequencer::sequencer::PatchId(map_entity_id(map, "patch")?);
            let mix = if name == "sound-apply-with-mix" {
                Some(sequencer::sequencer::MixId(map_entity_id(map, "mix")?))
            } else {
                None
            };
            let status = app.palette_apply(track, target, patch, mix)?;
            ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
            Ok(Some(status))
        }
        "sound-fork" => {
            let map = payload_map(payload)?;
            let track = palette_track(app, map)?;
            let target = parse_palette_target(map)?.or_else(|| {
                app.sound_palette_open
                    .filter(|(open_track, _)| *open_track == track)
                    .map(|(_, target)| target)
            });
            let target = app.palette_target_or_binding(track, target);
            let status = app.palette_fork(track, target)?;
            ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
            Ok(Some(status))
        }
        "sound-rename" => {
            let map = payload_map(payload)?;
            let track = palette_track(app, map)?;
            let kind = map_string(map, "kind").unwrap_or_else(|| "patch".to_string());
            let id = map_entity_id(map, "entity")?;
            let name_arg =
                map_string(map, "name").ok_or("missing or invalid :name")?;
            let (patch, mix) = match kind.as_str() {
                "patch" => (Some(sequencer::sequencer::PatchId(id)), None),
                "mix" => (None, Some(sequencer::sequencer::MixId(id))),
                other => return Err(format!("unknown entity kind: {other}")),
            };
            let status = app.palette_rename(track, patch, mix, &name_arg)?;
            ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
            Ok(Some(status))
        }
        "sound-cleanup-unused" => {
            let map = payload_map(payload)?;
            let track = map_usize(map, "track").ok_or("missing or invalid :track")?;
            let status = app.palette_cleanup_unused(track)?;
            ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
            Ok(Some(status))
        }
        _ => Err(format!("unknown song transport command: {name}")),
    }
}

/// Status-line summary for `seq-song-status` (docs/song-mode-spec.md 12).
fn song_status_summary(app: &app::App) -> String {
    let mode = app.song_transport_mode.binding_str();
    match app.state.committed_song() {
        Some(song) => format!(
            "Song: {} row(s), end beat {}, loop {} — mode {mode}",
            song.rows.len(),
            song.end_beat,
            if song.loop_enabled { "on" } else { "off" },
        ),
        None => format!("No committed song — mode {mode}"),
    }
}

/// Apply a song editing-primitive command outside the interactive event loop
/// (headless capture setup). Transport commands need the shared loop context
/// and are not supported there; returns `None` for any non-song-edit command.
pub(crate) fn apply_song_edit_command(
    name: &str,
    payload: &Value,
    app: &mut app::App,
) -> Option<Result<String, String>> {
    // Region clipboard commands need the loop context's clipboard handle and
    // are unavailable headlessly, like the transport commands.
    if !COMMANDS.contains(&name)
        || TRANSPORT_COMMANDS.contains(&name)
        || REGION_CLIPBOARD_COMMANDS.contains(&name)
    {
        return None;
    }
    Some(run(name, payload, app))
}

/// Palette open/close live in the loop layer, but their arms are pure
/// `App` mutations (same logic as `run_transport`'s) — exposed so capture
/// setup scripts can open the palette modal through the real funnel.
pub(crate) fn apply_sound_palette_view_command(
    name: &str,
    payload: &Value,
    app: &mut app::App,
) -> Option<Result<(), String>> {
    match name {
        "sound-palette-open" => Some((|| {
            let map = payload_map(payload)?;
            let track = map_usize(map, "track").ok_or("missing or invalid :track")?;
            let target = parse_palette_target(map)?;
            let target = app.palette_target_or_binding(track, target);
            app.sound_palette_open = Some((track, target));
            Ok(())
        })()),
        "sound-palette-close" => {
            app.sound_palette_open = None;
            Some(Ok(()))
        }
        _ => None,
    }
}

const TRANSPORT_COMMANDS: &[&str] = &[
    "song-transport-toggle-play",
    "song-transport-set-playing",
    "song-transport-play",
    "song-capture-arm",
    "song-capture-cancel",
    "song-back-to-song",
    "song-back-to-song-track",
    "song-toggle-record",
    "song-status",
    "song-set-arr-cursor",
    "sound-push-to-pattern",
    "sound-apply-to-all-takes",
    "sound-palette-open",
    "sound-palette-close",
    "sound-apply",
    "sound-apply-with-mix",
    "sound-fork",
    "sound-rename",
    "sound-cleanup-unused",
];

/// Region clipboard commands (region spec 5.2/5.3). They live here rather
/// than in `run` because copy and paste need the shared clipboard handle —
/// the same reason the piano-roll clipboard commands sit in the loop-context
/// layer. Each mutating one is a single primitive call, so one undo entry.
fn run_region_clipboard(
    name: &str,
    payload: &Value,
    app: &mut app::App,
    ctx: &mut LoopCtx<'_>,
) -> Result<Option<String>, String> {
    let clipboard = ctx.shared.arrangement_clipboard.clone();
    match name {
        "song-region-copy" => {
            // The audio clip editor's range copies a stretch of the region's
            // source, which need not be on the timeline at all; the mixer's
            // clip pads copy a single pattern or rack clip into the same
            // arrangement clipboard.
            let copied = match payload {
                Value::Map(map) => {
                    if let Some(id) = map_number(map, "audio-region") {
                        app.audio_source_range_copy(
                            ClipId(id as u64),
                            map_number(map, "source-start").unwrap_or(0.0),
                            map_number(map, "source-end").unwrap_or(0.0),
                        )?
                    } else if let (Some(track), Some(pid)) =
                        (map_usize(map, "track"), map_number(map, "pattern-id"))
                    {
                        app.pattern_clip_copy(track, PatternId(pid as u64))?
                    } else if let (Some(group_id), Some(clip_id)) =
                        (map_number(map, "rack-group-id"), map_number(map, "rack-clip-id"))
                    {
                        app.rack_clip_copy(group_id as u64, clip_id as u64)?
                    } else {
                        app.song_region_copy()?
                    }
                }
                _ => app.song_region_copy()?,
            };
            let spans = copied.span_count();
            let lanes = copied.lane_count();
            *clipboard.lock().unwrap() = Some(copied);
            Ok(Some(format!(
                "Copied {spans} clip{} across {lanes} lane{}",
                if spans == 1 { "" } else { "s" },
                if lanes == 1 { "" } else { "s" },
            )))
        }
        "song-region-paste" => {
            let stored = clipboard.lock().unwrap().clone();
            let Some(stored) = stored else {
                return Err("The arrangement clipboard is empty".to_string());
            };
            // The widget's :paste-items carries its own time; the keyboard
            // seam falls back to the mirrored arrangement cursor.
            let dest = match payload {
                Value::Map(map) => map_number(map, "time"),
                _ => None,
            }
            .unwrap_or(app.arrangement_cursor_beat);
            app.song_region_paste(&stored, dest).map(Some)
        }
        "song-region-delete" => app.song_region_delete().map(Some),
        // Duplicate = copy + ripple insert after the region (Ableton's
        // Duplicate Time). It reads the region itself, so no clipboard.
        "song-region-duplicate" => app.song_region_duplicate().map(Some),
        _ => Err(format!("unknown region clipboard command: {name}")),
    }
}

const REGION_CLIPBOARD_COMMANDS: &[&str] = &[
    "song-region-copy",
    "song-region-paste",
    "song-region-delete",
    "song-region-duplicate",
];

pub(super) fn handle(
    name: &str,
    payload: Value,
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    if REGION_CLIPBOARD_COMMANDS.contains(&name) {
        match run_region_clipboard(name, &payload, app, ctx) {
            Ok(Some(status)) => {
                app.song_edit_error = None;
                editor.handle_host_event(HostEvent::Status(status));
            }
            Ok(None) => {}
            Err(error) => {
                app.song_edit_error = Some(error.clone());
                editor.handle_host_event(HostEvent::Error(format!("{name} failed: {error}")));
            }
        }
        return;
    }
    if TRANSPORT_COMMANDS.contains(&name) {
        match run_transport(name, &payload, app, ctx) {
            Ok(Some(status)) => editor.handle_host_event(HostEvent::Status(status)),
            Ok(None) => {}
            Err(error) => {
                editor.handle_host_event(HostEvent::Error(format!("{name} failed: {error}")))
            }
        }
        return;
    }
    let result = run(name, &payload, app).map(|status| (!status.is_empty()).then_some(status));
    // Showing a lane edits nothing: a rejected edit's banner stays.
    if matches!(name, "automation-show" | "automation-restore" | "automation-release" | "automation-pick") {
        match result {
            Ok(Some(status)) => editor.handle_host_event(HostEvent::Status(status)),
            Ok(None) => {}
            Err(error) => {
                editor.handle_host_event(HostEvent::Error(format!("{name} failed: {error}")))
            }
        }
        return;
    }
    song_edit_landed(app, editor, ctx, name, result);
}

/// After a song edit landed (`run`'s primitives, the arrangement kinds'
/// setters): a success clears the latched rejection and resyncs the piano
/// roll's clip-shaped surfaces, showing `status` when there is one; a
/// failure is latched for `song.edit-error`.
pub(super) fn song_edit_landed(
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &LoopCtx<'_>,
    name: &str,
    result: Result<Option<String>, String>,
) {
    match result {
        Ok(status) => {
            // A successful edit clears the latched rejection so the
            // arrangement banner disappears.
            app.song_edit_error = None;
            // Every command here can move the pinned clip's span and offset
            // without moving the FOCUS itself (a clip resize/move/region
            // edit): resync the current track. These are one-shot edits, so
            // an unconditional resync is cheap.
            ctx.shared.ui_invalidations.push(UiInvalidation::PianoRoll {
                track: ctx.shared.current_track.load(Ordering::Relaxed),
                change: PianoRollInvalidation::Items,
            });
            if let Some(status) = status {
                editor.handle_host_event(HostEvent::Status(status));
            }
        }
        Err(error) => {
            // Latch the rejection for song.edit-error: the step tile
            // hides the status line, so the arrangement view surfaces it.
            app.song_edit_error = Some(error.clone());
            editor.handle_host_event(HostEvent::Error(format!("{name} failed: {error}")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value_map(fields: Vec<(&str, Value)>) -> Value {
        let mut map = HashMap::new();
        for (key, value) in fields {
            map.insert(key.to_string(), Rc::new(RefCell::new(value)));
        }
        Value::Map(map)
    }

    fn pair(track: f64, pattern: f64) -> Value {
        Value::List(vec![
            Rc::new(RefCell::new(Value::Number(track))),
            Rc::new(RefCell::new(Value::Number(pattern))),
        ])
    }

    #[test]
    fn override_entries_parse_from_pairs_and_maps() {
        assert_eq!(
            parse_override(&pair(1.0, 3.0)).unwrap(),
            ProjectSongTrackOverride::new(1, Some(3))
        );
        assert_eq!(
            parse_override(&value_map(vec![
                ("track", Value::Number(2.0)),
                ("pattern-id", Value::Number(5.0)),
            ]))
            .unwrap(),
            ProjectSongTrackOverride::new(2, Some(5))
        );
        assert!(parse_override(&pair(-1.0, 3.0)).is_err());
        // Pattern id 0 and nil both mean explicit-empty (the track plays
        // nothing for the row).
        assert_eq!(
            parse_override(&pair(1.0, 0.0)).unwrap(),
            ProjectSongTrackOverride::new(1, None)
        );
        assert_eq!(
            parse_override(&Value::List(vec![
                Rc::new(RefCell::new(Value::Number(1.0))),
                Rc::new(RefCell::new(Value::Nil)),
            ]))
            .unwrap(),
            ProjectSongTrackOverride::new(1, None)
        );
        assert!(parse_override(&pair(1.0, -2.0)).is_err());
        assert!(parse_override(&pair(1.0, 1.5)).is_err());
        assert!(parse_override(&Value::Number(3.0)).is_err());
    }

    #[test]
    fn row_specs_parse_with_fractional_beats() {
        let row = value_map(vec![
            ("start-beat", Value::Number(47.5)),
            ("scene", Value::Number(2.0)),
            (
                "overrides",
                Value::List(vec![Rc::new(RefCell::new(pair(0.0, 3.0)))]),
            ),
        ]);
        let spec = parse_row_spec(&row).unwrap();
        assert_eq!(spec.start_beat, 47.5);
        assert_eq!(spec.scene, 2);
        assert_eq!(
            spec.overrides,
            vec![ProjectSongTrackOverride::new(0, Some(3))]
        );

        let missing_scene = value_map(vec![("start-beat", Value::Number(0.0))]);
        assert!(parse_row_spec(&missing_scene).is_err());
    }
}
