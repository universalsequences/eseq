//! The slice voice pool's project edits from Lisp (docs/voice-pool-spec.md
//! §3). Structure only: playing into a combo, holding voices and setting
//! strips are natives on the shared pool table
//! (`sequencer::lisp_host::register_voice_pool_natives`).
//!
//! - `voice-pool-ensure` `{:size n [:owner instance-id] [:steal
//!   "oldest"|"quietest"]}`: grow the pool to `n` hidden audio tracks (the
//!   instance owns the new ones when given) and set the steal policy
//! - `combo-ensure` `{:name s [:owner instance-id]}`: the combo of that
//!   name, created with its submix bus when there is none
//! - `combo-remove` `{:id n | :name s}`: remove a combo and its bus
//!
//!
//! Saved values (docs/combo-values-spec.md §3). `:combo` is a combo's id or
//! name, a `ref` a value's name or `"#hash"`:
//!
//! - `combo-save` `{:combo c [:name s]}`: save what the combo is playing
//!   as a combo value; `{:chops (...) [:name s] [:combo c]}`: save one
//!   from data, each chop `{:voice k :chop chop-or-ref [:mute b] [:level
//!   n]}`. The combo then refers to the value
//! - `combo-recall` `{:combo c :value ref}`: give the combo the value's
//!   strips and make it refer to the value
//! - `combo-launch` `{:combo c :value ref [:dur beats] [:fade ms | (in
//!   out)]}`: recall the value into the combo and fire every one of its
//!   chops once, now (docs/combo-recording-spec.md)
//! - `combo-lane-delete` `{:ids (n …)}` / `{:id n}`: delete recorded combo
//!   regions of the arrangement; `combo-lane-clear` `{:start b :end b
//!   [:combo c | :track t]}`: clear a span of them
//! - `combo-name` `{:value ref :name s}`: point a name at a saved combo
//! - `combo-forget` `{:value ref}`: un-point a name, or remove a `#hash`
//! - `chop-save` `{:chop chop [:name s]}`, `chop-forget` `{:value ref}`
//! - `combo-values-prune` `{}`: drop the values nothing reaches
//!
//! Each is one undo step; one that changes nothing leaves no entry.

use crate::*;
use sequencer::app::combo_values::{ChopSource, ChopSpec, ComboChopSpec};
use sequencer::combo_values::ValueRef;

pub(crate) const COMMANDS: &[&str] = &[
    "voice-pool-ensure",
    "combo-ensure",
    "combo-remove",
    "combo-save",
    "combo-recall",
    "combo-launch",
    "combo-lane-delete",
    "combo-lane-clear",
    "combo-name",
    "combo-forget",
    "chop-save",
    "chop-forget",
    "combo-values-prune",
];

fn field(payload: &Value, key: &str) -> Option<Value> {
    match payload {
        Value::Map(map) => map.get(key).map(|cell| cell.borrow().clone()).filter(|value| !matches!(value, Value::Nil)),
        _ => None,
    }
}

fn number(payload: &Value, key: &str) -> Option<f64> {
    match field(payload, key) {
        Some(Value::Number(number)) if number.is_finite() => Some(number),
        _ => None,
    }
}

/// The combo a payload's `:combo` names: an id, or a name.
fn combo_field(payload: &Value, app: &app::App) -> Result<Option<u64>, String> {
    match field(payload, "combo") {
        None => Ok(None),
        Some(Value::Number(id)) if id >= 1.0 && id.fract() == 0.0 => Ok(Some(id as u64)),
        Some(Value::String(name) | Value::Keyword(name) | Value::Symbol(name)) => {
            let name = name.trim_start_matches(':').trim();
            app.combo_named(name).map(|combo| Some(combo.id)).ok_or_else(|| format!("no combo \"{name}\""))
        }
        Some(_) => Err(":combo is a combo's id or name".to_string()),
    }
}

fn value_ref(value: &Value) -> Result<ValueRef, String> {
    match value {
        Value::String(reference) | Value::Keyword(reference) | Value::Symbol(reference) => {
            ValueRef::parse(reference.trim_start_matches(':'))
        }
        _ => Err("expected a name or a \"#hash\"".to_string()),
    }
}

fn value_field(payload: &Value) -> Result<ValueRef, String> {
    value_ref(&field(payload, "value").ok_or("expected a :value (a name or a \"#hash\")")?)
}

/// A chop as `eseq.chop` makes it: `{:track :clip :offset :len [:rate
/// :pitch :gain]}`.
fn chop_spec(chop: &Value) -> Result<ChopSpec, String> {
    let need = |key: &str| number(chop, key).ok_or_else(|| format!("a chop needs a :{key}"));
    let (track, clip) = (need("track")?, need("clip")?);
    if track < 0.0 || clip < 1.0 {
        return Err("a chop's :track is a track index and its :clip a clip id".to_string());
    }
    Ok(ChopSpec {
        track: track as usize,
        clip: clip as u64,
        offset: number(chop, "offset").unwrap_or(0.0),
        len: need("len")?,
        rate: number(chop, "rate").unwrap_or(1.0) as f32,
        pitch: number(chop, "pitch").unwrap_or(0.0) as f32,
        gain: number(chop, "gain").unwrap_or(1.0) as f32,
    })
}

fn voice_key(value: Option<Value>) -> Result<String, String> {
    match value {
        Some(Value::Number(number)) if number.fract() == 0.0 => Ok(format!("{}", number as i64)),
        Some(Value::String(key) | Value::Keyword(key) | Value::Symbol(key)) if !key.trim_start_matches(':').is_empty() => {
            Ok(key.trim_start_matches(':').to_string())
        }
        _ => Err("each chop needs a :voice (a keyword, string or whole number)".to_string()),
    }
}

/// `combo-save`'s `:chops`: each `{:voice k :chop chop-or-ref [:mute b]
/// [:level n]}`. The voice may also be the chop's own `:voice`.
fn combo_chop_specs(chops: &Value) -> Result<Vec<ComboChopSpec>, String> {
    let Value::List(items) = chops else {
        return Err(":chops is a list".to_string());
    };
    items
        .iter()
        .map(|item| {
            let item = item.borrow().clone();
            let chop = field(&item, "chop").ok_or("each of :chops needs a :chop")?;
            let voice = voice_key(field(&item, "voice").or_else(|| field(&chop, "voice")))?;
            let chop = match &chop {
                Value::Map(_) => ChopSource::Span(chop_spec(&chop).map_err(|error| format!("voice {voice}: {error}"))?),
                other => ChopSource::Saved(value_ref(other).map_err(|error| format!("voice {voice}: {error}"))?),
            };
            let mute = field(&item, "mute").is_some_and(|value| !matches!(value, Value::Bool(false)));
            Ok(ComboChopSpec { voice, chop, mute, level: number(&item, "level").map(|level| level as f32) })
        })
        .collect()
}

pub(super) fn handle(name: &str, payload: Value, app: &mut app::App, editor: &mut Editor, ctx: &mut LoopCtx<'_>) {
    let before = (app.tracks.len(), app.buses.len());
    match apply_voice_pool_command(name, &payload, app) {
        Ok(status) if status.is_empty() => {}
        Ok(status) => editor.handle_host_event(HostEvent::Status(status)),
        Err(error) => editor.handle_host_event(HostEvent::Error(format!("{name}: {error}"))),
    }
    // Voice tracks or combo buses came or went: republish the topology.
    if (app.tracks.len(), app.buses.len()) != before {
        super::drum_rack_v2::sync_after_rack_structure_change(app, editor, ctx, None);
    }
}

/// Apply one voice pool command and return its status line (empty when
/// nothing changed). Split from [`handle`] so tests and the headless
/// capture drive it without an event loop.
pub(crate) fn apply_voice_pool_command(name: &str, payload: &Value, app: &mut app::App) -> Result<String, String> {
    let owner = extract_usize_from_payload(payload, "owner").map(|id| id as u64);
    match name {
        "voice-pool-ensure" => {
            let size = extract_usize_from_payload(payload, "size").ok_or("expected a :size")?;
            let steal = match extract_string_from_payload(payload, "steal") {
                Some(name) => Some(
                    sequencer::audio_track::voice_pool::StealPolicy::parse(&name)
                        .ok_or_else(|| format!(":steal is \"oldest\" or \"quietest\", not \"{name}\""))?,
                ),
                None => None,
            };
            let before = app.pool_voice_tracks().len();
            let now = app.voice_pool_ensure_recorded(size, owner, steal)?;
            Ok(if now == before { String::new() } else { format!("Voice pool: {now} voices") })
        }
        "combo-ensure" => {
            let combo = extract_string_from_payload(payload, "name").ok_or("expected a :name")?;
            let existed = app.combo_named(combo.trim()).is_some();
            let id = app.combo_ensure_recorded(&combo, owner)?;
            Ok(if existed { String::new() } else { format!("Added combo {} ({id})", combo.trim()) })
        }
        "combo-remove" => {
            let id = match extract_usize_from_payload(payload, "id") {
                Some(id) => id as u64,
                None => {
                    let combo = extract_string_from_payload(payload, "name").ok_or("expected an :id or a :name")?;
                    app.combo_named(combo.trim()).map(|combo| combo.id).ok_or_else(|| format!("no combo \"{combo}\""))?
                }
            };
            app.combo_remove_recorded(id)?;
            Ok(format!("Removed combo {id}"))
        }
        "combo-save" => {
            let combo = combo_field(payload, app)?;
            let value_name = extract_string_from_payload(payload, "name");
            let saved = match (field(payload, "chops"), combo) {
                (Some(chops), bind) => app.combo_save_chops_recorded(bind, &combo_chop_specs(&chops)?, value_name.as_deref())?,
                (None, Some(combo)) => app.combo_save_recorded(combo, value_name.as_deref())?,
                (None, None) => return Err("expected a :combo to save what it plays, or :chops".to_string()),
            };
            Ok(if saved.changed { format!("Saved combo {} (#{})", saved.reference(), saved.hash) } else { String::new() })
        }
        "combo-recall" => {
            let combo = combo_field(payload, app)?.ok_or("expected a :combo")?;
            let reference = value_field(payload)?;
            let hash = app.combo_recall_recorded(combo, &reference)?;
            Ok(format!("Recalled combo {reference} (#{hash})"))
        }
        "combo-launch" => {
            let combo = combo_field(payload, app)?.ok_or("expected a :combo")?;
            let reference = value_field(payload)?;
            let mut launch = app::combo_lane::ComboLaunch { dur: number(payload, "dur"), ..Default::default() };
            let seconds = |value: &Value| match value {
                Value::Number(ms) if ms.is_finite() && *ms >= 0.0 => Ok((*ms / 1000.0) as f32),
                _ => Err(":fade is milliseconds, or (in out)".to_string()),
            };
            match field(payload, "fade") {
                None => {}
                Some(Value::List(pair)) if pair.len() == 2 => {
                    launch.fade_in = seconds(&pair[0].borrow())?;
                    launch.fade_out = seconds(&pair[1].borrow())?;
                }
                Some(fade) => {
                    launch.fade_in = seconds(&fade)?;
                    launch.fade_out = launch.fade_in;
                }
            }
            let (hash, fired) = app.combo_launch_recorded(combo, &reference, launch)?;
            Ok(format!("Launched combo {reference} (#{hash}): {fired} chop{}", if fired == 1 { "" } else { "s" }))
        }
        "combo-lane-delete" => {
            let mut ids: Vec<sequencer::sequencer::ClipId> = Vec::new();
            if let Some(Value::List(items)) = field(payload, "ids") {
                for item in &items {
                    match &*item.borrow() {
                        Value::Number(id) if *id >= 0.0 && id.fract() == 0.0 => ids.push(sequencer::sequencer::ClipId(*id as u64)),
                        _ => return Err(":ids is a list of region ids".to_string()),
                    }
                }
            }
            ids.extend(extract_usize_from_payload(payload, "id").map(|id| sequencer::sequencer::ClipId(id as u64)));
            if ids.is_empty() {
                return Err("expected :ids or an :id".to_string());
            }
            app.combo_regions_delete(&ids)?;
            Ok(format!("Deleted {} combo region{}", ids.len(), if ids.len() == 1 { "" } else { "s" }))
        }
        "combo-lane-clear" => {
            let start = number(payload, "start").ok_or("expected a :start beat")?;
            let end = number(payload, "end").ok_or("expected an :end beat")?;
            let target = match (combo_field(payload, app)?, extract_usize_from_payload(payload, "track")) {
                (Some(combo), _) => Some(sequencer::sequencer::ComboLaneTarget::Combo(combo)),
                (None, Some(track)) => Some(sequencer::sequencer::ComboLaneTarget::Track(
                    app.track_registry.id_at(track).ok_or_else(|| format!("there is no track {track}"))?.0,
                )),
                (None, None) => None,
            };
            app.combo_lane_clear(target, start, end)?;
            Ok(String::new())
        }
        "combo-name" => {
            let reference = value_field(payload)?;
            let value_name = extract_string_from_payload(payload, "name").ok_or("expected a :name")?;
            let hash = app.combo_value_name_recorded(&reference, &value_name)?;
            Ok(format!("Named combo #{hash} {}", value_name.trim()))
        }
        "combo-forget" => {
            let reference = value_field(payload)?;
            app.combo_value_forget_recorded(&reference)?;
            Ok(format!("Forgot combo {reference}"))
        }
        "chop-save" => {
            let chop = field(payload, "chop").ok_or("expected a :chop")?;
            let value_name = extract_string_from_payload(payload, "name");
            let saved = app.chop_save_recorded(&chop_spec(&chop)?, value_name.as_deref())?;
            Ok(if saved.changed { format!("Saved chop {} (#{})", saved.reference(), saved.hash) } else { String::new() })
        }
        "chop-forget" => {
            let reference = value_field(payload)?;
            app.chop_forget_recorded(&reference)?;
            Ok(format!("Forgot chop {reference}"))
        }
        "combo-values-prune" => {
            let dropped = app.combo_values_prune_recorded()?;
            Ok(if dropped == 0 { String::new() } else { format!("Pruned {dropped} saved values") })
        }
        other => Err(format!("unknown voice pool command {other}")),
    }
}
