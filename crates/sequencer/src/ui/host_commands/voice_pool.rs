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
//! Each is one undo step; one that changes nothing leaves no entry.

use crate::*;

pub(crate) const COMMANDS: &[&str] = &["voice-pool-ensure", "combo-ensure", "combo-remove"];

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
        other => Err(format!("unknown voice pool command {other}")),
    }
}
