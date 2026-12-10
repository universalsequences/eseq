use super::track_settings::SetValue;
use crate::host_kinds::{f, FieldKey};
use crate::*;

pub(super) const COMMANDS: &[&str] = &[
    "add-rack-sample-slot",
    "replace-rack-slot-sample",
    "delete-rack-slot",
    "use-rack-slot-only-in-bank",
    "purge-unused-rack-slots",
    "confirm-purge-unused-rack-slots",
    "add-rack-slot-effect",
    "insert-rack-slot-effect-before-slot",
    "delete-rack-slot-effect",
    "move-rack-slot-effect",
    "move-track-effect-to-rack-slot",
    "set-rack-slot-effect-param",
    "set-rack-slot-effect-plock",
    "set-rack-slot-effect-param-batch",
    "set-rack-slot-effect-plock-batch",
    "set-rack-slot-effect-param-option",
    "set-rack-slot-effect-plock-option",
    "group-track-to-instrument-rack",
    "add-rack-instrument-slot",
    "replace-rack-slot-instrument",
    "select-rack-slot",
    "set-rack-slot-gain",
    "set-rack-slot-pan",
    "set-rack-slot-mute",
    "set-rack-slot-solo",
    "set-rack-slot-enabled",
    "set-rack-enabled",
    "set-rack-slot-max-polyphony",
    "set-rack-slot-choke-group",
    "set-rack-slot-base-note",
    "set-rack-slot-param-plock",
    "set-rack-macro-value",
    "rename-rack-macro",
    "set-rack-macro-plock",
    "map-rack-macro-param",
    "unmap-rack-macro-param",
    "set-rack-macro-range",
    "set-rack-macro-curve",
    "set-rack-slot-instrument-param",
    "set-rack-slot-instrument-plock",
    "set-rack-slot-instrument-param-batch",
    "set-rack-slot-instrument-plock-batch",
    "toggle-rack-slot-instrument-param",
    "toggle-rack-slot-instrument-plock",
    "set-rack-slot-instrument-param-option",
    "set-rack-slot-instrument-plock-option",
    "set-rack-slot-instrument-key-lock",
    "set-rack-slot-instrument-key-lock-option",
    "set-rack-slot-instrument-key-lock-batch",
    "set-instrument-param-batch",
    "set-instrument-plock-batch",
    "set-instrument-key-lock-batch",
];

/// Set presentation defaults only at an explicit successful container load.
/// Editing mappings and switching tracks/scenes must preserve the user's view.
pub(crate) fn initialize_loaded_rack_view(app: &app::App, editor: &mut Editor, track: usize) {
    let Some(track_id) = app.track_registry.id_at(track) else { return; };
    let macros_only = {
        let racks = app.state.pattern.rack_tracks.lock().unwrap();
        let Some(rack) = racks.get(track).and_then(Option::as_ref) else { return; };
        rack.macros.iter().any(|rack_macro| {
            !rack_macro.name.trim().is_empty() && !rack_macro.mappings.is_empty()
        })
    };
    if let Err(error) = editor.runtime_mut().invoke_global(
        "eseq.effects.state/rack-panel-set-view",
        vec![Value::String(track_id.0.to_string()), Value::Bool(!macros_only),
            Value::Bool(macros_only), Value::Bool(!macros_only)],
    ) {
        editor.handle_host_event(HostEvent::Error(format!(
            "Could not initialize the loaded rack view: {error:?}"
        )));
    }
    let has_sequencers = app
        .state
        .pattern
        .sequencer_slots
        .lock()
        .unwrap()
        .get(track)
        .is_some_and(|slots| !slots.is_empty());
    if has_sequencers {
        let _ = editor.runtime_mut().invoke_global(
            "eseq.effects.state/rack-panel-open-seq-for-track-id",
            vec![Value::String(track_id.0.to_string()), Value::Bool(true)],
        );
    }
}

/// After a rack slot param edit landed (the rack knob commands, the host
/// kinds' rack slot params): mark the rack control snapshot dirty and
/// refresh what shows the param. A base edit (`plock` `None`) of a param
/// whose value redefines model data (`param_change_needs_fx_rebuild`: the
/// sampler's slice settings) bumps `ui_epoch`; a lock of one bumps the
/// epochs; anything else needs only the step p-lock rows on a lock's first
/// write (`RowSetChanged`): the panels bind the param, which the host kinds
/// push.
pub(super) fn rack_param_applied(
    ctx: &mut LoopCtx<'_>,
    rebuild: bool,
    plock: Option<RackPlockRowsSync>,
) {
    ctx.gesture.rack_control_snapshot_dirty = true;
    let shared = ctx.shared;
    match (rebuild, plock) {
        (true, None) => refresh_instrument_panel_reactive(&shared.ui_epoch),
        (true, Some(_)) => {
            shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
            shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
        }
        (false, rows) => refresh_rack_direct_param_reactive(
            rows.unwrap_or(RackPlockRowsSync::Unchanged),
            &shared.ui_epoch,
        ),
    }
}

/// A rack slot strip control: a rack slot device's kind field (`gain`,
/// `pan`, `muted`, `soloed`, `enabled`, `choke`, `base-note`, `voices`)
/// and the legacy `set-rack-slot-*` command it shares.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum StripControl {
    Gain,
    Pan,
    Mute,
    Solo,
    Enabled,
    Choke,
    BaseNote,
    Voices,
}

/// A strip control's value as a slot stores it.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum StripValue {
    Number(f32),
    Flag(bool),
    Integer(usize),
}

impl StripValue {
    /// The value as a number (a flag 1 or 0).
    pub(crate) fn number(self) -> f32 {
        match self {
            Self::Number(value) => value,
            Self::Flag(on) => f32::from(u8::from(on)),
            Self::Integer(value) => value as f32,
        }
    }

    /// Whether a script's `value` is this value (as given, before the
    /// value rule).
    pub(super) fn is(self, value: &Value) -> bool {
        match (self, value) {
            (Self::Flag(on), Value::Bool(given)) => on == *given,
            (Self::Flag(_), _) => false,
            (_, Value::Number(given)) => *given as f32 == self.number(),
            _ => false,
        }
    }
}

/// Each strip control's kind field.
const STRIP_CONTROL_FIELDS: [(StripControl, FieldKey); 8] = [
    (StripControl::Gain, f::DEVICE_GAIN),
    (StripControl::Pan, f::DEVICE_PAN),
    (StripControl::Mute, f::DEVICE_MUTED),
    (StripControl::Solo, f::DEVICE_SOLOED),
    (StripControl::Enabled, f::DEVICE_ENABLED),
    (StripControl::Choke, f::DEVICE_CHOKE),
    (StripControl::BaseNote, f::DEVICE_BASE_NOTE),
    (StripControl::Voices, f::DEVICE_VOICES),
];

impl StripControl {
    /// The control a `device` kind field names.
    pub(super) fn from_field(field: &str) -> Option<Self> {
        let found = STRIP_CONTROL_FIELDS.iter().find(|(_, key)| key.1 == field);
        found.map(|(control, _)| *control)
    }

    /// The control's `device` kind field name.
    pub(super) fn field(self) -> &'static str {
        let found = STRIP_CONTROL_FIELDS
            .iter()
            .find(|(control, _)| *control == self);
        found.map_or("", |(_, key)| key.1)
    }

    /// The rack slot param the control's value and p-locks use
    /// (`None`: enabled and the choke group, which take neither).
    pub(crate) fn param(self) -> Option<RackSlotParam> {
        match self {
            Self::Gain => Some(RackSlotParam::Gain),
            Self::Pan => Some(RackSlotParam::Pan),
            Self::Mute => Some(RackSlotParam::Mute),
            Self::Solo => Some(RackSlotParam::Solo),
            Self::BaseNote => Some(RackSlotParam::BaseNote),
            Self::Voices => Some(RackSlotParam::MaxPolyphony),
            Self::Enabled | Self::Choke => None,
        }
    }

    /// Whether a drag's `set!`s join one undo entry (the continuous
    /// controls); a flag or choke edit is an entry of its own.
    pub(super) fn drags(self) -> bool {
        matches!(self, Self::Gain | Self::Pan | Self::BaseNote | Self::Voices)
    }

    /// A script's value under the value rule: gain a number in 0–2, pan in
    /// −1–1, the base note in −48–48, the choke group an integer in 0–16
    /// (0: none), voices an integer in 1–16, the flags a bool.
    pub(super) fn parse(self, value: &SetValue<'_>) -> Result<StripValue, String> {
        Ok(match self {
            Self::Gain => StripValue::Number(value.number(0.0, 2.0)? as f32),
            Self::Pan => StripValue::Number(value.number(-1.0, 1.0)? as f32),
            Self::BaseNote => StripValue::Number(value.number(-48.0, 48.0)? as f32),
            Self::Mute | Self::Solo | Self::Enabled => StripValue::Flag(value.flag()?),
            Self::Choke => StripValue::Integer(value.integer(0, super::rack_kinds::CHOKE_GROUPS)?),
            Self::Voices => StripValue::Integer(value.integer(1, sequencer::audio::MAX_VOICES)?),
        })
    }

    /// The control's value as `slot` stores it (unclamped, so a stored value
    /// out of the value rule's range reads back as it is). `enabled` is what
    /// the slot says: pass a slot resolved through the playing scene
    /// (`SequencerState::resolved_live_rack_slot`, docs/rig-spec.md §3.2).
    pub(crate) fn read(self, slot: &sequencer::sequencer::RackSlotSnapshot) -> StripValue {
        match self {
            Self::Gain => StripValue::Number(slot.gain),
            Self::Pan => StripValue::Number(slot.pan),
            Self::Mute => StripValue::Flag(slot.mute),
            Self::Solo => StripValue::Flag(slot.solo),
            Self::Enabled => StripValue::Flag(slot.enabled),
            Self::Choke => StripValue::Integer(usize::from(slot.choke_group.unwrap_or(0))),
            Self::BaseNote => StripValue::Number(slot.instrument_base_note_offset),
            Self::Voices => StripValue::Integer(slot.max_polyphony),
        }
    }

    /// The legacy history command setting rack slot `slot_idx` of `track`
    /// to `value`; `None` for `enabled`, which is scene state written by
    /// `App::set_rack_slot_enabled_in_bank_recorded` (eseq-ka5t.12).
    pub(super) fn command(
        self,
        track: usize,
        slot_idx: usize,
        value: StripValue,
    ) -> Option<app::AppCommand> {
        let flag = value.number() > 0.5;
        Some(match self {
            Self::Gain => app::AppCommand::SetRackSlotGain {
                track,
                slot_idx,
                value: value.number(),
            },
            Self::Pan => app::AppCommand::SetRackSlotPan {
                track,
                slot_idx,
                value: value.number(),
            },
            Self::Mute => app::AppCommand::SetRackSlotMute {
                track,
                slot_idx,
                value: flag,
            },
            Self::Solo => app::AppCommand::SetRackSlotSolo {
                track,
                slot_idx,
                value: flag,
            },
            Self::Enabled => return None,
            Self::Choke => app::AppCommand::SetRackSlotChokeGroup {
                track,
                slot_idx,
                value: value.number() as u8,
            },
            Self::BaseNote => app::AppCommand::SetRackSlotBaseNoteOffset {
                track,
                slot_idx,
                value: value.number(),
            },
            Self::Voices => app::AppCommand::SetRackSlotMaxPolyphony {
                track,
                slot_idx,
                value: value.number() as usize,
            },
        })
    }
}

/// After a rack slot strip control's own value changed: republish the rack
/// control snapshot (else per-trigger panner pushes clobber the new value
/// with the stale snapshot's; the controls bind the slot device's display
/// fields, which the host kinds push); enabled bumps `fx_epoch` (the slot
/// header); voices need nothing (the slot device's `voices-display` is
/// bound).
pub(super) fn rack_slot_strip_applied(
    ctx: &mut LoopCtx<'_>,
    control: StripControl,
) {
    let shared = ctx.shared;
    match control {
        // The choke group: no snapshot republish (as the legacy command);
        // the slot device's `choke` is bound.
        StripControl::Choke => return,
        // The rack's "V" field binds the slot device's `voices-display`.
        StripControl::Voices => return,
        _ => {}
    }
    // The base note: no snapshot republish (as the legacy command).
    if !matches!(control, StripControl::BaseNote) {
        ctx.gesture.rack_control_snapshot_dirty = true;
    }
    if control == StripControl::Enabled {
        shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
    }
}

/// After a rack slot strip p-lock edit landed (`set-rack-slot-param-plock`,
/// the host kinds' `lock-strip!` / `unlock-strip!`): republish the rack
/// control snapshot and, when the shown step's p-lock rows changed
/// (`rows`), the step rows; mute and solo bump `fx_epoch` (the slot
/// header), while gain, pan, base note and polyphony bind the slot device's
/// display fields and must not bump it per drag event (eseq-lf72).
pub(super) fn rack_slot_plock_applied(
    ctx: &mut LoopCtx<'_>,
    param: RackSlotParam,
    rows: RackPlockRowsSync,
) {
    let shared = ctx.shared;
    ctx.gesture.rack_control_snapshot_dirty = true;
    refresh_rack_direct_param_reactive(rows, &shared.ui_epoch);
    if matches!(param, RackSlotParam::Mute | RackSlotParam::Solo) {
        shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
    }
}

/// A swap command's scope: `:all-banks true` (the slot menu's "Replace in
/// all banks"), else the viewed bank (`:bank-id`, else the playing scene's),
/// docs/rig-spec.md §4.
pub(super) fn swap_scope(payload: &Value) -> app::SwapScope {
    if extract_bool_from_payload(payload, "all-banks") {
        app::SwapScope::AllBanks
    } else {
        app::SwapScope::Bank(super::scene_banks::scene_bank_id(payload))
    }
}

/// "Kept Piano for banks A, B": the banks that kept the old device when a
/// swap inserted a new slot (`None`: nothing was kept).
pub(super) fn kept_banks_notice(app: &app::App, outcome: &app::SwapOutcome) -> Option<String> {
    if outcome.kept_banks.is_empty() {
        return None;
    }
    let banks = app.state.scene_banks();
    let labels: Vec<String> = outcome
        .kept_banks
        .iter()
        .filter_map(|id| banks.iter().position(|bank| bank.id == *id))
        .map(crate::state_values::scene_bank_auto_label)
        .collect();
    let name = if outcome.old_name.is_empty() {
        "the old device"
    } else {
        outcome.old_name.as_str()
    };
    let noun = if labels.len() == 1 { "bank" } else { "banks" };
    Some(format!("Kept {name} for {noun} {}", labels.join(", ")))
}

pub(super) fn show_kept_banks_notice(
    app: &app::App,
    editor: &mut Editor,
    outcome: &app::SwapOutcome,
) {
    if let Some(notice) = kept_banks_notice(app, outcome) {
        editor.show_toast(notice, eseqlisp::ToastKind::Success);
    }
}

/// The status line and notice after a slot swap to `what`.
fn report_swap(app: &app::App, editor: &mut Editor, outcome: &app::SwapOutcome, what: &str) {
    editor.handle_host_event(HostEvent::Status(format!(
        "Replaced rack layer {} with {what}",
        outcome.slot + 1
    )));
    show_kept_banks_notice(app, editor, outcome);
}

#[allow(clippy::too_many_lines)]
pub(super) fn handle(
    name: &str,
    payload: Value,
    mut app: &mut app::App,
    mut editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    let state = ctx.shared.state.clone();
    let current_track = ctx.shared.current_track.clone();
    let selected_steps = ctx.shared.selected_steps.clone();
    let ui_epoch = ctx.shared.ui_epoch.clone();
    let fx_epoch = ctx.shared.fx_epoch.clone();
    match name {
        "add-rack-sample-slot" => {
            let path_str = extract_path_from_payload(&payload);
            let track = extract_usize_from_payload(&payload, "track")
                .or_else(|| current_track_for_app(&mut app, &current_track));
            let preserve_browser_context =
                extract_bool_from_payload(&payload, "preserve-browser-context");
            match (track, path_str) {
                (Some(track), Some(path_str)) => {
                    if preserve_browser_context {
                        preserve_sample_browser_context_for_loaded_sample(
                            &mut editor,
                            &path_str,
                        );
                    }
                    let path = Path::new(&path_str);
                    // Always bank-scoped (docs/rig-spec.md §4 "add"): the new
                    // slot plays in the viewed bank (`:bank-id`, else the
                    // playing scene's) and is disabled in every other scene.
                    // `:only-here` (the pre-rev-3 per-pattern park) is still
                    // accepted from older callers (a local proto-rig package
                    // sends it) and ignored.
                    let bank = super::scene_banks::scene_bank_id(&payload);
                    match app.add_rack_sample_slot_in_bank_recorded(track, path, bank) {
                        Ok(slot_idx) => {
                            sync_after_instrument_track_apply(
                                &mut app,
                                &mut editor,
                                ctx.shared,
                                track,
                                &mut *ctx.track_names,
                            );
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Added rack layer {}",
                                slot_idx + 1
                            )));
                        }
                        Err(e) => {
                            if preserve_browser_context {
                                preserve_sample_browser_context_for_loaded_sample(
                                    &mut editor,
                                    "",
                                );
                            }
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Error adding rack layer: {e}"
                            )));
                        }
                    }
                }
                _ => {
                    editor.handle_host_event(HostEvent::Status(
                        "Rack layer is missing a track or sample path".to_string(),
                    ));
                }
            }
        }
        "replace-rack-slot-sample" => {
            let path_str = extract_path_from_payload(&payload);
            let track = extract_usize_from_payload(&payload, "track")
                .or_else(|| current_track_for_app(&mut app, &current_track));
            let slot = extract_usize_from_payload(&payload, "slot");
            let preserve_browser_context =
                extract_bool_from_payload(&payload, "preserve-browser-context");
            match (track, slot, path_str) {
                (Some(track), Some(slot), Some(path_str)) => {
                    if preserve_browser_context {
                        preserve_sample_browser_context_for_loaded_sample(
                            &mut editor,
                            &path_str,
                        );
                    }
                    // A sample onto a sampler slot is content (that pattern's
                    // sample); onto a synth slot it is a new device, replaced
                    // for the viewed bank (docs/rig-spec.md §4).
                    let scope = swap_scope(&payload);
                    match app.swap_rack_slot_to_sample(track, slot, Path::new(&path_str), scope) {
                        Ok(outcome) => {
                            register_waveform_sample(Path::new(&path_str));
                            reset_sampler_waveform_view(&mut editor);
                            sync_after_instrument_track_apply(
                                &mut app,
                                &mut editor,
                                ctx.shared,
                                track,
                                &mut *ctx.track_names,
                            );
                            fx_epoch.fetch_add(1, Ordering::Relaxed);
                            report_swap(&app, &mut editor, &outcome, "sample");
                        }
                        Err(error) => {
                            if preserve_browser_context {
                                preserve_sample_browser_context_for_loaded_sample(
                                    &mut editor,
                                    "",
                                );
                            }
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Error replacing rack layer: {error}"
                            )));
                        }
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Rack layer replacement is missing a track, slot, or sample path"
                        .to_string(),
                )),
            }
        }
        "use-rack-slot-only-in-bank" => {
            // "Use only this in bank X" (docs/rig-spec.md §4 recall).
            let track = extract_usize_from_payload(&payload, "track")
                .or_else(|| current_track_for_app(&mut app, &current_track));
            let slot = extract_usize_from_payload(&payload, "slot");
            let bank = super::scene_banks::scene_bank_id(&payload);
            match (track, slot) {
                (Some(track), Some(slot)) => {
                    match app.use_only_rack_slot_in_bank_recorded(track, slot, bank) {
                        Ok(_) => {
                            fx_epoch.fetch_add(1, Ordering::Relaxed);
                            refresh_instrument_panel_reactive(&ui_epoch);
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Rack layer {} is the only one playing in this bank",
                                slot + 1
                            )));
                        }
                        Err(error) => editor.handle_host_event(HostEvent::Status(format!(
                            "Could not switch the rack layers: {error}"
                        ))),
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Use-only is missing a track or layer".to_string(),
                )),
            }
        }
        "confirm-purge-unused-rack-slots" => {
            // The confirmation names exactly the slots the purge deletes
            // (the host's list), docs/rig-spec.md §4 purge.
            let track = extract_usize_from_payload(&payload, "track")
                .or_else(|| current_track_for_app(&mut app, &current_track));
            let Some(track) = track else {
                editor.handle_host_event(HostEvent::Status("Purge is missing a track".to_string()));
                return;
            };
            let unused = app.unused_rack_slot_names(track);
            if unused.is_empty() {
                editor.handle_host_event(HostEvent::Status("No unused rack layers".to_string()));
                return;
            }
            let names = unused
                .iter()
                .map(|(slot, name)| format!("{} {name}", slot + 1))
                .collect::<Vec<_>>()
                .join(", ");
            let message = escape_lisp_string(&format!(
                "Delete unused layers (no scene plays them): {names}?"
            ));
            if let Err(error) = editor.runtime_mut().eval_str(&format!(
                "(eseq.file-dialogs/open-confirm \"{message}\" \
                 (lambda () (host-command \"purge-unused-rack-slots\" (dict :track {track}))))"
            )) {
                editor.handle_host_event(HostEvent::Status(format!(
                    "Could not ask to purge: {error:?}"
                )));
            }
        }
        "purge-unused-rack-slots" => {
            // Deletes the slots no scene enables (docs/rig-spec.md §4
            // purge); the panel confirms first, naming them.
            let track = extract_usize_from_payload(&payload, "track")
                .or_else(|| current_track_for_app(&mut app, &current_track));
            match track {
                Some(track) => match app.purge_unused_rack_slots_recorded(track) {
                    Ok(purged) => {
                        refresh_instrument_panel_reactive(&ui_epoch);
                        fx_epoch.fetch_add(1, Ordering::Relaxed);
                        editor.handle_host_event(HostEvent::Status(match purged.len() {
                            0 => "No unused rack layers".to_string(),
                            1 => "Deleted 1 unused rack layer".to_string(),
                            n => format!("Deleted {n} unused rack layers"),
                        }));
                    }
                    Err(error) => editor.handle_host_event(HostEvent::Status(format!(
                        "Could not purge rack layers: {error}"
                    ))),
                },
                None => editor.handle_host_event(HostEvent::Status(
                    "Purge is missing a track".to_string(),
                )),
            }
        }
        "delete-rack-slot" => {
            let track = extract_usize_from_payload(&payload, "track")
                .or_else(|| current_track_for_app(&mut app, &current_track));
            let slot_idx = extract_usize_from_payload(&payload, "slot");
            match (track, slot_idx) {
                (Some(track), Some(slot_idx)) => {
                    match app.apply_recorded_instrument_binding_mutation(
                        track,
                        "Delete rack layer",
                        // The slots after it keep their identities, process
                        // targets and macro mappings, so nothing that named
                        // a later slot passes to its neighbour.
                        |app| app.delete_rack_slot_with_identity(track, slot_idx),
                    ) {
                        Ok(()) => {
                            refresh_instrument_panel_reactive(&ui_epoch);
                            fx_epoch.fetch_add(1, Ordering::Relaxed);
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Deleted rack layer {}",
                                slot_idx + 1
                            )));
                        }
                        Err(error) => {
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Error deleting rack layer: {error}"
                            )));
                        }
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Rack layer deletion is missing a track or layer".to_string(),
                )),
            }
        }
        "add-rack-slot-effect" => {
            let track = extract_usize_from_payload(&payload, "track");
            let rack_slot = extract_usize_from_payload(&payload, "rack-slot");
            let name = extract_string_from_payload(&payload, "name");
            let builtin = extract_bool_from_payload(&payload, "builtin");
            match (track, rack_slot, name) {
                (Some(track), Some(rack_slot), Some(name)) => {
                    let is_builtin = builtin || sequencer::effects::is_builtin_effect(&name);
                    let result = app.apply_recorded_rack_effect_chain_mutation(
                        track,
                        rack_slot,
                        "Add rack-slot effect",
                        |app| if is_builtin {
                            app.add_builtin_rack_slot_effect_sync(track, rack_slot, &name)
                        } else {
                            app.add_rack_slot_effect_sync(track, rack_slot, &name)
                        },
                    );
                    match result {
                        Ok(_) => {
                            refresh_instrument_panel_reactive(&ui_epoch);
                            fx_epoch.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(error) => editor.handle_host_event(HostEvent::Status(
                            format!("Error adding rack-slot effect: {error}"),
                        )),
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Rack-slot effect drop is incomplete".to_string(),
                )),
            }
        }
        "insert-rack-slot-effect-before-slot" => {
            let track = extract_usize_from_payload(&payload, "track");
            let rack_slot = extract_usize_from_payload(&payload, "rack-slot");
            let target_slot = extract_usize_from_payload(&payload, "slot");
            let name = extract_string_from_payload(&payload, "name");
            let builtin = extract_bool_from_payload(&payload, "builtin");
            match (track, rack_slot, target_slot, name) {
                (Some(track), Some(rack_slot), Some(target_slot), Some(name)) => {
                    let result = app.apply_recorded_rack_effect_chain_mutation(
                        track,
                        rack_slot,
                        "Insert rack-slot effect",
                        |app| if builtin {
                            app.insert_builtin_rack_slot_effect_before_slot_sync(
                                track,
                                rack_slot,
                                target_slot,
                                &name,
                            )
                        } else {
                            app.insert_rack_slot_effect_before_slot_sync(
                                track,
                                rack_slot,
                                target_slot,
                                &name,
                            )
                        },
                    );
                    match result {
                        Ok(_) => {
                            refresh_instrument_panel_reactive(&ui_epoch);
                            fx_epoch.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(error) => editor.handle_host_event(HostEvent::Status(
                            format!("Error inserting rack-slot effect: {error}"),
                        )),
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Rack-slot effect insert is incomplete".to_string(),
                )),
            }
        }
        "delete-rack-slot-effect" => {
            let track = extract_usize_from_payload(&payload, "track");
            let rack_slot = extract_usize_from_payload(&payload, "rack-slot");
            let effect_slot = extract_usize_from_payload(&payload, "effect-slot");
            match (track, rack_slot, effect_slot) {
                (Some(track), Some(rack_slot), Some(effect_slot)) => match app
                    .apply_recorded_rack_effect_chain_mutation(
                        track,
                        rack_slot,
                        "Delete rack-slot effect",
                        |app| app.delete_rack_slot_effect_slot(
                            track, rack_slot, effect_slot,
                        ),
                    )
                {
                    Ok(()) => {
                        refresh_instrument_panel_reactive(&ui_epoch);
                        fx_epoch.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(error) => editor.handle_host_event(HostEvent::Status(format!(
                        "Error deleting rack-slot effect: {error}"
                    ))),
                },
                _ => editor.handle_host_event(HostEvent::Status(
                    "Rack-slot effect deletion is incomplete".to_string(),
                )),
            }
        }
        "move-rack-slot-effect" => {
            let track = extract_usize_from_payload(&payload, "track");
            let rack_slot = extract_usize_from_payload(&payload, "rack-slot");
            let source_slot = extract_usize_from_payload(&payload, "source-slot");
            let requested_target = extract_usize_from_payload(&payload, "target-slot");
            let position = extract_string_from_payload(&payload, "position");
            match (track, rack_slot, source_slot) {
                (Some(track), Some(rack_slot), Some(source_slot)) => {
                    let target_slot = if position.as_deref() == Some("append") {
                        rack_slot_snapshot_for_host(&state, track, rack_slot).and_then(
                            |slot| {
                                slot.effect_slots
                                    .iter()
                                    .rposition(|effect| effect.node_id != 0)
                            },
                        )
                    } else {
                        requested_target.map(|target| {
                            if source_slot < target {
                                target.saturating_sub(1)
                            } else {
                                target
                            }
                        })
                    };
                    if let Some(target_slot) = target_slot {
                        match app.apply_recorded_rack_effect_chain_mutation(
                            track,
                            rack_slot,
                            "Move rack-slot effect",
                            |app| app.move_rack_slot_effect_slot_sync(
                                track,
                                rack_slot,
                                source_slot,
                                target_slot,
                            ),
                        ) {
                            Ok(()) => {
                                refresh_instrument_panel_reactive(&ui_epoch);
                                fx_epoch.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(error) => editor.handle_host_event(HostEvent::Status(
                                format!("Error moving rack-slot effect: {error}"),
                            )),
                        }
                    } else {
                        editor.handle_host_event(HostEvent::Status(
                            "Rack-slot FX move is missing a destination".to_string(),
                        ));
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Rack-slot effect move is missing its source".to_string(),
                )),
            }
        }
        "move-track-effect-to-rack-slot" => {
            let track = extract_usize_from_payload(&payload, "track");
            let rack_slot = extract_usize_from_payload(&payload, "rack-slot");
            let source_slot = extract_usize_from_payload(&payload, "source-slot");
            // No target (or an "append" drop) lands at the end of the chain.
            let target_slot = if extract_string_from_payload(&payload, "position").as_deref()
                == Some("append")
            {
                None
            } else {
                extract_usize_from_payload(&payload, "target-slot")
            };
            match (track, rack_slot, source_slot) {
                (Some(track), Some(rack_slot), Some(source_slot)) => {
                    match app.move_track_effect_to_rack_slot_recorded(
                        track,
                        source_slot,
                        rack_slot,
                        target_slot,
                    ) {
                        Ok(_) => {
                            let rt = editor.runtime_mut();
                            rt.run_reactive_cycle();
                            editor.refresh_runtime_side_effects();
                            refresh_instrument_panel_reactive(&ui_epoch);
                            fx_epoch.fetch_add(1, Ordering::Relaxed);
                            editor.handle_host_event(HostEvent::Status(
                                "Moved effect into rack slot".to_string(),
                            ));
                        }
                        Err(error) => editor.handle_host_event(HostEvent::Status(format!(
                            "Error moving effect into rack slot: {error}"
                        ))),
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Effect move into a rack slot is missing its source".to_string(),
                )),
            }
        }
        "set-rack-slot-effect-param-batch" | "set-rack-slot-effect-plock-batch" => {
            let Value::Map(ref map) = payload else { return; };
            let (Some(track), Some(rack_slot), Some(effect_slot), Some(updates)) = (
                map_usize(map, "track"),
                map_usize(map, "rack-slot"),
                map_usize(map, "effect-slot"),
                map_param_updates(map),
            ) else {
                editor.handle_host_event(HostEvent::Error(
                    "Rack-slot effect parameter batch is incomplete".to_string(),
                ));
                return;
            };
            // Validate the entire batch before touching history, audio or print
            // latches. Do not silently apply just the valid part of a curve.
            let prepared = app.rack_slot_effect_snapshot(track, rack_slot).and_then(|slot| {
                let descriptor = slot.effect_descriptors.get(effect_slot)
                    .ok_or_else(|| "Rack-slot effect slot is out of range".to_string())?;
                updates.into_iter().map(|(param_idx, value)| {
                    let param = descriptor.params.get(param_idx)
                        .ok_or_else(|| "Rack-slot effect parameter is out of range".to_string())?;
                    if !value.is_finite()
                        || matches!(param.host_control, Some(sequencer::effects::HostControl::FxSidechain { .. }))
                        || sequencer::instruments::voice_modulator::is_envelope_source_param_value(
                            param.node_param_idx, value,
                        )
                    {
                        return Err("Unsupported rack-slot effect parameter value".to_string());
                    }
                    Ok((param_idx, param.clamp(value), param_change_needs_fx_rebuild(param)))
                }).collect::<Result<Vec<_>, String>>()
            });
            let updates = match prepared {
                Ok(updates) => updates,
                Err(error) => {
                    editor.handle_host_event(HostEvent::Error(error));
                    return;
                }
            };
            let plocks = name == "set-rack-slot-effect-plock-batch";
            let steps = map_usize_list(map, "steps").unwrap_or_else(|| {
                selected_steps.lock().unwrap().iter().copied().collect()
            });
            if !plocks {
                let targets = updates.iter().map(|&(param_idx, value, _)| {
                    (PrintTarget::RackSlotEffect {
                        rack_slot_idx: rack_slot,
                        effect_slot_idx: effect_slot,
                        param_idx,
                    }, value)
                }).collect::<Vec<_>>();
                if try_latch_param_print(ctx.shared, track, &targets) {
                    return;
                }
            }
            let display_step = displayed_plock_step(&state, track, selected_plock_step(&selected_steps));
            let new_plock_row = plocks && updates.iter().any(|&(param_idx, _, _)| {
                !rack_slot_effect_plock_exists(&state, track, rack_slot, effect_slot, param_idx, display_step)
            });
            let commands = updates.iter().map(|&(param_idx, value, _)| {
                if plocks {
                    app::AppCommand::SetRackSlotEffectPlockMulti {
                        track, steps: steps.clone(), rack_slot_idx: rack_slot,
                        effect_slot_idx: effect_slot, param_idx, value,
                    }
                } else {
                    app::AppCommand::SetRackSlotEffectParam {
                        track, rack_slot_idx: rack_slot, effect_slot_idx: effect_slot,
                        param_idx, value,
                    }
                }
            }).collect::<Vec<_>>();
            let result = if plocks {
                app::edit::apply_coalesced_device_plock_batch(
                    &mut app, &commands, "rack-effect-curve", "Set rack effect curve",
                )
            } else {
                app::edit::apply_coalesced_device_value_batch(
                    &mut app, &commands, "rack-effect-curve", "Set rack effect curve",
                )
            };
            match result {
                Ok(outcome) => {
                    if outcome != app::edit::EditOutcome::NoOp {
                        if updates.iter().any(|&(_, _, rebuild)| rebuild) {
                            if plocks {
                                ui_epoch.fetch_add(1, Ordering::Relaxed);
                                fx_epoch.fetch_add(1, Ordering::Relaxed);
                            } else {
                                refresh_instrument_panel_reactive(&ui_epoch);
                            }
                        } else {
                            refresh_rack_direct_param_reactive(
                                if new_plock_row { RackPlockRowsSync::RowSetChanged } else { RackPlockRowsSync::Unchanged },
                                &ui_epoch,
                            );
                        }
                    }
                    if map_bool(map, "commit") {
                        app::edit::finish_active_gesture(&mut app);
                    } else if !plocks && outcome != app::edit::EditOutcome::NoOp {
                        // Rack triggers restore effect defaults from the
                        // scheduler snapshot. Keep them current while holding
                        // the point, without recapturing every other track.
                        // P-lock batches already publish in the edit layer.
                        state.publish_scheduler_track(track);
                    }
                }
                Err(error) => editor.handle_host_event(HostEvent::Error(
                    format!("Rack-slot effect parameter batch failed: {error:?}"),
                )),
            }
        }
        "set-rack-slot-effect-param" => {
            let track = extract_usize_from_payload(&payload, "track");
            let rack_slot = extract_usize_from_payload(&payload, "rack-slot");
            let effect_slot = extract_usize_from_payload(&payload, "effect-slot");
            let param = extract_usize_from_payload(&payload, "param");
            let value = extract_f32_from_payload(&payload, "value");
            match (track, rack_slot, effect_slot, param, value) {
                (
                    Some(track),
                    Some(rack_slot),
                    Some(effect_slot),
                    Some(param),
                    Some(value),
                ) => {
                    let print_value = rack_slot_effect_print_value(
                        &app,
                        track,
                        rack_slot,
                        effect_slot,
                        param,
                        value,
                    );
                    let value = print_value.unwrap_or(value);
                    if print_value.is_some()
                        && try_latch_param_print(
                            ctx.shared,
                            track,
                            &[(PrintTarget::RackSlotEffect {
                                rack_slot_idx: rack_slot,
                                effect_slot_idx: effect_slot,
                                param_idx: param,
                            }, value)],
                        )
                    {
                        return;
                    }
                    let outcome = app::try_apply_command(
                        &mut app,
                        app::AppCommand::SetRackSlotEffectParam {
                            track,
                            rack_slot_idx: rack_slot,
                            effect_slot_idx: effect_slot,
                            param_idx: param,
                            value,
                        },
                    );
                    if outcome.is_ok() {
                        let rebuild = rack_slot_effect_param_needs_panel_rebuild(
                            &state,
                            track,
                            rack_slot,
                            effect_slot,
                            param,
                        );
                        rack_param_applied(ctx, rebuild, None);
                    } else if let Err(error) = outcome {
                        editor.handle_host_event(HostEvent::Status(format!(
                            "Error setting rack-slot effect parameter: {error:?}"
                        )));
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Rack-slot effect parameter edit is incomplete".to_string(),
                )),
            }
        }
        "set-rack-slot-effect-plock" => {
            let track = extract_usize_from_payload(&payload, "track");
            let rack_slot = extract_usize_from_payload(&payload, "rack-slot");
            let effect_slot = extract_usize_from_payload(&payload, "effect-slot");
            let param = extract_usize_from_payload(&payload, "param");
            let value = extract_f32_from_payload(&payload, "value");
            match (track, rack_slot, effect_slot, param, value) {
                (
                    Some(track),
                    Some(rack_slot),
                    Some(effect_slot),
                    Some(param),
                    Some(value),
                ) => {
                    let steps: Vec<usize> =
                        selected_steps.lock().unwrap().iter().copied().collect();
                    let plock_row_existed = rack_slot_effect_plock_exists(
                        &state,
                        track,
                        rack_slot,
                        effect_slot,
                        param,
                        displayed_plock_step(&state, track, selected_plock_step(&selected_steps)),
                    );
                    let outcome = app::try_apply_command(
                        &mut app,
                        app::AppCommand::SetRackSlotEffectPlockMulti {
                            track,
                            steps,
                            rack_slot_idx: rack_slot,
                            effect_slot_idx: effect_slot,
                            param_idx: param,
                            value,
                        },
                    );
                    if !outcome
                        .is_ok_and(|outcome| outcome != app::edit::EditOutcome::NoOp)
                    {
                        editor.handle_host_event(HostEvent::Status(format!(
                            "Rack-slot effect parameter locks were not changed"
                        )));
                    } else {
                        // Only a param whose value redefines model data bumps
                        // the epochs; a lock drag repaints through the param
                        // it binds and never bumps `fx_epoch` (eseq-lf72).
                        let rebuild = rack_slot_effect_param_needs_panel_rebuild(
                            &state,
                            track,
                            rack_slot,
                            effect_slot,
                            param,
                        );
                        let rows = RackPlockRowsSync::for_plock_write(plock_row_existed);
                        rack_param_applied(ctx, rebuild, Some(rows));
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Rack-slot effect parameter-lock edit is incomplete".to_string(),
                )),
            }
        }
        "set-rack-slot-effect-param-option" | "set-rack-slot-effect-plock-option" => {
            let write_plock = name == "set-rack-slot-effect-plock-option";
            let track = extract_usize_from_payload(&payload, "track");
            let rack_slot = extract_usize_from_payload(&payload, "rack-slot");
            let effect_slot = extract_usize_from_payload(&payload, "effect-slot");
            let param_idx = extract_usize_from_payload(&payload, "param");
            let label = extract_string_from_payload(&payload, "label");
            match (track, rack_slot, effect_slot, param_idx, label) {
                (
                    Some(track),
                    Some(rack_slot),
                    Some(effect_slot),
                    Some(param_idx),
                    Some(label),
                ) => {
                    let option_value = app.rack_slot_effect_option_value(
                        track, rack_slot, effect_slot, param_idx, &label,
                    );
                    if !write_plock {
                        if let Ok(value) = option_value.as_ref() {
                            if let Some(value) = rack_slot_effect_print_value(
                                &app,
                                track,
                                rack_slot,
                                effect_slot,
                                param_idx,
                                *value,
                            ) {
                                if try_latch_param_print(
                                    ctx.shared,
                                    track,
                                    &[(PrintTarget::RackSlotEffect {
                                        rack_slot_idx: rack_slot,
                                        effect_slot_idx: effect_slot,
                                        param_idx,
                                    }, value)],
                                ) {
                                    return;
                                }
                            }
                        }
                    }
                    let result = if write_plock {
                        let steps: Vec<usize> =
                            selected_steps.lock().unwrap().iter().copied().collect();
                        option_value.and_then(|value| {
                            let outcome = app::try_apply_command(
                                &mut app,
                                app::AppCommand::SetRackSlotEffectPlockMulti {
                                    track,
                                    steps,
                                    rack_slot_idx: rack_slot,
                                    effect_slot_idx: effect_slot,
                                    param_idx,
                                    value,
                                },
                            );
                            outcome
                                .map_err(|error| format!("{error:?}"))
                                .and_then(|outcome| {
                                    (outcome != app::edit::EditOutcome::NoOp)
                                        .then_some(())
                                        .ok_or_else(|| {
                                        "Rack-slot effect parameter locks were not changed"
                                            .to_string()
                                        })
                                })
                        })
                    } else {
                        option_value.and_then(|value| {
                            app::try_apply_command(
                                &mut app,
                                app::AppCommand::SetRackSlotEffectParam {
                                    track,
                                    rack_slot_idx: rack_slot,
                                    effect_slot_idx: effect_slot,
                                    param_idx,
                                    value,
                                },
                            )
                            .map(|_| ())
                            .map_err(|error| format!("{error:?}"))
                        })
                    };
                    match result {
                        Ok(()) => {
                            refresh_instrument_panel_reactive(&ui_epoch);
                            ui_epoch.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(error) => editor.handle_host_event(HostEvent::Status(
                            format!("Error setting rack-slot effect option: {error}"),
                        )),
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Rack-slot effect option edit is incomplete".to_string(),
                )),
            }
        }
        "group-track-to-instrument-rack" => {
            let track = extract_usize_from_payload(&payload, "track")
                .or_else(|| current_track_for_app(&mut app, &current_track));
            match track {
                Some(track) => {
                    match app.group_track_to_instrument_rack_recorded(track) {
                        Ok(()) => {
                            sync_after_instrument_track_apply(
                                &mut app,
                                &mut editor,
                                ctx.shared,
                                track,
                                &mut *ctx.track_names,
                            );
                            fx_epoch.fetch_add(1, Ordering::Relaxed);
                            editor.handle_host_event(HostEvent::Status(
                                "Grouped track to Instrument Rack".to_string(),
                            ));
                        }
                        Err(error) => editor.handle_host_event(HostEvent::Status(
                            format!("Could not group track: {error}"),
                        )),
                    }
                }
                None => editor.handle_host_event(HostEvent::Status(
                    "No track selected for grouping".to_string(),
                )),
            }
        }
        "add-rack-instrument-slot" => {
            let track = extract_usize_from_payload(&payload, "track")
                .or_else(|| current_track_for_app(&mut app, &current_track));
            // A new rack layer gets the instrument's current release.
            let name = extract_string_from_payload(&payload, "name")
                .map(|name| sequencer::lisp_host::pin_instrument_for_new_track(&name));
            let preset = extract_string_from_payload(&payload, "preset")
                .filter(|preset| !preset.is_empty());
            match (track, name) {
                (Some(track), Some(name)) => {
                    // Bank-scoped like `add-rack-sample-slot`; `:only-here`
                    // is accepted and ignored (see there).
                    let bank = super::scene_banks::scene_bank_id(&payload);
                    match app.add_saved_instrument_slot_to_rack_in_bank_sync(track, &name, bank) {
                        Ok(slot_idx) => {
                            let preset_error = preset.as_deref().and_then(|preset| {
                                load_instrument_preset_into_rack_slot(
                                    &mut app, track, slot_idx, &name, preset,
                                )
                                .err()
                            });
                            sync_after_instrument_track_apply(
                                &mut app,
                                &mut editor,
                                ctx.shared,
                                track,
                                &mut *ctx.track_names,
                            );
                            editor.handle_host_event(HostEvent::Status(match preset_error {
                                Some(error) => format!("Error loading preset: {error}"),
                                None => format!(
                                    "Added rack instrument layer {}: {}",
                                    slot_idx + 1,
                                    name
                                ),
                            }));
                        }
                        Err(error) => {
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Error adding rack instrument layer: {error}"
                            )));
                        }
                    }
                }
                _ => {
                    editor.handle_host_event(HostEvent::Status(
                        "Rack instrument layer is missing a track or instrument name"
                            .to_string(),
                    ));
                }
            }
        }
        "replace-rack-slot-instrument" => {
            let track = extract_usize_from_payload(&payload, "track")
                .or_else(|| current_track_for_app(&mut app, &current_track));
            let slot = extract_usize_from_payload(&payload, "slot");
            let name = extract_string_from_payload(&payload, "name")
                .map(|name| sequencer::lisp_host::pin_instrument_for_new_track(&name));
            let preset = extract_string_from_payload(&payload, "preset")
                .filter(|preset| !preset.is_empty());
            match (track, slot, name) {
                (Some(track), Some(slot), Some(name)) => {
                    // A preset of the instrument the layer already runs only
                    // switches the preset; anything else replaces the layer
                    // first and then loads the preset onto it.
                    // Replaced for the viewed bank (docs/rig-spec.md §4): the
                    // new device may land in a slot inserted after this one.
                    let scope = swap_scope(&payload);
                    if let (Some(preset_name), Some((group_id, pad_note))) = (
                        preset.as_deref(),
                        extract_pad_variant_target_from_payload(&payload),
                    ) {
                        if rack_slot_runs_instrument(&app, track, slot, &name) {
                            let _ = sequencer::app::edit::end_preset_preview(app);
                            match load_rack_slot_preset_into_pad_variant(
                                &mut app,
                                track,
                                slot,
                                &name,
                                group_id,
                                pad_note,
                                preset_name,
                            ) {
                                Ok(()) => {
                                    super::drum_rack_v2::sync_rack_pad_map(
                                        app,
                                        editor,
                                        &ctx.shared.track_groups,
                                        &ui_epoch,
                                    );
                                    editor.handle_host_event(HostEvent::Status(format!(
                                        "Pad-locked preset '{preset_name}'"
                                    )));
                                }
                                Err(error) => {
                                    editor.handle_host_event(HostEvent::Status(format!(
                                        "Error loading preset: {error}"
                                    )));
                                }
                            }
                            return;
                        }
                    }
                    let replaced = if preset.is_some()
                        && rack_slot_runs_instrument(&app, track, slot, &name)
                    {
                        Ok(None)
                    } else {
                        app.swap_rack_slot_to_saved_instrument(track, slot, &name, scope)
                            .map(Some)
                    };
                    match replaced {
                        Ok(outcome) => {
                            let target_slot = outcome.as_ref().map_or(slot, |outcome| outcome.slot);
                            let preset_error = preset.as_deref().and_then(|preset| {
                                load_instrument_preset_into_rack_slot(
                                    &mut app, track, target_slot, &name, preset,
                                )
                                .err()
                            });
                            let replaced = outcome.is_some();
                            sync_after_instrument_track_apply(
                                &mut app,
                                &mut editor,
                                ctx.shared,
                                track,
                                &mut *ctx.track_names,
                            );
                            editor.handle_host_event(HostEvent::Status(
                                match (preset_error, preset.as_deref(), replaced) {
                                    (Some(error), _, _) => format!("Error loading preset: {error}"),
                                    (None, Some(preset), false) => format!(
                                        "Loaded preset '{preset}' on rack layer {}",
                                        slot + 1
                                    ),
                                    _ => format!(
                                        "Replaced rack layer {} with {}",
                                        target_slot + 1,
                                        name
                                    ),
                                },
                            ));
                            fx_epoch.fetch_add(1, Ordering::Relaxed);
                            if let Some(outcome) = &outcome {
                                show_kept_banks_notice(&app, &mut editor, outcome);
                            }
                        }
                        Err(error) => editor.handle_host_event(HostEvent::Status(
                            format!("Error replacing rack instrument layer: {error}"),
                        )),
                    }
                }
                _ => editor.handle_host_event(HostEvent::Status(
                    "Rack instrument replacement is missing a track, slot, or instrument name"
                        .to_string(),
                )),
            }
        }
        "select-rack-slot" => {
            if let Value::Map(ref map) = payload {
                if let (Some(track), Some(slot_idx)) =
                    (map_usize(map, "track"), map_usize(map, "slot"))
                {
                    let rack = {
                        app.state
                            .pattern
                            .rack_tracks
                            .lock()
                            .unwrap()
                            .get(track)
                            .cloned()
                            .flatten()
                    };
                    let selected = rack.is_some_and(|rack| {
                        app.select_rack_slot(track, &rack, slot_idx)
                    });
                    if selected {
                        refresh_instrument_panel_reactive(&ui_epoch);
                    }
                }
            }
        }
        "set-rack-slot-gain" => {
            if let Value::Map(ref map) = payload {
                if let (Some(track), Some(slot_idx), Some(value)) = (
                    map_usize(map, "track"),
                    map_usize(map, "slot"),
                    map_number(map, "value").map(|value| value as f32),
                ) {
                    if try_latch_rack_slot_param_print(
                        ctx.shared,
                        track,
                        slot_idx,
                        RackSlotParam::Gain,
                        value,
                    ) {
                        return;
                    }
                    app::apply_command(
                        &mut app,
                        app::AppCommand::SetRackSlotGain {
                            track,
                            slot_idx,
                            value,
                        },
                    );
                    rack_slot_strip_applied(ctx, StripControl::Gain);
                }
            }
        }
        "set-rack-slot-pan" => {
            if let Value::Map(ref map) = payload {
                if let (Some(track), Some(slot_idx), Some(value)) = (
                    map_usize(map, "track"),
                    map_usize(map, "slot"),
                    map_number(map, "value").map(|value| value as f32),
                ) {
                    if try_latch_rack_slot_param_print(
                        ctx.shared,
                        track,
                        slot_idx,
                        RackSlotParam::Pan,
                        value,
                    ) {
                        return;
                    }
                    app::apply_command(
                        &mut app,
                        app::AppCommand::SetRackSlotPan {
                            track,
                            slot_idx,
                            value,
                        },
                    );
                    rack_slot_strip_applied(ctx, StripControl::Pan);
                }
            }
        }
        "set-rack-slot-mute" => {
            if let Value::Map(ref map) = payload {
                if let (Some(track), Some(slot_idx)) =
                    (map_usize(map, "track"), map_usize(map, "slot"))
                {
                    let value = map_bool(map, "value");
                    if try_latch_rack_slot_param_print(
                        ctx.shared,
                        track,
                        slot_idx,
                        RackSlotParam::Mute,
                        if value { 1.0 } else { 0.0 },
                    ) {
                        return;
                    }
                    app::apply_command(
                        &mut app,
                        app::AppCommand::SetRackSlotMute {
                            track,
                            slot_idx,
                            value,
                        },
                    );
                    rack_slot_strip_applied(ctx, StripControl::Mute);
                }
            }
        }
        "set-rack-slot-enabled" => {
            // Scene state for every scene of the viewed bank (`:bank-id`,
            // else the playing scene's), one undo step (docs/rig-spec.md
            // §3.2, §4).
            if let Value::Map(ref map) = payload {
                if let (Some(track), Some(slot_idx)) =
                    (map_usize(map, "track"), map_usize(map, "slot"))
                {
                    let value = map_bool(map, "value");
                    let bank = super::scene_banks::scene_bank_id(&payload);
                    match app.set_rack_slot_enabled_in_bank_recorded(track, slot_idx, value, bank) {
                        Ok(_) => rack_slot_strip_applied(ctx, StripControl::Enabled),
                        Err(error) => editor.handle_host_event(HostEvent::Status(format!(
                            "Could not switch the rack slot: {error}"
                        ))),
                    }
                }
            }
        }
        "set-rack-enabled" => {
            // The rack header's dot: every slot of the rack, for every scene
            // of the viewed bank, one undo step.
            if let Value::Map(ref map) = payload {
                if let Some(track) = map_usize(map, "track") {
                    let value = map_bool(map, "value");
                    let bank = super::scene_banks::scene_bank_id(&payload);
                    match app.set_rack_enabled_in_bank_recorded(track, value, bank) {
                        Ok(_) => rack_slot_strip_applied(ctx, StripControl::Enabled),
                        Err(error) => editor.handle_host_event(HostEvent::Status(format!(
                            "Could not switch the rack: {error}"
                        ))),
                    }
                }
            }
        }
        "set-rack-slot-solo" => {
            if let Value::Map(ref map) = payload {
                if let (Some(track), Some(slot_idx)) =
                    (map_usize(map, "track"), map_usize(map, "slot"))
                {
                    let value = map_bool(map, "value");
                    if try_latch_rack_slot_param_print(
                        ctx.shared,
                        track,
                        slot_idx,
                        RackSlotParam::Solo,
                        if value { 1.0 } else { 0.0 },
                    ) {
                        return;
                    }
                    app::apply_command(
                        &mut app,
                        app::AppCommand::SetRackSlotSolo {
                            track,
                            slot_idx,
                            value,
                        },
                    );
                    rack_slot_strip_applied(ctx, StripControl::Solo);
                }
            }
        }
        "set-rack-slot-max-polyphony" => {
            if let Value::Map(ref map) = payload {
                if let (Some(track), Some(slot_idx), Some(value)) = (
                    map_usize(map, "track"),
                    map_usize(map, "slot"),
                    map_usize(map, "value"),
                ) {
                    if try_latch_rack_slot_param_print(
                        ctx.shared,
                        track,
                        slot_idx,
                        RackSlotParam::MaxPolyphony,
                        value as f32,
                    ) {
                        return;
                    }
                    app::apply_command(
                        &mut app,
                        app::AppCommand::SetRackSlotMaxPolyphony {
                            track,
                            slot_idx,
                            value,
                        },
                    );
                }
            }
        }
        "set-rack-slot-choke-group" => {
            if let Value::Map(ref map) = payload {
                if let (Some(track), Some(slot_idx), Some(value)) = (
                    map_usize(map, "track"),
                    map_usize(map, "slot"),
                    map_number(map, "value")
                        .map(|value| value.round().clamp(0.0, u8::MAX as f64) as u8),
                ) {
                    app::apply_command(
                        &mut app,
                        app::AppCommand::SetRackSlotChokeGroup {
                            track,
                            slot_idx,
                            value,
                        },
                    );
                    rack_slot_strip_applied(ctx, StripControl::Choke);
                }
            }
        }
        "set-rack-slot-base-note" => {
            if let Value::Map(ref map) = payload {
                if let (Some(track), Some(slot_idx), Some(value)) = (
                    map_usize(map, "track"),
                    map_usize(map, "slot"),
                    map_number(map, "value").map(|value| value as f32),
                ) {
                    if try_latch_rack_slot_param_print(
                        ctx.shared,
                        track,
                        slot_idx,
                        RackSlotParam::BaseNote,
                        value,
                    ) {
                        return;
                    }
                    app::apply_command(
                        &mut app,
                        app::AppCommand::SetRackSlotBaseNoteOffset {
                            track,
                            slot_idx,
                            value,
                        },
                    );
                    // The rack transpose picker and slot base-note knob share
                    // this value binding; neither changes panel structure.
                    rack_slot_strip_applied(ctx, StripControl::BaseNote);
                }
            }
        }
        "set-rack-slot-param-plock" => {
            if let Value::Map(ref map) = payload {
                let track = map_usize(map, "track");
                let slot_idx = map_usize(map, "slot");
                let param = map_string(map, "param")
                    .and_then(|name| RackSlotParam::from_name(&name));
                let value = map_number_or_bool(map, "value").map(|value| value as f32);
                if let (Some(track), Some(slot_idx), Some(param), Some(value)) =
                    (track, slot_idx, param, value)
                {
                    let steps: Vec<usize> =
                        selected_steps.lock().unwrap().iter().copied().collect();
                    let plock_row_existed = rack_slot_snapshot_for_host(&state, track, slot_idx)
                        .zip(displayed_plock_step(
                            &state,
                            track,
                            selected_plock_step(&selected_steps),
                        ))
                        .is_some_and(|(slot, step)| slot.param_plocks.get(step, param).is_some());
                    app::apply_command(
                        &mut app,
                        app::AppCommand::SetRackSlotParamPlockMulti {
                            track,
                            slot_idx,
                            steps,
                            param,
                            value,
                        },
                    );
                    let rows = RackPlockRowsSync::for_plock_write(plock_row_existed);
                    rack_slot_plock_applied(ctx, param, rows);
                }
            }
        }
        "set-rack-macro-value" => {
            if let Value::Map(ref map) = payload {
                if try_record_take_rack_macro(ctx.shared, &mut editor, &mut app, map) {
                    return;
                }
                if let (Some(track), Some(macro_idx), Some(value)) = (
                    map_usize(map, "track"),
                    map_usize(map, "id"),
                    map_number(map, "value").map(|value| value as f32),
                ) {
                    if try_latch_param_print(
                        ctx.shared,
                        track,
                        &[(PrintTarget::RackMacro { macro_idx }, value.clamp(0.0, 1.0))],
                    ) {
                        return;
                    }
                }
                apply_rack_macro_host_command(
                    &name,
                    map,
                    &mut app,
                    &state,
                    &selected_steps,
                    &ui_epoch,
                );
            }
        }
        "rename-rack-macro" => {
            if let Value::Map(ref map) = payload {
                apply_rack_macro_rename_host_command(
                    &mut app,
                    map,
                    &ui_epoch,
                );
            }
        }
        "set-rack-macro-plock" => {
            if let Value::Map(ref map) = payload {
                if try_record_take_rack_macro(ctx.shared, &mut editor, &mut app, map) {
                    return;
                }
                apply_rack_macro_host_command(
                    &name,
                    map,
                    &mut app,
                    &state,
                    &selected_steps,
                    &ui_epoch,
                );
            }
        }
        "map-rack-macro-param" => {
            if let Value::Map(ref map) = payload {
                let track = map_usize(map, "track");
                let id = map_usize(map, "id")
                    .and_then(sequencer::sequencer::RackMacroId::from_index);
                let kind = map_string(map, "kind");
                let rack_slot = map_usize(map, "rack-slot");
                let param = map_string(map, "param");
                let param_index = map_usize(map, "param-idx");
                let min = map_number(map, "min").map(|value| value as f32);
                let max = map_number(map, "max").map(|value| value as f32);
                if let (
                    Some(track),
                    Some(id),
                    Some(kind),
                    Some(rack_slot),
                    Some(param),
                    Some(param_index),
                    Some(min),
                    Some(max),
                ) = (track, id, kind, rack_slot, param, param_index, min, max)
                {
                    let resolved = if kind == "rack-slot-instrument" {
                        rack_slot_snapshot_for_host(&state, track, rack_slot)
                            .and_then(|slot| app.rack_slot_instrument_descriptor(&slot))
                            .and_then(|descriptor| descriptor.params.get(param_index).cloned())
                            .map(|descriptor| (sequencer::sequencer::RackMacroTarget::SlotInstrumentParam {
                                slot: rack_slot, param, param_index,
                            }, descriptor.user_input_to_stored(min), descriptor.user_input_to_stored(max)))
                    } else if kind == "rack-slot-effect" {
                        map_usize(map, "effect-slot").and_then(|effect_slot| {
                            let descriptor = rack_slot_snapshot_for_host(&state, track, rack_slot)?
                                .effect_descriptors.get(effect_slot)?.params.get(param_index)?.clone();
                            Some((sequencer::sequencer::RackMacroTarget::SlotEffectParam {
                                slot: rack_slot, effect_slot, param, param_index,
                            }, descriptor.user_input_to_stored(min), descriptor.user_input_to_stored(max)))
                        })
                    } else {
                        None
                    };
                    if let Some((target, range_min, range_max)) = resolved {
                        let mapping = sequencer::sequencer::RackMacroMapping {
                            target,
                            range_min,
                            range_max,
                            curve: sequencer::sequencer::RackMacroCurve::Linear,
                        };
                        if let Err(error) = app.map_rack_macro(track, id, mapping) {
                            eprintln!("rack macro mapping failed: {error}");
                        } else {
                            app.set_rack_macro_value(track, id, 0.0);
                        }
                        refresh_instrument_panel_reactive(&ui_epoch);
                    }
                }
            }
        }
        "unmap-rack-macro-param" => {
            if let Value::Map(ref map) = payload {
                if let (Some(track), Some(id), Some(mapping_idx)) = (
                    map_usize(map, "track"),
                    map_usize(map, "id")
                        .and_then(sequencer::sequencer::RackMacroId::from_index),
                    map_usize(map, "mapping-idx"),
                ) {
                    app.unmap_rack_macro(track, id, mapping_idx);
                    refresh_instrument_panel_reactive(&ui_epoch);
                }
            }
        }
        "set-rack-macro-range" => {
            if let Value::Map(ref map) = payload {
                if let (Some(track), Some(id), Some(mapping), Some(min), Some(max)) = (
                    map_usize(map, "track"),
                    map_usize(map, "id")
                        .and_then(sequencer::sequencer::RackMacroId::from_index),
                    map_usize(map, "mapping-idx"),
                    map_number(map, "min").map(|value| value as f32),
                    map_number(map, "max").map(|value| value as f32),
                ) {
                    let Some(target) = app.rack_macro_mapping_target(track, id, mapping) else {
                        return;
                    };
                    let range = sequencer::sequencer::RackMacroField::Range { target, min, max };
                    apply_rack_macro_edit_reactive(
                        &mut app,
                        track,
                        id,
                        range,
                        &ui_epoch,
                    );
                }
            }
        }
        "set-rack-macro-curve" => {
            if let Value::Map(ref map) = payload {
                let curve = map_string(map, "curve")
                    .and_then(|curve| sequencer::sequencer::RackMacroCurve::from_label(&curve));
                if let (Some(track), Some(id), Some(mapping), Some(curve)) = (
                    map_usize(map, "track"),
                    map_usize(map, "id")
                        .and_then(sequencer::sequencer::RackMacroId::from_index),
                    map_usize(map, "mapping-idx"),
                    curve,
                ) {
                    let Some(target) = app.rack_macro_mapping_target(track, id, mapping) else {
                        return;
                    };
                    let curve = sequencer::sequencer::RackMacroField::Curve { target, curve };
                    apply_rack_macro_edit_reactive(
                        &mut app,
                        track,
                        id,
                        curve,
                        &ui_epoch,
                    );
                }
            }
        }
        "set-rack-slot-instrument-param-batch"
        | "set-rack-slot-instrument-plock-batch"
        | "set-rack-slot-instrument-key-lock-batch" => {
            if let Value::Map(ref map) = payload {
                let track = map_usize(map, "track");
                let slot_idx = map_usize(map, "slot");
                let updates = map_param_updates(map);
                if let (Some(track), Some(slot_idx), Some(updates)) =
                    (track, slot_idx, updates)
                {
                    let steps = map_usize_list(map, "steps").unwrap_or_else(|| {
                        selected_steps
                            .lock()
                            .unwrap()
                            .iter()
                            .copied()
                            .collect::<Vec<_>>()
                    });
                    let notes = map_u8_list(map, "notes").unwrap_or_default();
                    let commands = rack_slot_snapshot_for_host(&state, track, slot_idx)
                        .and_then(|slot| app.rack_slot_instrument_descriptor(&slot))
                        .map(|descriptor| {
                            updates.into_iter().filter_map(|(param_idx, user_value)| {
                                let param = descriptor.params.get(param_idx)?;
                                let value = param.clamp(param.user_input_to_stored(user_value));
                                Some(if name == "set-rack-slot-instrument-plock-batch" {
                                    app::AppCommand::SetRackSlotInstrumentPlockMulti {
                                        track,
                                        slot_idx,
                                        steps: steps.clone(),
                                        param_idx,
                                        value,
                                    }
                                } else if name == "set-rack-slot-instrument-key-lock-batch" {
                                    app::AppCommand::SetRackSlotInstrumentKeyLockMulti {
                                        track,
                                        slot_idx,
                                        notes: notes.clone(),
                                        param_idx,
                                        value,
                                    }
                                } else {
                                    app::AppCommand::SetRackSlotInstrumentParam {
                                        track,
                                        slot_idx,
                                        param_idx,
                                        value,
                                    }
                                })
                            }).collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let gesture = map_string(map, "gesture")
                        .unwrap_or_else(|| "rack-instrument".to_string());
                    let label = map_string(map, "label")
                        .unwrap_or_else(|| "Set rack instrument parameters".to_string());
                    if name == "set-rack-slot-instrument-param-batch" {
                        let targets = commands
                            .iter()
                            .filter_map(|command| match command {
                                app::AppCommand::SetRackSlotInstrumentParam {
                                    slot_idx,
                                    param_idx,
                                    value,
                                    ..
                                } => Some((PrintTarget::RackSlotInstrument {
                                    slot_idx: *slot_idx,
                                    param_idx: *param_idx,
                                }, *value)),
                                _ => None,
                            })
                            .collect::<Vec<_>>();
                        if try_latch_param_print(ctx.shared, track, &targets) {
                            return;
                        }
                    }
                    let result = if name == "set-rack-slot-instrument-plock-batch" {
                        app::edit::apply_coalesced_device_plock_batch(
                            &mut app,
                            &commands,
                            &gesture,
                            &label,
                        )
                    } else {
                        app::edit::apply_coalesced_device_value_batch(
                            &mut app,
                            &commands,
                            &gesture,
                            &label,
                        )
                    };
                    match result {
                        Ok(_) => {
                            ctx.gesture.rack_control_snapshot_dirty = true;
                            refresh_instrument_panel_reactive(&ui_epoch);
                        }
                        Err(error) => editor.handle_host_event(HostEvent::Error(
                            format!("rack instrument parameter batch failed: {error:?}"),
                        )),
                    }
                }
            }
        }
        "set-rack-slot-instrument-key-lock" | "set-rack-slot-instrument-key-lock-option" => {
            if let Value::Map(ref map) = payload {
                let track = map_usize(map, "track");
                let slot_idx = map_usize(map, "slot");
                let param_idx = map_usize(map, "param-idx");
                let notes = map_u8_list(map, "notes").filter(|notes| !notes.is_empty());
                if let (Some(track), Some(slot_idx), Some(param_idx), Some(notes)) =
                    (track, slot_idx, param_idx, notes)
                {
                    let desc = rack_slot_snapshot_for_host(&state, track, slot_idx)
                        .and_then(|slot| app.rack_slot_instrument_descriptor(&slot))
                        .and_then(|desc| desc.params.get(param_idx).cloned());
                    // A knob sends display units; an option sends its label.
                    let stored = desc.as_ref().and_then(|desc| {
                        if name == "set-rack-slot-instrument-key-lock-option" {
                            let label = map_string(map, "label")?;
                            match &desc.kind {
                                sequencer::effects::ParamKind::Enum { labels } => labels
                                    .iter()
                                    .position(|item| item == &label)
                                    .map(|idx| idx as f32),
                                _ => None,
                            }
                        } else {
                            let user_val = map_number(map, "value")? as f32;
                            Some(desc.clamp(desc.user_input_to_stored(user_val)))
                        }
                    });
                    if let (Some(desc), Some(stored)) = (desc, stored) {
                        app::apply_command(
                            &mut app,
                            app::AppCommand::SetRackSlotInstrumentKeyLockMulti {
                                track,
                                slot_idx,
                                notes,
                                param_idx,
                                value: stored,
                            },
                        );
                        let rebuild = param_change_needs_fx_rebuild(&desc);
                        rack_param_applied(ctx, rebuild, None);
                        ui_epoch.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }
        "set-rack-slot-instrument-param" => {
            if let Value::Map(ref map) = payload {
                let track = map_usize(map, "track");
                let slot_idx = map_usize(map, "slot");
                let param_idx = map_usize(map, "param-idx");
                let value = map_number(map, "value").map(|value| value as f32);
                if let (Some(track), Some(slot_idx), Some(param_idx), Some(user_val)) =
                    (track, slot_idx, param_idx, value)
                {
                    if let Some(slot) =
                        rack_slot_snapshot_for_host(&state, track, slot_idx)
                    {
                        if let Some(desc) = app
                            .rack_slot_instrument_descriptor(&slot)
                            .and_then(|desc| desc.params.get(param_idx).cloned())
                        {
                            let stored =
                                desc.clamp(desc.user_input_to_stored(user_val));
                            if try_latch_param_print(
                                ctx.shared,
                                track,
                                &[(PrintTarget::RackSlotInstrument {
                                    slot_idx,
                                    param_idx,
                                }, stored)],
                            ) {
                                return;
                            }
                            app::apply_command(
                                &mut app,
                                app::AppCommand::SetRackSlotInstrumentParam {
                                    track,
                                    slot_idx,
                                    param_idx,
                                    value: stored,
                                },
                            );
                            let rebuild = param_change_needs_fx_rebuild(&desc);
                            rack_param_applied(ctx, rebuild, None);
                        }
                    }
                }
            }
        }
        "set-rack-slot-instrument-plock" => {
            if let Value::Map(ref map) = payload {
                let track = map_usize(map, "track");
                let slot_idx = map_usize(map, "slot");
                let param_idx = map_usize(map, "param-idx");
                let value = map_number(map, "value").map(|value| value as f32);
                if let (Some(track), Some(slot_idx), Some(param_idx), Some(user_val)) =
                    (track, slot_idx, param_idx, value)
                {
                    if let Some(slot) =
                        rack_slot_snapshot_for_host(&state, track, slot_idx)
                    {
                        if let Some(desc) = app
                            .rack_slot_instrument_descriptor(&slot)
                            .and_then(|desc| desc.params.get(param_idx).cloned())
                        {
                            let stored =
                                desc.clamp(desc.user_input_to_stored(user_val));
                            let plock_row_existed = displayed_plock_step(
                                &state,
                                track,
                                selected_plock_step(&selected_steps),
                            )
                            .is_some_and(|step| {
                                rack_slot_instrument_plock_exists(&slot, step, param_idx)
                            });
                            let steps: Vec<usize> = selected_steps
                                .lock()
                                .unwrap()
                                .iter()
                                .copied()
                                .collect();
                            app::apply_command(
                                &mut app,
                                app::AppCommand::SetRackSlotInstrumentPlockMulti {
                                    track,
                                    slot_idx,
                                    steps,
                                    param_idx,
                                    value: stored,
                                },
                            );
                            // Same policy as `set-instrument-plock`: only a
                            // param whose value redefines model data bumps
                            // `fx_epoch`; a p-lock drag repaints through the
                            // param it binds (bumping per event rebuilt every
                            // rack slot panel per mouse move, eseq-lf72).
                            let rebuild = param_change_needs_fx_rebuild(&desc);
                            let rows = RackPlockRowsSync::for_plock_write(plock_row_existed);
                            rack_param_applied(ctx, rebuild, Some(rows));
                        }
                    }
                }
            }
        }
        "toggle-rack-slot-instrument-param" => {
            if let Value::Map(ref map) = payload {
                let track = map_usize(map, "track");
                let slot_idx = map_usize(map, "slot");
                let param_idx = map_usize(map, "param-idx");
                if let (Some(track), Some(slot_idx), Some(param_idx)) =
                    (track, slot_idx, param_idx)
                {
                    if let Some(slot) =
                        rack_slot_snapshot_for_host(&state, track, slot_idx)
                    {
                        if let Some(desc) = app
                            .rack_slot_instrument_descriptor(&slot)
                            .and_then(|desc| desc.params.get(param_idx).cloned())
                        {
                            let current = slot
                                .instrument_slot
                                .defaults
                                .get(param_idx)
                                .copied()
                                .unwrap_or(desc.default);
                            let next =
                                desc.clamp(if current > 0.5 { 0.0 } else { 1.0 });
                            if try_latch_param_print(
                                ctx.shared,
                                track,
                                &[(PrintTarget::RackSlotInstrument {
                                    slot_idx,
                                    param_idx,
                                }, next)],
                            ) {
                                return;
                            }
                            app::apply_command(
                                &mut app,
                                app::AppCommand::SetRackSlotInstrumentParam {
                                    track,
                                    slot_idx,
                                    param_idx,
                                    value: next,
                                },
                            );
                            refresh_instrument_panel_reactive(&ui_epoch);
                        }
                    }
                }
            }
        }
        "toggle-rack-slot-instrument-plock" => {
            if let Value::Map(ref map) = payload {
                let track = map_usize(map, "track");
                let slot_idx = map_usize(map, "slot");
                let param_idx = map_usize(map, "param-idx");
                if let (Some(track), Some(slot_idx), Some(param_idx)) =
                    (track, slot_idx, param_idx)
                {
                    if let Some(slot) =
                        rack_slot_snapshot_for_host(&state, track, slot_idx)
                    {
                        if let Some(desc) = app
                            .rack_slot_instrument_descriptor(&slot)
                            .and_then(|desc| desc.params.get(param_idx).cloned())
                        {
                            let selected: Vec<usize> = selected_steps
                                .lock()
                                .unwrap()
                                .iter()
                                .copied()
                                .collect();
                            let default = slot
                                .instrument_slot
                                .defaults
                                .get(param_idx)
                                .copied()
                                .unwrap_or(desc.default);
                            let current = selected
                                .iter()
                                .copied()
                                .min()
                                .and_then(|step| {
                                    slot.instrument_slot
                                        .plocks
                                        .get(step)
                                        .and_then(|step_plocks| {
                                            step_plocks.get(param_idx)
                                        })
                                        .copied()
                                        .flatten()
                                })
                                .unwrap_or(default);
                            let next =
                                desc.clamp(if current > 0.5 { 0.0 } else { 1.0 });
                            app::apply_command(
                                &mut app,
                                app::AppCommand::SetRackSlotInstrumentPlockMulti {
                                    track,
                                    slot_idx,
                                    steps: selected,
                                    param_idx,
                                    value: next,
                                },
                            );
                            ui_epoch.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        }
        "set-rack-slot-instrument-param-option" => {
            if let Value::Map(ref map) = payload {
                let track = map_usize(map, "track");
                let slot_idx = map_usize(map, "slot");
                let param_idx = map_usize(map, "param-idx");
                let label = map_string(map, "label");
                if let (Some(track), Some(slot_idx), Some(param_idx), Some(label)) =
                    (track, slot_idx, param_idx, label)
                {
                    if let Some(slot) =
                        rack_slot_snapshot_for_host(&state, track, slot_idx)
                    {
                        if let Some(sequencer::effects::ParamKind::Enum { labels }) =
                            app.rack_slot_instrument_descriptor(&slot).and_then(
                                |desc| {
                                    desc.params
                                        .get(param_idx)
                                        .map(|param| param.kind.clone())
                                },
                            )
                        {
                            if let Some(selected_idx) =
                                labels.iter().position(|item| item == &label)
                            {
                                let value = selected_idx as f32;
                                if try_latch_param_print(
                                    ctx.shared,
                                    track,
                                    &[(PrintTarget::RackSlotInstrument {
                                        slot_idx,
                                        param_idx,
                                    }, value)],
                                ) {
                                    return;
                                }
                                app::apply_command(
                                    &mut app,
                                    app::AppCommand::SetRackSlotInstrumentParam {
                                        track,
                                        slot_idx,
                                        param_idx,
                                        value,
                                    },
                                );
                                refresh_instrument_panel_reactive(&ui_epoch);
                            }
                        }
                    }
                }
            }
        }
        "set-rack-slot-instrument-plock-option" => {
            if let Value::Map(ref map) = payload {
                let track = map_usize(map, "track");
                let slot_idx = map_usize(map, "slot");
                let param_idx = map_usize(map, "param-idx");
                let label = map_string(map, "label");
                if let (Some(track), Some(slot_idx), Some(param_idx), Some(label)) =
                    (track, slot_idx, param_idx, label)
                {
                    if let Some(slot) =
                        rack_slot_snapshot_for_host(&state, track, slot_idx)
                    {
                        if let Some(sequencer::effects::ParamKind::Enum { labels }) =
                            app.rack_slot_instrument_descriptor(&slot).and_then(
                                |desc| {
                                    desc.params
                                        .get(param_idx)
                                        .map(|param| param.kind.clone())
                                },
                            )
                        {
                            if let Some(selected_idx) =
                                labels.iter().position(|item| item == &label)
                            {
                                let steps: Vec<usize> = selected_steps
                                    .lock()
                                    .unwrap()
                                    .iter()
                                    .copied()
                                    .collect();
                                app::apply_command(
                                    &mut app,
                                    app::AppCommand::SetRackSlotInstrumentPlockMulti {
                                        track,
                                        slot_idx,
                                        steps,
                                        param_idx,
                                        value: selected_idx as f32,
                                    },
                                );
                                ui_epoch.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                }
            }
        }
        "set-instrument-param-batch"
        | "set-instrument-plock-batch"
        | "set-instrument-key-lock-batch" => {
            if let Value::Map(ref map) = payload {
                if let Some(updates) = map_param_updates(map) {
                    let track = map_usize(map, "track")
                        .unwrap_or_else(|| current_track.load(Ordering::Relaxed));
                    let mut commands = Vec::with_capacity(updates.len());
                    let steps = map_usize_list(map, "steps").unwrap_or_else(|| {
                        selected_steps
                            .lock()
                            .unwrap()
                            .iter()
                            .copied()
                            .collect::<Vec<_>>()
                    });
                    let notes = map_u8_list(map, "notes").unwrap_or_default();
                    for (param_idx, user_value) in updates {
                        if let Some(desc) = app
                            .graph
                            .instrument_descriptors
                            .get(track)
                            .and_then(|descriptor| descriptor.params.get(param_idx))
                        {
                            let value = desc.clamp(desc.user_input_to_stored(user_value));
                            commands.push(if name == "set-instrument-plock-batch" {
                                app::AppCommand::SetInstrumentPlockMulti {
                                    track,
                                    steps: steps.clone(),
                                    param_idx,
                                    value,
                                }
                            } else if name == "set-instrument-key-lock-batch" {
                                app::AppCommand::SetInstrumentKeyLockMulti {
                                    track,
                                    notes: notes.clone(),
                                    param_idx,
                                    value,
                                }
                            } else {
                                app::AppCommand::SetInstrumentParam {
                                    track,
                                    param_idx,
                                    value,
                                }
                            });
                        }
                    }
                    // While record+play is active a batch drag (a family-map
                    // ring, an envelope) prints like a single knob: latch every
                    // param and leave the base values untouched.
                    if name == "set-instrument-param-batch"
                        && ctx.shared.selected_neural_neurons.lock().unwrap().is_empty()
                    {
                        let targets = commands
                            .iter()
                            .filter_map(|command| match command {
                                app::AppCommand::SetInstrumentParam {
                                    param_idx, value, ..
                                } => Some((PrintTarget::Instrument { param_idx: *param_idx }, *value)),
                                _ => None,
                            })
                            .collect::<Vec<_>>();
                        if try_latch_param_print(ctx.shared, track, &targets) {
                            return;
                        }
                    }
                    let result = if name == "set-instrument-plock-batch" {
                        let gesture = map_string(map, "gesture")
                            .unwrap_or_else(|| "instrument-envelope".to_string());
                        let label = map_string(map, "label")
                            .unwrap_or_else(|| "Set instrument envelope".to_string());
                        app::edit::apply_coalesced_device_plock_batch(
                            &mut app,
                            &commands,
                            &gesture,
                            &label,
                        )
                    } else {
                        let gesture = map_string(map, "gesture")
                            .unwrap_or_else(|| "instrument-envelope".to_string());
                        let label = map_string(map, "label")
                            .unwrap_or_else(|| "Set instrument envelope".to_string());
                        app::edit::apply_coalesced_device_value_batch(
                            &mut app,
                            &commands,
                            &gesture,
                            &label,
                        )
                    };
                    match result {
                        Ok(_) if map_bool(map, "commit") => {
                            app::edit::finish_active_gesture(&mut app);
                            fx_epoch.fetch_add(1, Ordering::Relaxed);
                            ui_epoch.fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(_) => {}
                        Err(error) => editor.handle_host_event(HostEvent::Error(
                            format!("instrument parameter batch failed: {error:?}"),
                        )),
                    }
                }
            }
        }
        _ => {}
    }
}

fn try_record_take_rack_macro(
    shared: &SharedHandles,
    editor: &mut Editor,
    app: &mut app::App,
    map: &HashMap<String, Rc<RefCell<Value>>>,
) -> bool {
    let (Some(track), Some(macro_idx), Some(value)) = (
        map_usize(map, "track"), map_usize(map, "id"), map_number(map, "value"),
    ) else { return false };
    if !shared.recording.load(Ordering::Relaxed) || !shared.state.is_playing()
        || !shared.record_armed.lock().unwrap().get(track).copied().unwrap_or(false)
    {
        return false;
    }
    app.stamp_recording_kind_for_note();
    if !app.take_recording_active() { return false; }
    let result = sequencer::sequencer::RackMacroId::from_index(macro_idx)
        .ok_or_else(|| "invalid rack macro".to_string())
        .and_then(|id| app.take_record_rack_macro(track, id, value as f32, Instant::now()));
    // The knob shows the take's value through `rack-macro.value`.
    if let Err(error) = result {
        editor.handle_host_event(HostEvent::Error(error));
    }
    // Never fall through into scene-pattern printing during a take, even
    // if no record clock was available for this input.
    true
}

fn try_latch_rack_slot_param_print(
    shared: &SharedHandles,
    track: usize,
    slot_idx: usize,
    param: RackSlotParam,
    value: f32,
) -> bool {
    try_latch_param_print(
        shared,
        track,
        &[(PrintTarget::RackSlotParam { slot_idx, param }, param.clamp(value))],
    )
}

fn rack_slot_effect_print_value(
    app: &app::App,
    track: usize,
    rack_slot_idx: usize,
    effect_slot_idx: usize,
    param_idx: usize,
    value: f32,
) -> Option<f32> {
    app.rack_slot_effect_snapshot(track, rack_slot_idx)
        .ok()
        .and_then(|slot| slot.effect_descriptors.get(effect_slot_idx).cloned())
        .and_then(|descriptor| descriptor.params.get(param_idx).cloned())
        .filter(|param| {
            !matches!(
                param.host_control,
                Some(sequencer::effects::HostControl::FxSidechain { .. })
            ) && !sequencer::instruments::voice_modulator::is_envelope_source_param_value(
                param.node_param_idx,
                value,
            )
        })
        .map(|param| param.clamp(value))
}

/// Whether the displayed step already carries a p-lock on `param_idx` of a
/// rack slot's instrument. Decides whether a lock write can change the *step*
/// row set (first write) or is a later drag event of an existing lock.
fn rack_slot_instrument_plock_exists(
    slot: &sequencer::sequencer::RackSlotSnapshot,
    step: usize,
    param_idx: usize,
) -> bool {
    slot.instrument_slot
        .plocks
        .get(step)
        .and_then(|row| row.get(param_idx))
        .copied()
        .flatten()
        .is_some()
}

/// Rack-slot effect counterpart of [`rack_slot_instrument_plock_exists`].
fn rack_slot_effect_plock_exists(
    state: &Arc<SequencerState>,
    track: usize,
    rack_slot: usize,
    effect_slot: usize,
    param_idx: usize,
    display_step: Option<usize>,
) -> bool {
    let Some(step) = display_step else {
        return false;
    };
    state
        .pattern
        .rack_tracks
        .lock()
        .unwrap()
        .get(track)
        .and_then(Option::as_ref)
        .and_then(|rack| rack.slots.get(rack_slot))
        .and_then(|slot| slot.effect_slots.get(effect_slot))
        .and_then(|effect| effect.plocks.get(step))
        .and_then(|row| row.get(param_idx))
        .copied()
        .flatten()
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{BTreeSet, HashSet};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    const TRACK: usize = 0;
    const SLOT: usize = 0;
    const STEP: usize = 3;
    /// builtin sampler param 0 = `attack`, continuous.
    const PARAM: usize = 0;

    fn number_payload(entries: &[(&str, f64)]) -> Value {
        Value::Map(
            entries
                .iter()
                .map(|(key, value)| {
                    (
                        (*key).to_string(),
                        Rc::new(RefCell::new(Value::Number(*value))),
                    )
                })
                .collect(),
        )
    }

    /// One-track app whose track 0 is a one-slot sampler Instrument Rack,
    /// plus the real `SharedHandles`/`LoopCtx` seam, so tests drive the
    /// production `dispatch_custom_host_command` path rather than a helper.
    struct RackHarness {
        state: Arc<sequencer::sequencer::SequencerState>,
        app: app::App,
        editor: Editor,
        shared: SharedHandles,
        sessions: EditSessionState,
        frame: FrameDiffState,
        gesture: GestureState,
        meters: MeterCache,
        track_names: Vec<String>,
    }

    impl RackHarness {
        fn new(selected_steps: HashSet<usize>) -> Self {
            Self::with_tracks(selected_steps, 1)
        }

        fn with_tracks(selected_steps: HashSet<usize>, tracks: usize) -> Self {
            let state = Arc::new(sequencer::sequencer::SequencerState::new(
                tracks,
                (0..tracks).map(|_| sequencer::sequencer::default_empty_effect_chain()).collect(),
            ));
            let (keyboard_tx, _keyboard_rx) = std::sync::mpsc::channel();
            let mut app = app::App::new(
                state.clone(),
                sequencer::audiograph::LiveGraphPtr(std::ptr::null_mut()),
                44_100,
                app::AudioBuses {
                    bus_l_id: 0,
                    bus_r_id: 0,
                    default_bus_nodes: Vec::new(),
                    bus_effect_runtime: Arc::new(Mutex::new(Arc::new(Vec::new()))),
                    reverb_bus_id: 0,
                    reverb_node_id: 0,
                },
                Arc::new(sequencer::recorder::MasterRecorder::new(44_100, 2)),
                keyboard_tx.clone(),
            );
            app.tracks = (0..tracks).map(|i| format!("Track {}", i + 1)).collect();
            app.track_registry =
                sequencer::sequencer::TrackRegistry::for_legacy_track_count(tracks).unwrap();

            let sampler_descriptor = sequencer::effects::EffectDescriptor::builtin_sampler();
            state.set_rack_track_for_all_pattern_snapshots(
                TRACK,
                sequencer::sequencer::RackTrackSnapshot::new(
                    vec![sequencer::sequencer::RackSlotSnapshot {
                        id: 0,
                        instrument_type: sequencer::sequencer::InstrumentType::Sampler,
                        instrument_run_mode:
                            sequencer::sequencer::CustomInstrumentRunMode::Instrument,
                        instrument_base_note_offset: 0.0,
                        choke_group: None,
                        gain: 1.0,
                        pan: 0.0,
                        mute: false,
                        solo: false,
                        enabled: true,
                        max_polyphony: 8,
                        param_plocks: sequencer::sequencer::RackSlotParamPlocks::new(),
                        instrument_slot:
                            sequencer::effects::EffectSlotSnapshot::new_default_with_modulator(
                                &sampler_descriptor,
                                46,
                                0,
                            ),
                        effect_slots: sequencer::sequencer::RackSlotSnapshot::empty_effect_slots(),
                        effect_descriptors:
                            sequencer::effects::EffectDescriptor::default_full_chain(),
                        custom_effect_names:
                            sequencer::sequencer::RackSlotSnapshot::empty_effect_names(),
                        track_sound_state: sequencer::sequencer::TrackSoundState::default(),
                        sample_id: Some((1, "test.wav".to_string(), 44_100)),
                    }],
                    sequencer::sequencer::default_rack_macros(),
                ),
            );

            let runtime = Runtime::new();
            let editor = Editor::new(runtime, eseqlisp::EditorConfig::default());

            let sample_db = sequencer::sample_db::SampleDb::open_in_memory()
                .expect("open in-memory sample db");
            let shared = SharedHandles {
                state: state.clone(),
                lg_raw: std::ptr::null_mut(),
                current_track: Arc::new(AtomicUsize::new(TRACK)),
                selected_tracks: Arc::new(Mutex::new(HashSet::new())),
                selected_steps: Arc::new(Mutex::new(selected_steps)),
                selected_neural_neurons: Arc::new(Mutex::new(BTreeSet::new())),
                piano_roll_selection: Arc::new(Mutex::new(HashSet::new())),
                piano_roll_move_state: Arc::new(Mutex::new(None)),
                piano_roll_focus: super::super::super::new_shared_piano_roll_focus(),
                step_clipboard: Arc::new(Mutex::new(None)),
                ui_epoch: Arc::new(AtomicUsize::new(0)),
                fx_epoch: Arc::new(AtomicUsize::new(0)),
                ui_invalidations: Arc::new(UiInvalidationQueue::new()),
                active_delete_target: Arc::new(Mutex::new(None)),
                active_delete_target_version: Arc::new(AtomicUsize::new(0)),
                auto_follow_override_until: Arc::new(Mutex::new(None)),
                track_pan_ids: Arc::new(Mutex::new(Vec::new())),
                track_collapsed: Arc::new(Mutex::new(app.track_collapsed.clone())),
                bus_state: Arc::new(Mutex::new(app.buses.clone())),
                bus_node_ids: Arc::new(Mutex::new(app.graph.bus_node_ids.clone())),
                track_groups: Arc::new(Mutex::new(app.groups.clone())),
                record_armed: Arc::new(Mutex::new(vec![false; tracks])),
                armed_rack: Arc::new(Mutex::new(None)),
                recording: Arc::new(AtomicBool::new(false)),
                master_recording: Arc::new(AtomicBool::new(false)),
                held_notes: Arc::new(Mutex::new(Vec::new())),
                roll_record: Arc::new(Mutex::new(RollRecordBuffer::default())),
                step_print: Arc::new(Mutex::new(StepPrintState::default())),
                keyboard_octave: Arc::new(AtomicI32::new(0)),
                sample_browser: Rc::new(RefCell::new(DebouncedSampleBrowser::new(
                    sample_db,
                    Duration::from_millis(100),
                ))),
                keyboard_tx,
                accumulator_names: Arc::new(Mutex::new(Vec::new())),
                piano_roll_clipboard: super::super::super::new_piano_roll_clipboard(),
                arrangement_clipboard: app::song_region::new_arrangement_clipboard(),
            };
            let meters = MeterCache {
                cached_peak_l_level: 0.0,
                cached_peak_r_level: 0.0,
                cached_track_peak_levels: vec![[0.0; 2]; tracks],
                cached_bus_peak_levels: Vec::new(),
                cached_modulator_phases: Vec::new(),
                cached_modulator_levels: Vec::new(),
                cached_mod_port_levels: Default::default(),
                cached_mod_display_values: Default::default(),
                watched_display_modulators: std::collections::HashSet::new(),
                mod_display_poll_fx_epoch: usize::MAX,
                mod_display_poll_track: None,
                cached_cpu_load_bits: 0.0f32.to_bits(),
                last_meter_poll_at: Instant::now(),
                last_cpu_ui_poll_at: Instant::now(),
                last_voice_count_log_at: Instant::now(),
            };
            let track_names = app.tracks.clone();
            Self {
                state,
                app,
                editor,
                shared,
                sessions: EditSessionState::default(),
                frame: FrameDiffState::default(),
                gesture: GestureState::default(),
                meters,
                track_names,
            }
        }

        fn dispatch(&mut self, name: &str, payload: Value) {
            let mut ctx = LoopCtx {
                sessions: &mut self.sessions,
                meters: &mut self.meters,
                frame: &mut self.frame,
                gesture: &mut self.gesture,
                track_names: &mut self.track_names,
                shared: &self.shared,
            };
            dispatch_custom_host_command(name, payload, &mut self.app, &mut self.editor, &mut ctx);
        }

        fn epochs(&self) -> (usize, usize) {
            (
                self.shared.ui_epoch.load(Ordering::Relaxed),
                self.shared.fx_epoch.load(Ordering::Relaxed),
            )
        }

        fn slot_plock(&self, step: usize, param_idx: usize) -> Option<f32> {
            rack_slot_snapshot_for_host(&self.state, TRACK, SLOT)
                .and_then(|slot| slot.instrument_slot.plocks.get(step).cloned())
                .and_then(|row| row.get(param_idx).copied().flatten())
        }

        fn slot_param_payload(user_value: f64) -> Value {
            number_payload(&[
                ("track", TRACK as f64),
                ("slot", SLOT as f64),
                ("param-idx", PARAM as f64),
                ("value", user_value),
            ])
        }
    }

    fn eq8_harness(selected: bool) -> RackHarness {
        let mut h = RackHarness::with_tracks(
            if selected { HashSet::from([STEP, STEP + 1]) } else { HashSet::new() },
            9,
        );
        let descriptor = sequencer::effects::EffectDescriptor::builtin_eq8();
        let mut rack = h.state.pattern.rack_tracks.lock().unwrap()[TRACK].clone().unwrap();
        rack.slots[SLOT].effect_descriptors[0] = descriptor.clone();
        rack.slots[SLOT].effect_slots[0] =
            sequencer::effects::EffectSlotSnapshot::new_default(&descriptor, 0);
        // A second slot proves edits stay with their rack owner.
        rack.slots.push(rack.slots[0].clone());
        h.state.set_rack_track_for_all_pattern_snapshots(TRACK, rack);
        h.state.transport.playing.store(true, Ordering::Relaxed);
        let rt = h.editor.runtime_mut();
        rt.register_native("seq-has-selection?", move |_, _| Ok(Value::Bool(selected)));
        for file in ["effects/param-controls.lisp", "effects/builtin/filter-core.lisp", "effects/builtin/eq8.lisp"] {
            let source = std::fs::read_to_string(
                sequencer::app_paths::app_paths().ui_dir().join(file),
            ).unwrap();
            rt.eval_str(&source).unwrap();
        }
        // Only the host selection clear is irrelevant to this gesture test.
        rt.eval_str("(def eseq.effects.panel-frame/fx-clear-selected-effect () nil)").unwrap();
        // No eseq.kinds params here: the batch sends its (unit-free EQ)
        // values as they are instead of converting each through its param.
        rt.eval_str(
            "(def eseq.effects.param-controls/effect-param-updates (fx pairs)
               (map (lambda (pair) (dict :param-idx (get (nth pair 0) :idx) :value (nth pair 1))) pairs))",
        )
        .unwrap();
        rt.eval_str(r#"
          (def eq8-test-params
            (list (dict :name "b1 freq" :idx 3)
                  (dict :name "b1 gain" :idx 4)
                  (dict :name "b1 q" :idx 5)))
          (def eq8-test-fx (dict :rack-fx true :track-idx 0 :rack-slot 0 :slot-idx 0))
        "#).unwrap();
        h
    }

    fn eq8_action(h: &mut RackHarness, frequency: f64, commit: bool) {
        let event = if commit { "commit-band" } else { "change-band" };
        h.editor.runtime_mut().eval_str(&format!(
            "(eseq.effects.builtin.eq8/handle-action eq8-test-fx eq8-test-params (dict :type :{event} :id 0 :freq {frequency} :gain 6 :q 1.5))"
        )).unwrap();
        let commands = h.editor.drain_host_commands();
        assert_eq!(commands.len(), 1, "one EQ drag event must be one host batch: {commands:?}");
        for command in commands {
            let HostCommand::Custom { name, payload } = command else { panic!("custom EQ command"); };
            h.dispatch(&name, payload);
        }
    }

    #[test]
    fn rack_eq8_drag_is_one_gesture_and_publishes_only_the_edited_track() {
        let mut h = eq8_harness(false);
        let before = h.app.rack_slot_effect_snapshot(TRACK, SLOT).unwrap();
        let epochs = h.epochs();
        let scheduler = h.state.latest_scheduler_snapshot();
        for frequency in [200.0, 400.0, 800.0] {
            eq8_action(&mut h, frequency, false);
            assert_eq!(h.epochs(), epochs, "continuous EQ edits do not rebuild the panel");
            let published = h.state.latest_scheduler_snapshot();
            assert_eq!(&published.tracks[TRACK].rack_track.as_ref().unwrap()
                .slots[SLOT].effect_slots[0].defaults[3..6], &[frequency as f32, 6.0, 1.5],
                "new triggers must hear the current EQ while the point is held");
            for other_track in 1..9 {
                assert!(Arc::ptr_eq(&scheduler.tracks[other_track], &published.tracks[other_track]),
                    "an EQ drag must reuse every unrelated track snapshot");
            }
            assert_eq!(h.app.history.undo_len(), 0, "keep the whole drag pending");
            let slot = h.app.rack_slot_effect_snapshot(TRACK, SLOT).unwrap();
            assert_eq!(&slot.effect_slots[0].defaults[3..6], &[frequency as f32, 6.0, 1.5]);
        }
        eq8_action(&mut h, 800.0, true);
        assert!(h.app.history.active_gesture().is_none());
        assert_eq!(h.app.history.undo_len(), 1);
        assert!(!Arc::ptr_eq(&scheduler, &h.state.latest_scheduler_snapshot()));
        let after = h.app.rack_slot_effect_snapshot(TRACK, SLOT).unwrap();
        assert!(matches!(app::edit::undo(&mut h.app), app::history::HistoryReplay::Applied(_)));
        assert_eq!(h.app.rack_slot_effect_snapshot(TRACK, SLOT).unwrap().effect_slots[0].defaults,
            before.effect_slots[0].defaults);
        assert!(matches!(app::edit::redo(&mut h.app), app::history::HistoryReplay::Applied(_)));
        assert_eq!(h.app.rack_slot_effect_snapshot(TRACK, SLOT).unwrap().effect_slots[0].defaults,
            after.effect_slots[0].defaults);
        assert_eq!(h.app.rack_slot_effect_snapshot(TRACK, SLOT + 1).unwrap().effect_slots[0].defaults,
            before.effect_slots[0].defaults);
    }

    #[test]
    fn rack_eq8_plock_drag_batches_selection_and_preserves_defaults() {
        let mut h = eq8_harness(true);
        let before = h.app.rack_slot_effect_snapshot(TRACK, SLOT).unwrap();
        eq8_action(&mut h, 400.0, false);
        let epochs = h.epochs();
        eq8_action(&mut h, 800.0, false);
        assert_eq!(h.epochs(), epochs, "existing lock drag does not rebuild the panel");
        eq8_action(&mut h, 800.0, true);
        assert_eq!(h.app.history.undo_len(), 1);
        let slot = h.app.rack_slot_effect_snapshot(TRACK, SLOT).unwrap();
        assert_eq!(slot.effect_slots[0].defaults, before.effect_slots[0].defaults);
        for step in [STEP, STEP + 1] {
            assert_eq!(&[3, 4, 5].map(|param| slot.effect_slots[0].plocks.cell(step, param).copied()),
                &[Some(800.0), Some(6.0), Some(1.5)]);
        }
        assert!(matches!(app::edit::undo(&mut h.app), app::history::HistoryReplay::Applied(_)));
        assert_eq!(h.app.rack_slot_effect_snapshot(TRACK, SLOT).unwrap().effect_slots[0].plocks,
            before.effect_slots[0].plocks);
    }

    #[test]
    fn rack_eq8_recording_latches_the_whole_band_without_changing_defaults() {
        let mut h = eq8_harness(false);
        h.shared.recording.store(true, Ordering::Relaxed);
        h.state.pattern.patterns[TRACK].toggle_step(STEP);
        h.state.transport.track_playheads[TRACK].store(STEP as u32, Ordering::Relaxed);
        let before = h.app.rack_slot_effect_snapshot(TRACK, SLOT).unwrap();
        let epochs = h.epochs();
        eq8_action(&mut h, 800.0, false);
        let slot = h.app.rack_slot_effect_snapshot(TRACK, SLOT).unwrap();
        assert_eq!(slot.effect_slots[0].defaults, before.effect_slots[0].defaults);
        assert_eq!(slot.effect_slots[0].plocks, before.effect_slots[0].plocks);
        assert_eq!(h.epochs(), epochs);
        // The latch holds the whole band (the knobs show it through the
        // rack effect's `param.value`).
        for (param_idx, value) in [(3, 800.0), (4, 6.0), (5, 1.5)] {
            let target = PrintTarget::RackSlotEffect {
                rack_slot_idx: SLOT,
                effect_slot_idx: 0,
                param_idx,
            };
            assert_eq!(
                h.shared.step_print.lock().unwrap().latched(TRACK, target),
                Some(value)
            );
        }
        // The scheduler clock schedules STEP under the held latch.
        h.state.print_boundary_log.record(TRACK, STEP);
        assert!(tick_step_print(&mut h.app, &h.shared).printed);
        let slot = h.app.rack_slot_effect_snapshot(TRACK, SLOT).unwrap();
        assert_eq!(&[3, 4, 5].map(|param| slot.effect_slots[0].plocks.cell(STEP, param).copied()),
            &[Some(800.0), Some(6.0), Some(1.5)]);
        assert_eq!(slot.effect_slots[0].defaults, before.effect_slots[0].defaults);
        assert_eq!(h.app.history.undo_len(), 0, "printing belongs to the recording take");
        h.shared.step_print.lock().unwrap().release_device_param_gesture(&h.state);
        assert!(!h.shared.step_print.lock().unwrap().armed());
    }

    fn eq8_batch_payload(updates: &[(usize, f64)]) -> Value {
        let Value::Map(mut map) = number_payload(&[
            ("track", TRACK as f64), ("rack-slot", SLOT as f64), ("effect-slot", 0.0),
        ]) else { unreachable!() };
        map.insert("updates".to_string(), Rc::new(RefCell::new(Value::List(
            updates.iter().map(|&(param, value)| Rc::new(RefCell::new(
                number_payload(&[("param-idx", param as f64), ("value", value)]),
            ))).collect(),
        ))));
        Value::Map(map)
    }

    #[test]
    fn rack_eq8_batch_rejects_invalid_updates_before_any_mutation() {
        for recording in [false, true] {
            let mut h = eq8_harness(false);
            h.shared.recording.store(recording, Ordering::Relaxed);
            let before = h.app.rack_slot_effect_snapshot(TRACK, SLOT).unwrap();
            let scheduler = h.state.latest_scheduler_snapshot();
            for invalid in [(999, 6.0), (4, f64::NAN)] {
                h.dispatch("set-rack-slot-effect-param-batch",
                    eq8_batch_payload(&[(3, 800.0), invalid]));
                assert_eq!(h.app.rack_slot_effect_snapshot(TRACK, SLOT).unwrap().effect_slots[0].defaults,
                    before.effect_slots[0].defaults);
                assert!(h.app.history.active_gesture().is_none());
                assert!(!h.shared.step_print.lock().unwrap().armed());
                assert!(Arc::ptr_eq(&scheduler, &h.state.latest_scheduler_snapshot()));
            }
        }
    }

    #[test]
    #[ignore = "release-mode nine-track EQ8 host-dispatch comparison; no audio device or GPU"]
    fn rack_eq8_drag_dispatch_perf() {
        let mut scalar = eq8_harness(false);
        let mut batch = eq8_harness(false);
        let mut scalar_times = Vec::new();
        let mut batch_times = Vec::new();
        let mut scalar_publishes = 0;
        for index in 0..48 {
            let updates = [(3, 200.0 + index as f64 * 20.0), (4, index as f64 * 0.1), (5, 1.5)];
            // Alternate order to keep thermal/load drift from favoring a path.
            for batched in if index % 2 == 0 { [false, true] } else { [true, false] } {
                let h = if batched { &mut batch } else { &mut scalar };
                let commands = if batched {
                    vec![("set-rack-slot-effect-param-batch", eq8_batch_payload(&updates))]
                } else {
                    updates.iter().map(|&(param, value)| ("set-rack-slot-effect-param", number_payload(&[
                        ("track", TRACK as f64), ("rack-slot", SLOT as f64),
                        ("effect-slot", 0.0), ("param", param as f64), ("value", value),
                    ]))).collect()
                };
                let scheduler = h.state.latest_scheduler_snapshot();
                let started = Instant::now();
                for (name, payload) in commands { h.dispatch(name, payload); }
                let elapsed = started.elapsed().as_secs_f64() * 1_000.0;
                let published = h.state.latest_scheduler_snapshot();
                let whole_project_published = !Arc::ptr_eq(&scheduler.tracks[1], &published.tracks[1]);
                if batched {
                    assert!(!whole_project_published, "batch drag must not publish the whole project");
                    assert_eq!(published.tracks[TRACK].rack_track.as_ref().unwrap()
                        .slots[SLOT].effect_slots[0].defaults[3], updates[0].1 as f32);
                } else if whole_project_published {
                    scalar_publishes += 1;
                }
                if index >= 8 {
                    if batched { batch_times.push(elapsed); } else { scalar_times.push(elapsed); }
                }
            }
        }
        scalar_times.sort_by(f64::total_cmp);
        batch_times.sort_by(f64::total_cmp);
        eprintln!("EQ8 nine-track host dispatch: scalar median={:.3}ms p95={:.3}ms; batch median={:.3}ms p95={:.3}ms; events recapturing unrelated tracks: scalar={scalar_publishes}/48, batch=0/48",
            scalar_times[20], scalar_times[38], batch_times[20], batch_times[38]);
        assert!(scalar_publishes > 0, "the comparison must exercise the original publication cost");
    }

    #[test]
    fn arrangement_ui_and_midi_macro_turns_bypass_pattern_printing() {
        for midi in [false, true] {
            let mut h = RackHarness::new(HashSet::from([STEP]));
            h.app.set_arrangement_view_visible(true);
            h.state.transport.record_into_takes.store(true, Ordering::Relaxed);
            h.app.song_transport_mode = app::song_transport::SongTransportMode::SongPlayback;
            h.state.transport.playing.store(true, Ordering::Relaxed);
            h.shared.recording.store(true, Ordering::Relaxed);
            h.shared.record_armed.lock().unwrap()[TRACK] = true;
            // Hardware targets the armed rack even when UI focus is elsewhere.
            h.shared.current_track.store(TRACK + 1, Ordering::Relaxed);
            h.state.transport.record_clock.publish(0.0, Instant::now());
            h.state.transport.record_clock.publish(0.0, Instant::now());
            if midi {
                let rt = h.editor.runtime_mut();
                rt.register_native("seq-has-selection?", |_, _| Ok(Value::Bool(false)));
                rt.register_native("seq-armed-tracks", |_, _| Ok(Value::List(vec![Rc::new(RefCell::new(Value::Number(TRACK as f64)))])));
                rt.register_native("seq-track-is-rack?", |_, _| Ok(Value::Bool(true)));
                rt.register_native("seq-rack-macro-value", |_, _| Ok(Value::Number(0.0)));
                let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../content/ui/midi.lisp");
                rt.eval_str(&std::fs::read_to_string(path).unwrap()).unwrap();
                rt.eval_str("(eseq.midi/midi-map (eseq.midi/cc 14) (eseq.midi/rack-macro 0))").unwrap();
                assert!(dispatch_midi_to_lisp(&mut h.editor, &sequencer::midi_input::MidiInputEvent {
                    port: 0,
                    message: sequencer::midi_input::MidiMessage::ControlChange {
                        channel: 0, controller: 14, value: 127,
                    },
                }));
                for command in h.editor.drain_host_commands() {
                    if let HostCommand::Custom { name, payload } = command {
                        h.dispatch(&name, payload);
                    }
                }
            } else {
                h.dispatch("set-rack-macro-plock", number_payload(&[
                    ("track", TRACK as f64), ("id", 0.0), ("value", 1.0),
                ]));
            }
            assert!(h.app.take_recording_active());
            assert_eq!(h.state.take_rack_macro_override.values_for_track(TRACK)[0], Some(1.0));
            assert!(!h.shared.step_print.lock().unwrap().armed());
            let rack = h.state.pattern.rack_tracks.lock().unwrap()[TRACK].clone().unwrap();
            assert_eq!(rack.macros[0].value, 0.0);
            // The knob shows the take's override (`rack-macro.value`).
            assert!(rack.macros[0].plocks.iter().all(Option::is_none));
        }
    }

    #[test]
    fn rack_slot_base_note_drag_triggers_no_resync() {
        // The rack's pitch control binds the slot device's
        // `base-note-display` (the host kinds push it).
        let mut h = RackHarness::new(HashSet::new());
        for value in [-3.0f64, -12.0, 7.0, 99.0] {
            let before = h.epochs();
            h.dispatch("set-rack-slot-base-note", number_payload(&[
                ("track", TRACK as f64), ("slot", SLOT as f64), ("value", value),
            ]));
            let expected = value.clamp(-48.0, 48.0);
            let slot = rack_slot_snapshot_for_host(&h.state, TRACK, SLOT).unwrap();
            assert_eq!(slot.instrument_base_note_offset as f64, expected);
            assert!(slot.track_sound_state.dirty);
            assert_eq!(h.epochs(), before, "pitch drags must not trigger a full UI sync");
        }
    }

    /// A continuous rack-slot knob drag with a step selected (eseq-lf72).
    /// Only the FIRST write of the lock may run the epoch-driven resync (it
    /// adds a *step* row and lights the step-grid tick); every later drag
    /// event must repaint through the bound param alone — the per-event
    /// `fx_epoch` bump rebuilt every rack slot panel per mouse move. Drives
    /// the real `dispatch_custom_host_command` -> `rack::handle` seam.
    #[test]
    fn rack_slot_instrument_plock_drag_resyncs_once() {
        let mut h = RackHarness::new(HashSet::from([STEP]));
        let descriptor = sequencer::effects::EffectDescriptor::builtin_sampler();
        let param = descriptor.params[PARAM].clone();
        assert!(
            matches!(param.kind, sequencer::effects::ParamKind::Continuous { .. }),
            "the probe param must be continuous"
        );

        // First drag event: creates the lock.
        let before = h.epochs();
        h.dispatch("set-rack-slot-instrument-plock", RackHarness::slot_param_payload(0.42));
        let expected = param.clamp(param.user_input_to_stored(0.42));
        assert_eq!(
            h.slot_plock(STEP, PARAM),
            Some(expected),
            "the handler must write the rack-slot instrument p-lock"
        );
        let after_first = h.epochs();
        assert_eq!(
            after_first.1, before.1,
            "a continuous p-lock write must never bump fx_epoch (that rebuilds the whole *fx* rack panel)"
        );
        assert_eq!(
            after_first.0,
            before.0 + 1,
            "the first write of a lock runs the epoch-driven resync exactly once"
        );
        assert_ne!(
            plock_variant_step_render_values(&h.state, TRACK)[STEP].kind,
            0,
            "the first lock write gives the step a p-lock tick (`step.lock-kind`)"
        );

        // Later drag events of the same gesture: no resync.
        for (i, user_value) in [0.5f64, 0.61, 0.33].into_iter().enumerate() {
            let before = h.epochs();
            h.dispatch(
                "set-rack-slot-instrument-plock",
                RackHarness::slot_param_payload(user_value),
            );
            let expected = param.clamp(param.user_input_to_stored(user_value as f32));
            assert_eq!(h.slot_plock(STEP, PARAM), Some(expected), "drag event {i}");
            assert_eq!(
                h.epochs(),
                before,
                "drag event {i} of an existing lock must not bump ui_epoch or fx_epoch"
            );
        }
    }

    /// The no-selection base-value drag on a rack slot knob went through the
    /// same helper, whose unconditional `ui_epoch` bump resynced the whole UI
    /// per drag event.
    #[test]
    fn rack_slot_instrument_param_drag_never_bumps_epochs() {
        let mut h = RackHarness::new(HashSet::new());
        let descriptor = sequencer::effects::EffectDescriptor::builtin_sampler();
        let param = descriptor.params[PARAM].clone();
        for user_value in [0.42f64, 0.5, 0.61] {
            let before = h.epochs();
            h.dispatch(
                "set-rack-slot-instrument-param",
                RackHarness::slot_param_payload(user_value),
            );
            let expected = param.clamp(param.user_input_to_stored(user_value as f32));
            let stored = rack_slot_snapshot_for_host(&h.state, TRACK, SLOT)
                .and_then(|slot| slot.instrument_slot.defaults.get(PARAM).copied());
            assert_eq!(stored, Some(expected), "the handler must write the slot base value");
            assert_eq!(
                h.epochs(),
                before,
                "a continuous base-value drag must not bump ui_epoch or fx_epoch"
            );
        }
    }

    /// eseq-bw9v: the slot-number toggle drives the real host-command seam.
    /// Disabling a slot lands in the live rack snapshot, flips the
    /// scheduler snapshot the audio thread reads, and bumps `fx_epoch` (the
    /// slot header reads the slot device's `enabled`).
    #[test]
    fn set_rack_slot_enabled_updates_the_snapshot() {
        let mut h = RackHarness::new(HashSet::new());
        let slot_enabled = |h: &RackHarness| {
            rack_slot_snapshot_for_host(&h.state, TRACK, SLOT).unwrap().enabled
        };
        let published_enabled = |h: &RackHarness| {
            h.state.latest_scheduler_snapshot().tracks[TRACK]
                .rack_track.as_ref().unwrap().slots[SLOT].enabled
        };
        assert!(slot_enabled(&h));
        let payload = |value: bool| {
            let mut map: std::collections::HashMap<String, Rc<RefCell<Value>>> =
                std::collections::HashMap::new();
            map.insert("track".into(), Rc::new(RefCell::new(Value::Number(TRACK as f64))));
            map.insert("slot".into(), Rc::new(RefCell::new(Value::Number(SLOT as f64))));
            map.insert("value".into(), Rc::new(RefCell::new(Value::Bool(value))));
            Value::Map(map.into_iter().collect())
        };
        let before = h.epochs();
        h.dispatch("set-rack-slot-enabled", payload(false));
        assert!(!slot_enabled(&h), "live rack snapshot carries the gate");
        assert!(!published_enabled(&h), "scheduler snapshot republished for the audio thread");
        assert!(h.epochs().1 > before.1, "the slot header is structural: fx_epoch must bump");

        h.dispatch("set-rack-slot-enabled", payload(true));
        assert!(slot_enabled(&h));
        assert!(published_enabled(&h));
    }

    /// The rack header's dot switches every slot at once, as one undo step.
    #[test]
    fn set_rack_enabled_switches_every_slot_in_one_undo_step() {
        let mut h = RackHarness::new(HashSet::new());
        let enabled = |h: &RackHarness| -> Vec<bool> {
            h.state.latest_scheduler_snapshot().tracks[TRACK]
                .rack_track.as_ref().unwrap().slots.iter().map(|slot| slot.enabled).collect()
        };
        let payload = |value: bool| {
            let mut map: std::collections::HashMap<String, Rc<RefCell<Value>>> =
                std::collections::HashMap::new();
            map.insert("track".into(), Rc::new(RefCell::new(Value::Number(TRACK as f64))));
            map.insert("value".into(), Rc::new(RefCell::new(Value::Bool(value))));
            Value::Map(map.into_iter().collect())
        };
        h.state.publish_scheduler_snapshot();
        let slots = enabled(&h).len();
        assert!(slots > 0 && enabled(&h).iter().all(|on| *on));
        let before = h.epochs();
        h.dispatch("set-rack-enabled", payload(false));
        assert_eq!(enabled(&h), vec![false; slots], "every slot is parked");
        assert!(h.epochs().1 > before.1, "the rack header is structural: fx_epoch must bump");

        assert!(matches!(app::edit::undo(&mut h.app), app::history::HistoryReplay::Applied(_)));
        assert_eq!(enabled(&h), vec![true; slots], "one undo restores every slot");
        assert!(matches!(app::edit::redo(&mut h.app), app::history::HistoryReplay::Applied(_)));
        h.dispatch("set-rack-enabled", payload(true));
        assert_eq!(enabled(&h), vec![true; slots]);
    }

    #[test]
    fn set_rack_slot_enabled_undo_and_redo_restore_the_flag() {
        let mut h = RackHarness::new(HashSet::new());
        let slot_enabled = |h: &RackHarness| {
            rack_slot_snapshot_for_host(&h.state, TRACK, SLOT).unwrap().enabled
        };
        let published_enabled = |h: &RackHarness| {
            h.state.latest_scheduler_snapshot().tracks[TRACK]
                .rack_track.as_ref().unwrap().slots[SLOT].enabled
        };
        let mut map: std::collections::HashMap<String, Rc<RefCell<Value>>> =
            std::collections::HashMap::new();
        map.insert("track".into(), Rc::new(RefCell::new(Value::Number(TRACK as f64))));
        map.insert("slot".into(), Rc::new(RefCell::new(Value::Number(SLOT as f64))));
        map.insert("value".into(), Rc::new(RefCell::new(Value::Bool(false))));
        h.dispatch("set-rack-slot-enabled", Value::Map(map.into_iter().collect()));
        assert!(!slot_enabled(&h));

        assert!(matches!(app::edit::undo(&mut h.app), app::history::HistoryReplay::Applied(_)));
        assert!(slot_enabled(&h), "undo re-enables the live slot");
        assert!(published_enabled(&h), "undo republishes the enabled slot");
        assert!(matches!(app::edit::redo(&mut h.app), app::history::HistoryReplay::Applied(_)));
        assert!(!slot_enabled(&h), "redo parks the slot again");
        assert!(!published_enabled(&h), "redo republishes the parked slot");
    }

    #[test]
    fn rack_macro_panel_edits_are_undoable_and_a_drag_joins_one_entry() {
        use sequencer::sequencer::{
            RackMacroCurve, RackMacroId, RackMacroMapping, RackMacroTarget,
        };
        let mut h = RackHarness::new(HashSet::new());
        let id = RackMacroId::from_index(0).unwrap();
        let mapping = RackMacroMapping {
            target: RackMacroTarget::SlotParam {
                slot: SLOT,
                param: "gain".to_string(),
            },
            range_min: 0.0,
            range_max: 1.0,
            curve: RackMacroCurve::Linear,
        };
        h.app
            .map_rack_macro(TRACK, id, mapping)
            .expect("map the macro");
        // (name, value, range, curve) in the live rack and the pattern.
        let read = |h: &RackHarness| {
            let read = |rack_macro: &sequencer::sequencer::RackMacro| {
                let mapping = &rack_macro.mappings[0];
                let range = (mapping.range_min, mapping.range_max);
                (
                    rack_macro.name.clone(),
                    rack_macro.value,
                    range,
                    mapping.curve,
                )
            };
            let live = read(&h.state.live_rack_track_snapshot(TRACK).unwrap().macros[0]);
            let stored = h.state.with_project_scenes(|scenes| {
                let pattern = scenes.effective_pattern_id(TRACK).unwrap();
                read(&scenes.track_pools[TRACK].rack_macros(pattern).unwrap()[0])
            });
            assert_eq!(live, stored, "the live rack and the pattern agree");
            live
        };
        let start = read(&h);
        assert_eq!(
            start,
            (
                "Macro 1".to_string(),
                0.0,
                (0.0, 1.0),
                RackMacroCurve::Linear
            )
        );
        let undo = h.app.history.undo_len();
        // A knob drag: one entry, kept open until the release.
        for value in [0.2, 0.4, 0.6] {
            let payload = number_payload(&[("track", TRACK as f64), ("id", 0.0), ("value", value)]);
            h.dispatch("set-rack-macro-value", payload);
        }
        app::edit::finish_active_gesture(&mut h.app);
        assert_eq!(h.app.history.undo_len(), undo + 1, "the drag is one entry");
        assert_eq!(read(&h).1, 0.6);
        let Value::Map(mut rename) = number_payload(&[("track", TRACK as f64), ("id", 0.0)]) else {
            unreachable!()
        };
        let name = Rc::new(RefCell::new(Value::String("Tone".to_string())));
        rename.insert("name".to_string(), name);
        h.dispatch("rename-rack-macro", Value::Map(rename));
        app::edit::finish_active_gesture(&mut h.app);
        let range = number_payload(&[
            ("track", TRACK as f64),
            ("id", 0.0),
            ("mapping-idx", 0.0),
            ("min", 0.25),
            ("max", 0.75),
        ]);
        h.dispatch("set-rack-macro-range", range);
        app::edit::finish_active_gesture(&mut h.app);
        let Value::Map(mut curve) =
            number_payload(&[("track", TRACK as f64), ("id", 0.0), ("mapping-idx", 0.0)])
        else {
            unreachable!()
        };
        let exp = Rc::new(RefCell::new(Value::String("exp".to_string())));
        curve.insert("curve".to_string(), exp);
        h.dispatch("set-rack-macro-curve", Value::Map(curve));
        app::edit::finish_active_gesture(&mut h.app);
        let edited = ("Tone".to_string(), 0.6, (0.25, 0.75), RackMacroCurve::Exp);
        assert_eq!(read(&h), edited);
        assert_eq!(h.app.history.undo_len(), undo + 4, "one entry each");
        let published = |h: &RackHarness| {
            let snapshot = h.state.latest_scheduler_snapshot();
            let rack = snapshot.tracks[TRACK].rack_track.as_ref().unwrap();
            rack.macros[0].mappings[0].curve
        };
        assert_eq!(published(&h), RackMacroCurve::Exp);
        for expected in [
            (
                "Tone".to_string(),
                0.6,
                (0.25, 0.75),
                RackMacroCurve::Linear,
            ),
            ("Tone".to_string(), 0.6, (0.0, 1.0), RackMacroCurve::Linear),
            (
                "Macro 1".to_string(),
                0.6,
                (0.0, 1.0),
                RackMacroCurve::Linear,
            ),
            start.clone(),
        ] {
            let replay = app::edit::undo(&mut h.app);
            assert!(matches!(replay, app::history::HistoryReplay::Applied(_)));
            assert_eq!(read(&h), expected);
        }
        assert_eq!(
            published(&h),
            RackMacroCurve::Linear,
            "undo republishes a mapping"
        );
        for _ in 0..4 {
            let replay = app::edit::redo(&mut h.app);
            assert!(matches!(replay, app::history::HistoryReplay::Applied(_)));
        }
        assert_eq!(read(&h), edited);
        assert_eq!(published(&h), RackMacroCurve::Exp);
    }
}
