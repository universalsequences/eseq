//! Host commands for pre-instrument sequencer devices
//! (`docs/sequencer-devices-spec.md`).

use crate::*;
use sequencer::sequencer::{
    NoteCombineMode, SequencerChainMode, SequencerOutputTarget, SequencerPitchQuantize,
    SequencerResetMode,
};

pub(super) const COMMANDS: &[&str] = &[
    "add-sequencer-device",
    "remove-sequencer-device",
    "move-sequencer-device",
    "set-sequencer-device-mode",
    "set-sequencer-device-quantize",
    "set-sequencer-device-reset",
    "set-sequencer-device-enabled",
    "set-sequencer-device-route",
    "set-sequencer-device-param",
    "set-sequencer-device-plock",
    "clear-sequencer-device-plock",
];

fn payload_usize(payload: &Value, key: &str) -> Option<usize> {
    match payload {
        Value::Map(map) => match &*map.get(key)?.borrow() {
            Value::Number(n) if *n >= 0.0 => Some(n.round() as usize),
            _ => None,
        },
        _ => None,
    }
}

fn payload_f32(payload: &Value, key: &str) -> Option<f32> {
    match payload {
        Value::Map(map) => match &*map.get(key)?.borrow() {
            Value::Number(n) if n.is_finite() => Some(*n as f32),
            _ => None,
        },
        _ => None,
    }
}

fn payload_bool(payload: &Value, key: &str) -> Option<bool> {
    match payload {
        Value::Map(map) => match &*map.get(key)?.borrow() {
            Value::Bool(b) => Some(*b),
            Value::Number(n) => Some(*n > 0.5),
            _ => None,
        },
        _ => None,
    }
}

fn payload_string(payload: &Value, key: &str) -> Option<String> {
    match payload {
        Value::Map(map) => match &*map.get(key)?.borrow() {
            Value::String(s) => Some(s.clone()),
            Value::Keyword(s) | Value::Symbol(s) => Some(s.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn target_steps(payload: &Value, ctx: &LoopCtx<'_>) -> Vec<usize> {
    if let Some(step) = payload_usize(payload, "step") {
        return vec![step];
    }
    let mut steps: Vec<usize> = ctx
        .shared
        .selected_steps
        .lock()
        .unwrap()
        .iter()
        .copied()
        .collect();
    steps.sort_unstable();
    steps
}

/// Parse a target label or canonical key from UI dropdowns into a [`SequencerOutputTarget`].
pub(crate) fn parse_sequencer_output_target(raw: &str) -> Option<SequencerOutputTarget> {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "off" | "none" => Some(SequencerOutputTarget::Off),
        "trigger" | "trig" => Some(SequencerOutputTarget::Trigger),
        "gate" => Some(SequencerOutputTarget::Gate),
        "velocity" | "vel" => Some(SequencerOutputTarget::Velocity),
        "duration" | "dur" => Some(SequencerOutputTarget::Duration),
        "note" | "note:add" | "note (+step)" | "note add" => Some(SequencerOutputTarget::Note {
            mode: NoteCombineMode::Add,
        }),
        "note:replace" | "note (abs)" | "note replace" => Some(SequencerOutputTarget::Note {
            mode: NoteCombineMode::Replace,
        }),
        "chord tone" | "chord-tone" | "chord_tone" | "note:chord-tone" | "chord" => {
            Some(SequencerOutputTarget::Note {
                mode: NoteCombineMode::ChordTone,
            })
        }
        other => {
            if let Some(rest) = other
                .strip_prefix("mod ")
                .or_else(|| other.strip_prefix("mod:"))
                .or_else(|| other.strip_prefix("mod"))
            {
                let n: usize = rest.trim().parse().ok()?;
                if (1..=sequencer::sequencer::EXT_MOD_INPUT_COUNT).contains(&n) {
                    return Some(SequencerOutputTarget::ModLane { lane: (n - 1) as u8 });
                }
            }
            if let Some(rest) = other
                .strip_prefix("macro ")
                .or_else(|| other.strip_prefix("macro:"))
                .or_else(|| other.strip_prefix("macro"))
            {
                let n: usize = rest.trim().parse().ok()?;
                if (1..=sequencer::sequencer::RACK_MACRO_COUNT).contains(&n) {
                    return Some(SequencerOutputTarget::RackMacro {
                        macro_id: (n - 1) as u8,
                    });
                }
            }
            None
        }
    }
}

pub(super) fn handle(
    name: &str,
    payload: Value,
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    let track = payload_usize(&payload, "track")
        .unwrap_or_else(|| ctx.shared.current_track.load(Ordering::Relaxed));
    let outcome: Result<(), String> = match name {
        "add-sequencer-device" => {
            let Some(dev_name) = payload_string(&payload, "name") else {
                editor.handle_host_event(HostEvent::Error(
                    "add-sequencer-device requires :name".to_string(),
                ));
                return;
            };
            let res = app.add_dgen_sequencer_device_sync(track, &dev_name).map(|_| ());
            if res.is_ok() {
                if let Some(track_id) = app.track_registry.id_at(track) {
                    let _ = editor.runtime_mut().eval_str(&format!(
                        "(eseq.effects.state/rack-panel-open-seq-for-track-id \"{}\" true)",
                        track_id.0
                    ));
                }
            }
            res
        }
        "remove-sequencer-device" => {
            let Some(slot) = payload_usize(&payload, "slot") else {
                return;
            };
            let res = app.remove_sequencer_device(track, slot);
            if res.is_ok() {
                let mut held = ctx.shared.active_delete_target.lock().unwrap();
                if matches!(
                    *held,
                    Some(ActiveDeleteTarget::SequencerDevice {
                        track: target_track,
                        ..
                    }) if target_track == track
                ) {
                    *held = None;
                    bump_delete_target_version(&ctx.shared.active_delete_target_version);
                }
            }
            res
        }
        "move-sequencer-device" => {
            let (Some(from), Some(to)) = (
                payload_usize(&payload, "from"),
                payload_usize(&payload, "to"),
            ) else {
                return;
            };
            app.move_sequencer_device(track, from, to)
        }
        "set-sequencer-device-mode" => {
            let (Some(slot), Some(raw_mode)) = (
                payload_usize(&payload, "slot"),
                payload_string(&payload, "mode"),
            ) else {
                return;
            };
            match SequencerChainMode::from_label(&raw_mode) {
                Some(mode) => app.set_sequencer_device_mode(track, slot, mode),
                None => Err(format!("Unknown sequencer mode '{raw_mode}'")),
            }
        }
        "set-sequencer-device-quantize" => {
            let (Some(slot), Some(raw_quant)) = (
                payload_usize(&payload, "slot"),
                payload_string(&payload, "quantize"),
            ) else {
                return;
            };
            match SequencerPitchQuantize::from_label(&raw_quant) {
                Some(q) => app.set_sequencer_device_quantize(track, slot, q),
                None => Err(format!("Unknown sequencer quantize mode '{raw_quant}'")),
            }
        }
        "set-sequencer-device-reset" => {
            let (Some(slot), Some(raw_reset)) = (
                payload_usize(&payload, "slot"),
                payload_string(&payload, "reset"),
            ) else {
                return;
            };
            match SequencerResetMode::from_label(&raw_reset) {
                Some(r) => app.set_sequencer_device_reset_mode(track, slot, r),
                None => Err(format!("Unknown sequencer reset mode '{raw_reset}'")),
            }
        }
        "set-sequencer-device-enabled" => {
            let (Some(slot), Some(enabled)) = (
                payload_usize(&payload, "slot"),
                payload_bool(&payload, "enabled"),
            ) else {
                return;
            };
            app.set_sequencer_device_enabled(track, slot, enabled)
        }
        "set-sequencer-device-route" => {
            let (Some(slot), Some(mod_slot), Some(raw_target)) = (
                payload_usize(&payload, "slot"),
                payload_usize(&payload, "mod-slot"),
                payload_string(&payload, "target"),
            ) else {
                return;
            };
            match parse_sequencer_output_target(&raw_target) {
                Some(target) => app.set_sequencer_device_output_route(track, slot, mod_slot, target),
                None => Err(format!("Unknown sequencer output target '{raw_target}'")),
            }
        }
        "set-sequencer-device-param" => {
            let (Some(slot), Some(param_idx), Some(value)) = (
                payload_usize(&payload, "slot"),
                payload_usize(&payload, "param-idx"),
                payload_f32(&payload, "value"),
            ) else {
                return;
            };
            app.set_sequencer_device_param(track, slot, param_idx, value)
        }
        "set-sequencer-device-plock" => {
            let (Some(slot), Some(param_idx), Some(value)) = (
                payload_usize(&payload, "slot"),
                payload_usize(&payload, "param-idx"),
                payload_f32(&payload, "value"),
            ) else {
                return;
            };
            let steps = target_steps(&payload, ctx);
            let mut result = Ok(());
            for step in steps {
                if let Err(err) =
                    app.set_sequencer_device_param_plock(track, slot, step, param_idx, value)
                {
                    result = Err(err);
                    break;
                }
            }
            result
        }
        "clear-sequencer-device-plock" => {
            let (Some(slot), Some(param_idx)) = (
                payload_usize(&payload, "slot"),
                payload_usize(&payload, "param-idx"),
            ) else {
                return;
            };
            let steps = target_steps(&payload, ctx);
            let mut result = Ok(());
            for step in steps {
                if let Err(err) =
                    app.clear_sequencer_device_param_plock(track, slot, step, param_idx)
                {
                    result = Err(err);
                    break;
                }
            }
            result
        }
        _ => Ok(()),
    };

    match outcome {
        Ok(()) => {
            ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
            ctx.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
        }
        Err(err) => {
            editor.handle_host_event(HostEvent::Error(err));
        }
    }
}
