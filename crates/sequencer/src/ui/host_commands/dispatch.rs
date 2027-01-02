use crate::*;

/// Routes one drained `HostCommand::Custom` command to its domain module.
/// `return` inside handlers corresponds to the old `continue` targeting the
/// event loop's drain loop (nothing follows dispatch in that loop arm).
pub(crate) fn dispatch_custom_host_command(
    name: &str,
    payload: Value,
    app: &mut app::App,
    editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    if name != "set-note" {
        // A script note drag's pending frame lands before anything else.
        super::notes::flush_note_drag(app, editor, ctx);
    }
    match name {
        n if crate::retrospective::COMMANDS.contains(&n) => {
            crate::retrospective::handle(name, payload, app, editor);
            ctx.shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
        }
        n if super::menu_actions::COMMANDS.contains(&n) => super::menu_actions::handle(name, payload, app, editor, ctx),
        n if super::export::COMMANDS.contains(&n) => super::export::handle(name, payload, app, editor, ctx),
        n if super::file_menu::COMMANDS.contains(&n) => super::file_menu::handle(name, payload, app, editor, ctx),
        n if super::step_history::COMMANDS.contains(&n) => super::step_history::handle(name, payload, app, editor, ctx),
        n if super::track_settings::COMMANDS.contains(&n) => super::track_settings::handle(name, payload, app, editor, ctx),
        n if super::tracks::COMMANDS.contains(&n) => super::tracks::handle(name, payload, app, editor, ctx),
        n if super::scenes::COMMANDS.contains(&n) => super::scenes::handle(name, payload, app, editor, ctx),
        n if super::scene_banks::COMMANDS.contains(&n) => super::scene_banks::handle(name, payload, app, editor, ctx),
        n if super::scene_slots::COMMANDS.contains(&n) => super::scene_slots::handle(name, payload, app, editor, ctx),
        n if super::graph_node_processes::COMMANDS.contains(&n) => super::graph_node_processes::handle(name, payload, app, editor, ctx),
        n if super::graphs::COMMANDS.contains(&n) => super::graphs::handle(name, payload, app, editor, ctx),
        n if super::neural::COMMANDS.contains(&n) => super::neural::handle(name, payload, app, editor, ctx),
        n if super::song::COMMANDS.contains(&n) => super::song::handle(name, payload, app, editor, ctx),
        n if super::audio_tracks::COMMANDS.contains(&n) => super::audio_tracks::handle(name, payload, app, editor, ctx),
        n if super::arrangement::COMMANDS.contains(&n) => super::arrangement::handle(name, payload, app, editor, ctx),
        n if super::rack::COMMANDS.contains(&n) => super::rack::handle(name, payload, app, editor, ctx),
        n if super::sequencer_devices::COMMANDS.contains(&n) => {
            super::sequencer_devices::handle(name, payload, app, editor, ctx)
        }
        n if super::drum_rack_v2::COMMANDS.contains(&n) => super::drum_rack_v2::handle(name, payload, app, editor, ctx),
        n if super::rack_grooves::COMMANDS.contains(&n) => super::rack_grooves::handle(name, payload, app, editor, ctx),
        n if super::rack_kinds::COMMANDS.contains(&n) => super::rack_kinds::handle(name, payload, app, editor, ctx),
        n if super::instances::COMMANDS.contains(&n) => super::instances::handle(name, payload, app, editor, ctx),
        n if super::voice_pool::COMMANDS.contains(&n) => super::voice_pool::handle(name, payload, app, editor, ctx),
        n if super::instrument_params::COMMANDS.contains(&n) => super::instrument_params::handle(name, payload, app, editor, ctx),
        n if super::learn::COMMANDS.contains(&n) => super::learn::handle(name, payload, app, editor, ctx),
        n if super::explorer::COMMANDS.contains(&n) => super::explorer::handle(name, payload, app, editor, ctx),
        n if super::devices::COMMANDS.contains(&n) => super::devices::handle(name, payload, app, editor, ctx),
        n if super::lanes::COMMANDS.contains(&n) => super::lanes::handle(name, payload, app, editor, ctx),
        n if super::notes::COMMANDS.contains(&n) => super::notes::handle(name, payload, app, editor, ctx),
        n if super::focus_steps::COMMANDS.contains(&n) => super::focus_steps::handle(name, payload, app, editor, ctx),
        n if super::panel::COMMANDS.contains(&n) => super::panel::handle(name, payload, app, editor, ctx),
        n if super::effects::COMMANDS.contains(&n) => super::effects::handle(name, payload, app, editor, ctx),
        n if super::routing::COMMANDS.contains(&n) => super::routing::handle(name, payload, app, editor, ctx),
        n if super::samples::COMMANDS.contains(&n) => super::samples::handle(name, payload, app, editor, ctx),
        n if super::audio_clips::COMMANDS.contains(&n) => super::audio_clips::handle(name, payload, app, editor, ctx),
        n if super::sampler_retarget::COMMANDS.contains(&n) => super::sampler_retarget::handle(name, payload, app, editor, ctx),
        n if super::resample::COMMANDS.contains(&n) => super::resample::handle(name, payload, app, editor, ctx),
        n if super::sample_region::COMMANDS.contains(&n) => super::sample_region::handle(name, payload, app, editor, ctx),
        n if super::chop_to_pads::COMMANDS.contains(&n) => super::chop_to_pads::handle(name, payload, app, editor, ctx),
        n if super::factory_promote::COMMANDS.contains(&n) => super::factory_promote::handle(name, payload, app, editor, ctx),
        n if super::sample_import::COMMANDS.contains(&n) => super::sample_import::handle(name, payload, app, editor, ctx),
        n if super::sampler_slices::COMMANDS.contains(&n) => super::sampler_slices::handle(name, payload, app, editor, ctx),
        n if super::scripts::COMMANDS.contains(&n) => super::scripts::handle(name, payload, app, editor, ctx),
        n if super::packages::COMMANDS.contains(&n) => super::packages::handle(name, payload, app, editor, ctx),
        n if super::plugin_export::COMMANDS.contains(&n) => super::plugin_export::handle(name, payload, app, editor, ctx),
        n if super::library_move::COMMANDS.contains(&n) => super::library_move::handle(name, payload, app, editor, ctx),
        n if super::audio_settings::COMMANDS.contains(&n) => super::audio_settings::handle(name, payload, app, editor, ctx),
        n if super::customize::COMMANDS.contains(&n) => super::customize::handle(name, payload, app, editor, ctx),
        n if super::drafts::COMMANDS.contains(&n) => super::drafts::handle(name, payload, app, editor, ctx),
        n if super::new_file::COMMANDS.contains(&n) => super::new_file::handle(name, payload, app, editor, ctx),
        n if super::shape_lab::COMMANDS.contains(&n) => super::shape_lab::handle(name, payload, app, editor, ctx),
        n if super::script_solves::COMMANDS.contains(&n) => super::script_solves::handle(name, payload, app, editor, ctx),
        n if super::agent::COMMANDS.contains(&n) => super::agent::handle(name, payload, app, editor, ctx),
        n if n == crate::agent_pane::project::SERVE_COMMAND => crate::agent_pane::project::serve_parked(app, editor, ctx),
        n if crate::agent_pane::COMMANDS.contains(&n) => {
            let host_views: Vec<_> = crate::edit_sessions::agent_pane_view(&ctx.sessions).into_iter().collect();
            crate::agent_pane::handle_command(name, &payload, editor, &host_views)
        }
        n if super::project::COMMANDS.contains(&n) => super::project::handle(name, payload, app, editor, ctx),
        n if super::project_import::COMMANDS.contains(&n) => super::project_import::handle(name, payload, app, editor, ctx),
        n if super::content_reload::COMMANDS.contains(&n) => super::content_reload::handle(name, payload, app, editor, ctx),
        n if super::instrument_authoring::COMMANDS.contains(&n) => super::instrument_authoring::handle(name, payload, app, editor, ctx),
        n if super::misc::COMMANDS.contains(&n) => super::misc::handle(name, payload, app, editor, ctx),
        other => {
            editor.handle_host_event(HostEvent::Status(format!(
                "Unknown host command: {other}"
            )));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn scene_bank_commands_are_registered_with_their_handler() {
        for command in [
            "create-scene-bank",
            "rename-scene-bank",
            "delete-scene-bank",
            "move-scene-to-scene-bank",
        ] {
            assert!(super::super::scene_banks::COMMANDS.contains(&command));
        }
    }

    #[test]
    fn sampler_slice_edit_command_is_registered_with_its_handler() {
        assert!(super::super::sampler_slices::COMMANDS.contains(&"edit-sampler-slice"));
    }

    #[test]
    fn sampler_range_batch_commands_are_registered_with_their_handler() {
        for command in [
            "set-instrument-param-batch",
            "set-instrument-plock-batch",
            "set-instrument-key-lock-batch",
            "set-rack-slot-instrument-param-batch",
            "set-rack-slot-instrument-plock-batch",
        ] {
            assert!(
                super::super::rack::COMMANDS.contains(&command),
                "{command} has an implementation in rack::handle and must be registered for dispatch"
            );
        }
    }
}
