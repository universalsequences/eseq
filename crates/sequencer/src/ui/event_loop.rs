use crate::*;
use eseqlisp::ui::host_loop::{HostLoopAction, HostLoopControl};

fn drive_host_loop(
    backend: &mut AppBackend,
    host: impl FnMut(&mut AppBackend, HostLoopAction)
        -> Result<HostLoopControl, Box<dyn std::error::Error>>,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    { backend.run_host_loop(host) }
    #[cfg(not(target_os = "macos"))]
    {
        let mut host = host;
        // The wgpu host retains its existing blocking poll inside each tick.
        loop {
            if host(backend, HostLoopAction::Tick)? == HostLoopControl::Exit { return Ok(()); }
        }
    }
}

/// How long input must be quiet before the palette's search walk runs: it
/// blocks the UI thread, so it stays out of the way of typing and drags.
const PALETTE_WARM_INPUT_QUIET: Duration = Duration::from_millis(300);

fn host_animation_active(editor: &Editor, backend: &AppBackend, gesture: &GestureState) -> bool {
    editor.visible_widgets_animating() || editor.toast_animating() || gesture.scroll_inertia.fling_active()
        // Kind `:on-tick` hooks and sample decodes for a retarget need frames
        // only while they run (spores-spec §5.3/§5.5).
        || editor.runtime().instance_ticks_active()
        || host_commands::sampler_retarget::loading()
        || host_commands::audio_clips::loading()
        || (!editor.visible_widget_layouts().is_empty()
            && eseqlisp::widget_render::sdf_widget::sdf_visual_animations_active(backend.time_seconds()))
}

fn sync_backend_zoom_and_grid(
    editor: &mut Editor,
    backend: &mut AppBackend,
    last_persisted_ui_zoom: &mut f32,
) -> (usize, usize) {
    let current_ui_zoom = editor.ui_zoom();
    if (current_ui_zoom - *last_persisted_ui_zoom).abs() > 1e-4 {
        *last_persisted_ui_zoom = current_ui_zoom;
        ui_prefs::save_ui_zoom(current_ui_zoom);
    }
    let ui_zoom_changed = backend.sync_ui_zoom(current_ui_zoom);
    let (cols, rows) = backend.viewport_size();
    let (cell_w, cell_h) = backend.cell_dimensions();
    editor.set_layout_cell_dimensions(cell_w, cell_h);
    if let Some((text_cell_w, text_cell_h)) = backend.sync_text_zoom(editor.text_zoom()) {
        editor.set_text_cell_dimensions(cell_w, cell_h, text_cell_w, text_cell_h);
    }
    if cell_w > 0.0 {
        editor.set_layout_aspect(cell_h / cell_w);
    }
    editor.update_tile_rects(cols as u16, rows as u16);
    if ui_zoom_changed {
        editor.mark_needs_redraw();
    }
    (cols, rows)
}

fn render_live_resize(
    editor: &mut Editor,
    backend: &mut AppBackend,
    frame_pacer: &mut frame_pacer::FramePacer,
    ui_loop_stats: &mut UiLoopStats,
) {
    backend.sync_ui_zoom(editor.ui_zoom());
    let (cols, rows) = backend.viewport_size();
    let (cell_w, cell_h) = backend.cell_dimensions();
    editor.set_layout_cell_dimensions(cell_w, cell_h);
    editor.update_tile_rects(cols as u16, rows as u16);
    let tiled_frame = eseqlisp::frame::build_tiled_render_frame_borderless(editor, cols, rows);
    match backend.render_tiled(&tiled_frame) {
        Ok(TiledRenderStatus::Presented) => {
            ui_loop_stats.benchmark.note_frame(true);
            editor.clear_needs_redraw();
            frame_pacer.frame_finished(Instant::now());
        }
        Ok(TiledRenderStatus::NotPresented) => {
            ui_loop_stats.benchmark.note_frame(false);
            eseqlisp::frame::requeue_unpresented_tiled_frame(editor, &tiled_frame);
        }
        Err(_) => {}
    }
}

type PendingPointerDrag = (crossterm::event::MouseEvent, (f32, f32));

/// Every scene slot an undo/redo entry rewrites, including the slot writes
/// nested inside a squashed authoring transaction.
pub(super) fn scene_slot_replay_targets(
    patch: &app::history::EditPatch,
) -> Vec<(sequencer::sequencer::SceneId, String)> {
    match patch {
        app::history::EditPatch::SceneSlot(patch) => vec![(patch.scene, patch.name.clone())],
        app::history::EditPatch::SceneSlots(patches) => {
            patches.iter().map(|patch| (patch.scene, patch.name.clone())).collect()
        }
        app::history::EditPatch::Composite(patches) => {
            patches.iter().flat_map(scene_slot_replay_targets).collect()
        }
        _ => Vec::new(),
    }
}

/// True when replaying the entry touches nothing but scene slots, so the
/// targeted reactive invalidation is the whole repaint and the full
/// topology/`ui_epoch` refresh can be skipped.
pub(super) fn patch_is_only_scene_slots(patch: &app::history::EditPatch) -> bool {
    match patch {
        app::history::EditPatch::SceneSlot(_) | app::history::EditPatch::SceneSlots(_) => true,
        app::history::EditPatch::Composite(patches) => {
            !patches.is_empty() && patches.iter().all(patch_is_only_scene_slots)
        }
        _ => false,
    }
}

/// True when replaying the entry needs no full topology/`ui_epoch` refresh:
/// scene-slot writes repaint through their targeted invalidation, and node
/// process-chain edits (eseq-waa9.23) and graph override edits (host kind
/// setters) republish the scheduler snapshot, whose version moves the tick's
/// tracked graph-read sweep, which re-runs exactly the readers of what moved
/// (the host kinds follow the scenes revision).
pub(super) fn patch_replays_with_targeted_refresh(patch: &app::history::EditPatch) -> bool {
    match patch {
        app::history::EditPatch::SceneSlot(_)
        | app::history::EditPatch::SceneSlots(_)
        | app::history::EditPatch::GraphNodeProcessChain(_)
        | app::history::EditPatch::GraphOverride(_) => true,
        app::history::EditPatch::Composite(patches) => {
            !patches.is_empty() && patches.iter().all(patch_replays_with_targeted_refresh)
        }
        _ => false,
    }
}

/// Re-dirty exactly the readers of the replayed slots. Slots that belong to a
/// pattern other than the live one are skipped: nothing on screen reads them.
fn repaint_scene_slot_history_targets(
    editor: &mut Editor,
    state: &sequencer::sequencer::SequencerState,
    targets: &[(sequencer::sequencer::SceneId, String)],
) {
    if targets.is_empty() {
        return;
    }
    let current = state.current_scene_id();
    let mut repainted = false;
    for (scene, name) in targets {
        if current != Some(*scene) {
            continue;
        }
        let epoch = state.current_scene_slots().epoch(name);
        match editor.runtime_mut().invalidate_reactive_source(
            sequencer::lisp_host::SCENE_SLOT_REACTIVE_NAMESPACE,
            name,
            Value::String(epoch.to_string()),
        ) {
            Ok(()) => repainted = true,
            Err(error) => editor.handle_host_event(HostEvent::Error(format!(
                "Scene-slot history repaint failed: {error:?}"
            ))),
        }
    }
    if repainted {
        editor.refresh_runtime_side_effects();
    }
}


fn flush_pending_pointer_drag(
    pending_drag: &mut Option<PendingPointerDrag>,
    mut dispatch: impl FnMut(crossterm::event::MouseEvent, f32, f32),
) -> bool {
    let Some((mouse, (precise_col, precise_row))) = pending_drag.take() else {
        return false;
    };
    dispatch(mouse, precise_col, precise_row);
    true
}

/// Resolve a widget drag that was handed to the OS (sample drag-out) and came
/// back: release it at `position` exactly like an in-window mouse-up, so it
/// hits the same drop targets and never reaches the external-file importer.
/// With no position the drag is just dropped.
fn finish_handed_off_widget_drag(editor: &mut Editor, position: Option<(f32, f32)>) {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    let Some((col, row)) = position else {
        editor.cancel_active_widget_drag();
        return;
    };
    if editor.active_widget_drag().is_none() {
        return;
    }
    for kind in [
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        let mouse = MouseEvent {
            kind,
            column: col as u16,
            row: row as u16,
            modifiers: KeyModifiers::NONE,
        };
        editor.handle_tiled_mouse_precise(mouse, col, row, 0);
    }
}

/// Route one touchpad scroll delta (pixels, at a precise cursor position) to
/// the editor: widgets first, then smooth sub-cell UI scrolling, then
/// accumulated line-scroll events. Shared by real input and the synthetic
/// deltas of an inertial fling so momentum behaves exactly like fingers.
fn apply_touchpad_scroll_delta(
    editor: &mut Editor,
    line_px: f32,
    scroll_accum_x: &mut f32,
    scroll_accum_y: &mut f32,
    (delta_x, delta_y): (f32, f32),
    (precise_col, precise_row): (f32, f32),
) {
    let widget_handled =
        editor.handle_tiled_touchpad_scroll(precise_col, precise_row, 0, delta_x, delta_y);
    if widget_handled {
        return;
    }

    // In UI mode, apply pixel deltas directly for smooth sub-cell scrolling.
    if editor.is_ui_scroll_mode() {
        let scroll_speed = 0.05; // cells per pixel-delta
        let delta_cells_y = delta_y * scroll_speed;
        let delta_cells_x = delta_x * scroll_speed;
        editor.apply_smooth_widget_scroll(delta_cells_x, delta_cells_y);
        return;
    }

    let threshold = line_px.max(20.0);
    let mut emit = |kind: crossterm::event::MouseEventKind| {
        let mouse = crossterm::event::MouseEvent {
            kind,
            column: precise_col as u16,
            row: precise_row as u16,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        editor.handle_tiled_mouse_precise(mouse, precise_col, precise_row, 0);
    };
    *scroll_accum_y += delta_y;
    while *scroll_accum_y > threshold {
        *scroll_accum_y -= threshold;
        emit(crossterm::event::MouseEventKind::ScrollUp);
    }
    while *scroll_accum_y < -threshold {
        *scroll_accum_y += threshold;
        emit(crossterm::event::MouseEventKind::ScrollDown);
    }
    *scroll_accum_x += delta_x;
    while *scroll_accum_x > threshold {
        *scroll_accum_x -= threshold;
        emit(crossterm::event::MouseEventKind::ScrollLeft);
    }
    while *scroll_accum_x < -threshold {
        *scroll_accum_x += threshold;
        emit(crossterm::event::MouseEventKind::ScrollRight);
    }
}

/// A pad of the armed rack was played live: an open `pads` tab focuses it
/// (and turns to its page) so its values are the ones shown. The Lisp side
/// ignores a pad of another member and a closed tab.
pub(crate) fn follow_played_rack_pad(editor: &mut Editor, note: i32) {
    let rt = editor.runtime_mut();
    let Some(follow) = rt.global_value("eseq.effects.pad-variants/follow-played-pad") else {
        return;
    };
    if matches!(rt.invoke(follow, vec![Value::Number(f64::from(note))]), Ok(Some(Value::Bool(true)))) {
        // `invoke` already ran the dirty reactives; no inline reactive cycle
        // here, which would cost every note of a roll across pads a relayout
        // ahead of the next key event.
        editor.refresh_runtime_side_effects();
        editor.mark_needs_redraw();
    }
}

/// The metal_seq event loop: input polling, gestures, async polling, and
/// host-command dispatch, ending each iteration in the reactive tick.
#[allow(clippy::too_many_lines)]
/// React to a live note press/release outcome the same way for every source
/// (musical typing, hardware MIDI). `blur_focus_on_trigger` says whether a
/// triggered note may drop widget focus: musical typing always may, because
/// it only reaches the live keyboard once no text widget has focus; hardware
/// MIDI skips that gate, so it must leave an in-progress text edit alone.
fn apply_live_note_outcome(
    outcome: RecordingKeyOutcome,
    blur_focus_on_trigger: bool,
    app: &mut app::App,
    editor: &mut Editor,
) {
    if outcome.triggered_note() && blur_focus_on_trigger {
        // A live key fired an armed track: the user is playing now, so drop
        // any widget focus left by an earlier click (e.g. a number picker),
        // the same way the transport flip does in the reactive tick.
        editor.blur_all_widget_focus();
    }
    if let Some(note) = crate::input::take_played_rack_pad() {
        follow_played_rack_pad(editor, note);
    }
    if outcome.recorded_take() {
        // Take-retargeted notes touch neither the live pattern nor the step
        // grid; the timeline preview updates at commit.
        editor.mark_needs_redraw();
    }
    if outcome.recorded() {
        // The recorded write bumped ui_epoch, and this same iteration ends in
        // the reactive tick, whose epoch-driven resync republishes the step
        // grid and refreshes the sequencer layout. Repeating that sync +
        // relayout inline here doubled the cost of every recorded release and
        // made fast chord stabs starve the next notes' key events on slow
        // machines.
        app.mark_recording_take_changed();
        editor.mark_needs_redraw();
    }
}

/// The production live-key gate and dispatch, shared by the event loop and latency probe.
pub(crate) fn dispatch_live_keyboard_event(
    editor: &mut Editor,
    app: &mut app::App,
    shared: &SharedHandles,
    key: &crossterm::event::KeyEvent,
) -> RecordingKeyOutcome {
    // Hold-capable sequence roll resolves through the
    // *sequencer* mode keymap on both press and release, even
    // when a transport/mixer click owns the active tile. The
    // named command is semantic; user lisp can move its key.
    let sequence_roll_binding = editor.buffer_mode_keybinding("*sequencer*", *key)
        == Some("eseq.seq-grid-mode/sequence-roll-hold");
    // Sequence roll and its rate keys are transport-wide:
    // neither requires an armed track. The active mode must opt
    // in, and editor focus still wins, through the gate below.
    let roll_rate_key = is_active_roll_rate_key(&shared.state, key);
    // An armed drum rack is an arm target too: with only the
    // rack armed the keys must still reach the live keyboard,
    // where they resolve to pads.
    let any_armed = shared.record_armed.lock().unwrap().iter().any(|a| *a)
        || shared.armed_rack.lock().unwrap().is_some();
    let recording_key_outcome = if (sequence_roll_binding
        || roll_rate_key
        || any_armed
        || held_note_for_key(&shared.held_notes, key))
        && should_route_to_live_keyboard(
            editor,
            key,
            &shared.held_notes,
            sequence_roll_binding,
        )
    {
        handle_recording_key(
            key,
            app,
            &shared.state,
            &shared.record_armed,
            &shared.armed_rack,
            &shared.recording,
            &shared.keyboard_tx,
            &shared.keyboard_octave,
            &shared.held_notes,
            &shared.roll_record,
            &shared.ui_invalidations,
            sequence_roll_binding,
        )
    } else {
        RecordingKeyOutcome::Ignored
    };
    apply_live_note_outcome(recording_key_outcome, true, app, editor);
    recording_key_outcome
}

pub(crate) fn run_event_loop(
    mut app: app::App,
    mut editor: Editor,
    mut backend: AppBackend,
    mut track_names: Vec<String>,
    lisp_hot_reload_enabled: bool,
    shared: SharedHandles,
    menu_state: application_menu::SharedMenuState,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    let mut native_menu = native_menu::NativeMenu::attach(menu_state.clone(), &mut editor, &backend);
    // 5. Metal event loop
    let frame_interval = Duration::from_secs_f64(1.0 / 60.0);
    let mut frame_pacer = frame_pacer::FramePacer::new(Instant::now(), frame_interval);
    let mut pending_drag: Option<PendingPointerDrag> = None;
    // Edge-tracked so the un-hide fires even when the gesture is dropped for a
    // reason other than mouse-up (editor reload, tile close, focus loss).
    let mut hidden_drag_started = false;
    // Attempt native OS drag-out handoff at most once per press when the
    // pointer exits the window with a file-backed widget drag active.
    let mut external_drag_attempted = false;
    // The staged file of a sample drag handed to AppKit. The in-app widget
    // drag stays alive meanwhile: if the OS drag ends back over our own
    // window it lands as an ordinary internal drop, never as a sample import.
    let mut external_drag_handoff: Option<std::path::PathBuf> = None;
    let mut scroll_accum_y: f32 = 0.0;
    let mut scroll_accum_x: f32 = 0.0;
    let mut soft_step_param_edit = SoftStepParamEdit::default();
    let mut lisp_hot_reload_watcher = if lisp_hot_reload_enabled {
        LispHotReloadWatcher::start(watched_lisp_paths(&editor))
    } else {
        None
    };
    let mut lisp_hot_reload_source_revision = editor.runtime().lisp_source_revision();
    // Set while the Customize knob has automatic reload switched off.
    let mut lisp_auto_reload_paused = false;

    // Driver discovery and device settings run outside the UI/audio threads.
    // The waker ends a blocked idle poll the moment a note is queued.
    let midi_input = {
        let waker = backend.event_loop_waker();
        let wake: Option<sequencer::midi_input::WakeFn> = waker.map(|waker| {
            std::sync::Arc::new(move || {
                waker.wake();
            }) as sequencer::midi_input::WakeFn
        });
        match sequencer::midi_input::service::Service::start(wake) {
            Ok(service) => Some(service),
            Err(error) => {
                present_settings(editor.runtime_mut(), |s| {
                    s.midi_error = format!("Could not start MIDI service: {error}")
                });
                None
            }
        }
    };

    let mut gesture = GestureState {
        // Pointer-rate rack edits update the live graph immediately. Their large
        // immutable scheduler snapshot is committed once at gesture end instead
        // of being rebuilt for every mouse pixel.
        rack_control_snapshot_dirty: false,
        piano_roll_history_gesture: None,
        preview_plock_variant: None,
        scroll_inertia: Default::default(),
        pointer_down: false,
        script_param_gesture: None,
        script_arrangement_drag: None,
        script_note_drag: None,
    };

    // Inline editor session state (instrument/effect creation/editing)
    let mut sessions = EditSessionState {
        midi_commands: midi_input.as_ref().map(|service| service.commands.clone()),
        editor_buffer_name: None,
        editor_mode: None,
        instrument_edit_session: None,
        pending_instrument_preview: None,
        pending_instrument_cancel_restore: None,
        pending_saved_instrument_load: None,
        pending_kit_load: None,
        pending_project_import: None,
        pending_key_lock_auditions: Vec::new(),
        effect_edit_session: None,
        pending_effect_preview: None,
        editor_generated_c: None,
        pending_effect_cancel_restore: None,
        package_view_session: None,
        drafts: Vec::new(),
        pending_draft_compiles: Vec::new(),
        shape_solves: Default::default(),
        script_solves: Default::default(),
        pending_agentic_bubbles: HashMap::new(),
        pending_jev_suggestions: Vec::new(),
        queued_jev_suggestions: Vec::new(),
        pending_learn_job: None,
        learn_param_preview: None,
        explorer: Default::default(),
        quit_confirmed: false,
        pending_lisp_history_transactions: HashMap::new(),
    };
    let mut frame = FrameDiffState {
        prev_meter_demand: MeterDemand::default(),
        prev_editor_macro_action: (String::new(), String::new()),
        prev_editor_macro_action_fingerprint: u64::MAX,
        prev_editor_macro_sidebar_fingerprint: u64::MAX,
        prev_editor_open_macro: String::new(),
        prev_editor_selected_asset: None,
        prev_editor_selected_nodes: Vec::new(),
        prev_editor_selected_shapes: (Vec::new(), Vec::new()),
        prev_playing: false,
        prev_bpm: 0,
        prev_playhead: u32::MAX,
        prev_pattern_epoch: 0,
        prev_song_row_mirror_epoch: 0,
        prev_instance_key: (u64::MAX, u64::MAX, u64::MAX, 0),
        prev_current_track: usize::MAX,
        cpu_overload: CpuOverloadIndicator::default(),
        recording_history_open: false,
        prev_groups: Vec::new(),
        rack_pad_triggered_at: Vec::new(),
        rack_pad_triggers: Vec::new(),
        prev_track_playheads: Vec::new(),
        prev_track_button_states: track_button_state_snapshot(&shared.state),
        prev_process_channel_values_version: shared.state.process_channel_values_version(),
        prev_variant_tint: None,
        prev_ui_epoch: 0,
        prev_sound_binding_epoch: 0,
        palette_search_library: (0, 0),
        palette_search_engines: Vec::new(),
        last_input_at: crate::loop_ctx::LastInputAt(Instant::now()),
        prev_delete_target_version: 0,
        prev_multi_track_selection: Vec::new(),
        prev_active_buffer_name: editor.active_buffer().name.clone(),
        prev_agent_generation_watermark: agent_generation_watermark(&app),
        prev_agent_pane_generation: 0,
        prev_drag_preview_generation: 0,
        prev_sampler_analysis_key: None,
        // Force one complete track/rack publication on the first frame; an
        // analysis may have completed between graph binding and loop startup.
        prev_sampler_analysis_generation: u64::MAX,
        sound_palette: SoundPaletteFrameState::default(),
        watched_sampler_voice_track: None,
        watched_sampler_voice_ids: Vec::new(),
        host_kinds: Default::default(),
    };
    let (initial_modulator_phases, initial_modulator_levels) =
        read_modulator_display_values(app.graph.lg, &app);
    let mut meters = MeterCache {
        cached_peak_l_level: 0.0f64,
        cached_peak_r_level: 0.0f64,
        cached_track_peak_levels: vec![[0.0; 2]; track_names.len()],
        cached_bus_peak_levels: read_bus_peak_levels(app.graph.lg, &app),
        cached_modulator_phases: initial_modulator_phases,
        cached_modulator_levels: initial_modulator_levels,
        cached_mod_port_levels: read_mod_port_levels(app.graph.lg, &app),
        cached_mod_display_values: Default::default(),
        watched_display_modulators: std::collections::HashSet::new(),
        // usize::MAX seeds the first tick's off-cadence poll (eseq-dtx.13).
        mod_display_poll_fx_epoch: usize::MAX,
                mod_display_poll_track: None,
        cached_cpu_load_bits: 0.0f32.to_bits(),
        last_meter_poll_at: Instant::now() - METER_POLL_INTERVAL,
        last_cpu_ui_poll_at: Instant::now() - CPU_UI_POLL_INTERVAL,
        last_voice_count_log_at: Instant::now() - VOICE_COUNT_LOG_INTERVAL,
    };
    let mut live_audio_analyzer = LiveAudioAnalyzerManager::new(app.graph.lg);
    let log_voice_counts = std::env::var_os("TINYSEQ_LOG_VOICE_COUNTS").is_some();
    if log_voice_counts {
        sequencer::instruments::voice_modulator::set_process_stats_enabled(true);
    }

    eprintln!("metal_seq: entering event loop");
    let mut ui_loop_stats = UiLoopStats::new();
    let mut last_persisted_ui_zoom = editor.ui_zoom();
    let benchmark_server = match ui_benchmark::Server::start(backend.event_loop_waker()) {
        Ok(server) => Some(server),
        Err(error) => { eprintln!("UI benchmark endpoint unavailable: {error}"); None }
    };
    let mut live_endpoint = agent_pane::endpoint::Switch::new(backend.event_loop_waker());
    shared.sample_browser.borrow().set_waker(backend.event_loop_waker());
    // The default query was prefetched during runtime init; settle it before
    // Frame 1 so the sample browser never flashes empty and jumps layout.
    if let Err(error) = settle_initial_sample_browser(
        &mut editor,
        &shared.sample_browser,
        Duration::from_millis(100),
    ) {
        editor.handle_host_event(HostEvent::Error(format!(
            "Failed to query samples.db browser state: {error}"
        )));
    }
    let mut pointer_is_down = false;
    let mut window_revealed = false;
    // Hardware MIDI note-ons a Lisp mapping consumed, so their note-offs route
    // the same way even if the mapping's answer has changed meanwhile.
    let mut lisp_consumed_midi_notes: std::collections::HashSet<LiveNoteSource> =
        std::collections::HashSet::new();

    drive_host_loop(&mut backend, |mut backend, action| {
        let _pass = LoopPassTrace::start();
        if action == HostLoopAction::LiveResize {
            if window_revealed {
                render_live_resize(&mut editor, backend, &mut frame_pacer, &mut ui_loop_stats);
            }
            return Ok(HostLoopControl::WaitUntil(Instant::now()));
        }
        if let Some(server) = &benchmark_server {
            while let Ok(request) = server.receiver.try_recv() {
                if request.request.play && !shared.state.transport.playing.load(std::sync::atomic::Ordering::Relaxed) {
                    if let Err(error) = app.song_transport_play(false) {
                        eprintln!("benchmark-ui: cannot start the transport: {error}");
                    }
                }
                ui_loop_stats.benchmark.request(request, &mut backend);
            }
        }
        ui_loop_stats.benchmark.advance(&app, &editor, &shared, &mut backend);
        application_menu::sync_context(&menu_state, &mut editor);
        let mut pointer_released_this_loop = false;
        for result in app.drain_due_pattern_launches() {
            match result {
                Ok(outcome) => editor.handle_host_event(HostEvent::Status(format!(
                    "Applied quantized pattern launch {}",
                    outcome.token.unwrap_or_default()
                ))),
                Err(error) => editor.handle_host_event(HostEvent::Error(format!(
                    "Quantized pattern launch failed: {error:?}"
                ))),
            }
        }
        // Sequenced mixer controls (jaki mute/solo routes): apply due holds
        // and mirror the state flips into the mixer UI
        // (docs/jaki-mixer-control-routes-spec.md §3).
        {
            let rendered = shared.state.audio_rendered_sample();
            let outcome = app.drain_due_mixer_controls(rendered);
            for applied in outcome.applied {
                use sequencer::app::mixer_controls::MixerControlApplied;
                match applied {
                    MixerControlApplied::TrackMute { track } => {
                        shared.ui_invalidations.push(UiInvalidation::TrackMixer {
                            track,
                            change: TrackMixerInvalidation::Mute,
                        });
                    }
                    MixerControlApplied::TrackSolo { track } => {
                        shared.ui_invalidations.push(UiInvalidation::TrackMixer {
                            track,
                            change: TrackMixerInvalidation::Solo,
                        });
                    }
                    MixerControlApplied::BusMute { bus_index } => {
                        shared.ui_invalidations.push(UiInvalidation::BusMixer {
                            bus: bus_index,
                            change: BusMixerInvalidation::Mute,
                        });
                    }
                    MixerControlApplied::BusSolo { bus_index } => {
                        shared.ui_invalidations.push(UiInvalidation::BusMixer {
                            bus: bus_index,
                            change: BusMixerInvalidation::Solo,
                        });
                    }
                }
            }
            for error in outcome.errors {
                editor.handle_host_event(HostEvent::Error(error));
            }
        }
        // Song playback notices (docs/song-mode-spec.md 10.2): mirror
        // scheduler-authoritative row transitions control-side (no epoch
        // bump), stop through the state machine on end, surface start
        // failures. Slice C capture will additionally consume `RowApplied`
        // records and must check `song_playback().take_notice_overflow()`
        // before committing a take.
        for notice in shared.state.drain_song_playback_notices() {
            match notice {
                sequencer::sequencer::SongPlaybackNotice::RowApplied(applied) => {
                    if let Err(error) = app.mirror_song_row_applied(&applied) {
                        editor.handle_host_event(HostEvent::Error(format!(
                            "Song row apply failed: {error}"
                        )));
                    }
                }
                sequencer::sequencer::SongPlaybackNotice::Ended { .. } => {
                    match app.handle_song_playback_ended() {
                        Ok(Some(status)) => editor.handle_host_event(HostEvent::Status(status)),
                        Ok(None) => {}
                        Err(error) => editor.handle_host_event(HostEvent::Error(format!(
                            "Song playback stop failed: {error}"
                        ))),
                    }
                }
                sequencer::sequencer::SongPlaybackNotice::StartFailed { error } => {
                    let message = app.handle_song_playback_start_failed(&error);
                    editor.handle_host_event(HostEvent::Error(message));
                }
            }
        }
        // Recorded scene pushes and automation replay after this frame's rows mirrored, so
        // a push starting on a scene change morphs from the new scene. The
        // replay drives held notes at the rendered position; the scheduler,
        // which stamps note-ons up to its lookahead ahead of that, gets the
        // pushes about to play as a schedule (half a lookahead more covers
        // the frames between two passes of this loop).
        app.drive_arrangement_params_at_sample(shared.state.audio_rendered_sample());
        // Generator tick failures (eseq-85a.5): the scheduler reports the
        // first failure per generator and parks it; surface it here instead
        // of letting a broken :tick play as silence.
        for notice in shared.state.drain_generator_tick_errors() {
            editor.handle_host_event(HostEvent::Error(format!(
                "Sequencer '{}' tick failed (generator parked until its source changes): {}",
                notice.name, notice.error
            )));
        }
        app.graph_controller().reap_due_rack_teardowns();
        app.sync_audio_track_playback();
        app.sync_audio_inputs();
        app.drive_audio_recording();
        if let Err(error) = publish_sample_browser_results(&mut editor, &shared.sample_browser) {
            editor.handle_host_event(HostEvent::Error(format!(
                "Failed to query samples.db browser state: {error}"
            )));
        }
        live_endpoint.sync(&mut editor);
        agent_pane::publish(&mut editor, Some(&mut *backend), &mut frame.prev_agent_pane_generation);
        super::drag_preview::publish(&mut editor, &mut frame.prev_drag_preview_generation);
        if let Some(watcher) = lisp_hot_reload_watcher.as_mut() {
            let source_revision = editor.runtime().lisp_source_revision();
            if source_revision != lisp_hot_reload_source_revision {
                watcher.set_watched_paths(watched_lisp_paths(&editor));
                lisp_hot_reload_source_revision = source_revision;
            }
            let changed_paths = watcher.poll_ready_paths();
            if !auto_reload_enabled(&editor) {
                // Drain and drop: a paused watcher must not replay a backlog.
                lisp_auto_reload_paused = true;
            } else if std::mem::take(&mut lisp_auto_reload_paused) {
                // Back on: catch up on instrument/effect edits made meanwhile.
                rescan_content_library(&mut editor);
                shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
            } else if (!changed_paths.is_empty() || changed_paths.library)
                && process_lisp_hot_reload_paths(&mut editor, changed_paths)
            {
                shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
            }
        }
        // Hidden widget shaders need no polling. The renderer also drains
        // pending pipelines before drawing, so reopening still compiles the
        // current source even if no widget layout existed during this poll.
        if !editor.visible_widget_layouts().is_empty() && backend.poll_editable_shader_overrides() {
            editor.mark_needs_redraw();
        }
        release_due_key_lock_auditions(
            &mut sessions.pending_key_lock_auditions,
            &shared.keyboard_tx,
            Instant::now(),
        );
        pull_shared_bus_state(&mut app, &shared.bus_state);
        let recording_now = shared.recording.load(Ordering::Relaxed);
        if let Err(error) = app.sync_recording_history_boundary(
            recording_now,
            shared.state.is_playing(),
            &mut frame.recording_history_open,
        ) {
            shared.recording.store(false, Ordering::Relaxed);
            editor.handle_host_event(HostEvent::Error(format!(
                "Recording history failed: {error}"
            )));
        }
        if !app.has_pending_project_load() {
            pull_named_scratch_buffer_into_project(&editor, &mut app);
        }
        editor.update_timers();
        let active_buffer_name = editor.active_buffer().name.clone();
        if active_buffer_name != frame.prev_active_buffer_name {
            frame.prev_active_buffer_name = active_buffer_name;
            let mut guard = shared.active_delete_target.lock().unwrap();
            let should_clear = should_clear_active_delete_target_for_buffer(
                guard.as_ref(),
                &frame.prev_active_buffer_name,
            );
            if should_clear {
                guard.take();
                drop(guard);
                shared
                    .active_delete_target_version
                    .fetch_add(1, Ordering::Relaxed);
                shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
            }
        }
        let agent_generation = agent_generation_watermark(&app);
        if agent_generation != frame.prev_agent_generation_watermark {
            eprintln!(
                "[agent-ui] generation changed {} -> {}; refreshing *agent*",
                frame.prev_agent_generation_watermark, agent_generation
            );
            frame.prev_agent_generation_watermark = agent_generation;
            {
                let rt = editor.runtime_mut();
                present_agent(rt, agent_generation);
                rt.run_reactive_cycle();
            }
            editor.refresh_runtime_side_effects();
            editor.refresh_visible_layouts_for_buffer_named("*agent*");
            editor.refresh_visible_layouts_for_buffer_named("*agent-artifacts*");
            editor.mark_needs_redraw();
        }
        let (_cols, rows) = sync_backend_zoom_and_grid(&mut editor, backend, &mut last_persisted_ui_zoom);
        editor.sync_reactive_bindings_for_visible_layouts();
        if live_audio_analyzer.sync_visible(&editor, &app, &sessions) {
            editor.mark_needs_redraw();
        }
        if log_voice_counts && meters.last_voice_count_log_at.elapsed() >= VOICE_COUNT_LOG_INTERVAL
        {
            log_active_voice_counts(&shared.state, &track_names);
            meters.last_voice_count_log_at = Instant::now();
        }

        let animation_active = host_animation_active(&editor, backend, &gesture);
        // Animations share ordinary input/control/render scheduling.
        if animation_active { editor.mark_needs_redraw(); }

        // Native-owned loops drain translated input; the wgpu loop still polls.
        #[cfg(not(target_os = "macos"))]
        let playing_now = shared.state.transport.playing.load(Ordering::Relaxed);
        #[cfg(not(target_os = "macos"))]
        let timeout = {
            let now = Instant::now();
            frame_pacer.next_host_tick(now, editor.needs_redraw(), playing_now || sessions.pending_learn_job.is_some() || sessions.explorer.is_active() || !sessions.pending_jev_suggestions.is_empty() || !sessions.queued_jev_suggestions.is_empty() || shared.sample_browser.borrow().is_pending() || sessions.pending_kit_load.is_some() || sessions.pending_project_import.is_some() || sessions.pending_saved_instrument_load.is_some())
                .saturating_duration_since(now)
        };
        let mut input_batch = live_input_batch::LiveInputBatch::new();
        mark_loop_pass("services");
        loop {
            #[cfg(target_os = "macos")]
            let (poll_timeout, event) = (Duration::ZERO, backend.next_queued_backend_event());
            #[cfg(not(target_os = "macos"))]
            let (poll_timeout, event) = {
                let poll_timeout = input_batch.poll_timeout(timeout);
                let event = backend.poll_backend_event_with_redraw(poll_timeout, &mut |backend| {
                    render_live_resize(&mut editor, backend, &mut frame_pacer, &mut ui_loop_stats);
                });
                (poll_timeout, event)
            };
            ui_loop_stats.benchmark.note_poll(poll_timeout, event.is_some());
            let Some(event) = event else { break; };
            let event_started = Instant::now();
            input_batch.begin_event(event_started);
            frame.last_input_at = crate::loop_ctx::LastInputAt(event_started);
            let mut live_key_consumed = false;
            match event {
                BackendEvent::Quit => editor.request_quit(),
                BackendEvent::FileDrop(paths, drop_position) => {
                    if external_drag_handoff
                        .as_ref()
                        .is_some_and(|staged| paths.iter().all(|path| path == staged))
                    {
                        // Our own drag-out came back and was dropped on the
                        // window: finish the original in-app drag there.
                        external_drag_handoff = None;
                        let position =
                            drop_position.or_else(|| backend.pointer_cell_position_in_window());
                        finish_handed_off_widget_drag(&mut editor, position);
                        backend.set_widget_cursor(editor.widget_cursor());
                    } else if let Some(message) = agent_pane::attach_dropped(&mut editor, &paths, drop_position) {
                        editor.show_transient_message(message);
                    } else if editor.handle_widget_sample_file_drop(&paths, drop_position, 0) {
                        // Consumed by a sample drop target (e.g. ConVerb IR waveform).
                    } else {
                        match editor.handle_patcher_file_drop(&paths, drop_position, 0) {
                            Ok(Some(imported)) => {
                                editor.show_transient_message(format!(
                                    "Imported {imported} tensor asset into the patch draft"
                                ));
                            }
                            Err(error) => {
                                editor.show_transient_message(format!("Asset import failed: {error}"));
                            }
                            Ok(None) => {
                                match SampleImportDraft::from_drop(
                                    paths,
                                    &sequencer::app_paths::app_paths().sample_db_path(),
                                ) {
                                    Ok(draft) => {
                                        if draft.is_empty() {
                                            editor.show_transient_message(
                                                "No supported audio files found in dropped items",
                                            );
                                        } else {
                                            let count = draft.len();
                                            install_draft(draft);
                                            open_sample_import_modal(&mut editor);
                                            editor.show_transient_message(format!(
                                                "Staged {count} sample(s) for import"
                                            ));
                                        }
                                    }
                                    Err(error) => {
                                        editor.show_transient_message(format!(
                                            "Sample import failed: {error}"
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
                BackendEvent::Terminal(Event::Key(raw_key))
                    if matches!(raw_key.code, crossterm::event::KeyCode::Modifier(_)) =>
                {
                    // A bare modifier change (Shift pressed mid-drag) goes
                    // only to the pointer gesture in progress: no musical
                    // typing, no gesture finish, no keymaps.
                    editor.handle_key(raw_key);
                    ui_loop_stats.note_event(event_started.elapsed(), editor.needs_redraw());
                    return Ok(HostLoopControl::WaitUntil(Instant::now()));
                }
                BackendEvent::Terminal(Event::Key(raw_key)) => {
                    // Every press and release, before any routing consumes
                    // it: `(keys-held)` (alez.spores holds z/x/c).
                    super::host_commands::held_keys::note_key(&raw_key);
                    if let Some(zoom_shortcut) = ui_zoom_shortcut(&raw_key) {
                        apply_ui_zoom_shortcut(&mut editor, zoom_shortcut);
                        ui_loop_stats.note_event(event_started.elapsed(), editor.needs_redraw());
                        return Ok(HostLoopControl::WaitUntil(Instant::now()));
                    }
                    if raw_key.kind == crossterm::event::KeyEventKind::Press {
                        // A key press means the view under the momentum scroll
                        // may be acted on; stop moving it.
                        gesture.scroll_inertia.cancel();
                    }
                    if raw_key.kind == crossterm::event::KeyEventKind::Release {
                        app::edit::finish_active_gesture(&mut app);
                    }
                    if raw_key.kind == crossterm::event::KeyEventKind::Press
                        && editor.modal_is_open()
                    {
                        // Transport stays global while a modal is open; the
                        // focused-text-input guard inside keeps typed spaces
                        // in the modal's edit fields.
                        let key = normalize_command_shortcuts(raw_key);
                        if should_toggle_play_on_space(&editor, &key) {
                            let _ = editor.runtime_mut().eval_str("(seq-toggle-play)");
                            editor.refresh_runtime_side_effects();
                            ui_loop_stats.note_event(event_started.elapsed(), editor.needs_redraw());
                            return Ok(HostLoopControl::WaitUntil(Instant::now()));
                        }
                        // Every other app-level shortcut yields to the modal.
                        // Editor routing sends the key to the modal's owning
                        // tile and consumes it there even when no modal
                        // control handles it.
                        editor.handle_key(key);
                        ui_loop_stats.note_event(event_started.elapsed(), editor.needs_redraw());
                        return Ok(HostLoopControl::WaitUntil(Instant::now()));
                    }
                    if raw_key.kind == crossterm::event::KeyEventKind::Press {
                        if raw_key.code == crossterm::event::KeyCode::Esc
                            && raw_key.modifiers == crossterm::event::KeyModifiers::NONE
                            && app.history.active_gesture().is_some()
                        {
                            let mut ctx = LoopCtx {
                                sessions: &mut sessions,
                                meters: &mut meters,
                                frame: &mut frame,
                                gesture: &mut gesture,
                                track_names: &mut track_names,
                                shared: &shared,
                            };
                            match host_commands::notes::cancel_note_drag(&mut app, &mut ctx) {
                                Some(Ok(())) => editor.show_transient_message("Note drag canceled"),
                                Some(Err(error)) => editor.handle_host_event(HostEvent::Error(
                                    format!("Could not cancel the note drag: {error:?}"),
                                )),
                                None => match app::edit::cancel_active_gesture(&mut app) {
                                    Ok(true) => {
                                        editor.show_transient_message("Parameter edit canceled")
                                    }
                                    Ok(false) => {}
                                    Err(error) => editor.handle_host_event(HostEvent::Error(
                                        format!("Could not cancel parameter edit: {error:?}"),
                                    )),
                                },
                            }
                            pending_drag = None;
                            pointer_is_down = false;
                            gesture.pointer_down = false;
                            shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
                            ui_loop_stats.note_event(event_started.elapsed(), editor.needs_redraw());
                            return Ok(HostLoopControl::WaitUntil(Instant::now()));
                        }
                        if let Some(gesture) = gesture.piano_roll_history_gesture.take() {
                            let track = gesture.track;
                            let cancel = raw_key.code == crossterm::event::KeyCode::Esc
                                && raw_key.modifiers == crossterm::event::KeyModifiers::NONE;
                            let finalized = if cancel {
                                gesture
                                    .transaction
                                    .rollback(&mut app)
                                    .map(|()| app::edit::EditOutcome::NoOp)
                            } else {
                                gesture.transaction.commit(&mut app)
                            };
                            *shared.piano_roll_move_state.lock().unwrap() = None;
                            shared.ui_invalidations.push(UiInvalidation::PianoRoll {
                                track,
                                change: PianoRollInvalidation::Items,
                            });
                            match finalized {
                                Ok(_) => {
                                    shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(error) => {
                                    editor.handle_host_event(HostEvent::Error(format!(
                                        "Could not finalize interrupted piano-roll gesture: {error:?}"
                                    )));
                                    ui_loop_stats.note_event(event_started.elapsed(), editor.needs_redraw());
                                    return Ok(HostLoopControl::WaitUntil(Instant::now()));
                                }
                            }
                        }
                    }
                    if let Some(shortcut) = sequencer_history_shortcut(&editor, &raw_key) {
                        if shared.recording.load(Ordering::Relaxed) {
                            shared.recording.store(false, Ordering::Relaxed);
                            frame.recording_history_open = false;
                            app.ui.recording = false;
                        }
                        let track_count_before_replay = app.tracks.len();
                        let replayed_patch = match shortcut {
                            SequencerHistoryShortcut::Undo => app.history.next_undo_patch(),
                            SequencerHistoryShortcut::Redo => app.history.next_redo_patch(),
                        };
                        // A squashed authoring transaction can mix slot writes
                        // with ordinary edits, so collect every slot target and
                        // only take the targeted (no `ui_epoch` bump) path when
                        // the entry is nothing but slot writes.
                        let scene_slot_targets =
                            replayed_patch.map_or_else(Vec::new, scene_slot_replay_targets);
                        let scene_slots_only =
                            replayed_patch.is_some_and(patch_replays_with_targeted_refresh);
                        let replayed_scratch_imports = replayed_patch.map_or_else(Vec::new, |patch| {
                            patch.replayed_scratch_imports(matches!(
                                shortcut,
                                SequencerHistoryShortcut::Undo
                            ))
                        });
                        let replay = match shortcut {
                            SequencerHistoryShortcut::Undo => app::edit::undo(&mut app),
                            SequencerHistoryShortcut::Redo => app::edit::redo(&mut app),
                        };
                        if matches!(replay, app::history::HistoryReplay::Applied(_)) {
                            repaint_scene_slot_history_targets(
                                &mut editor,
                                &shared.state,
                                &scene_slot_targets,
                            );
                            host_commands::packages::apply_replayed_scratch_imports(
                                &mut editor,
                                &shared.state,
                                &replayed_scratch_imports,
                            );
                        }
                        let message = match (replay, scene_slots_only) {
                            (app::history::HistoryReplay::Applied(result), true) => {
                                match shortcut {
                                    SequencerHistoryShortcut::Undo => {
                                        format!("Undid {}", result.label)
                                    }
                                    SequencerHistoryShortcut::Redo => {
                                        format!("Redid {}", result.label)
                                    }
                                }
                            }
                            (app::history::HistoryReplay::Applied(result), false) => {
                                let topology_changed =
                                    app.tracks.len() != track_count_before_replay;
                                if !topology_changed {
                                    track_names.clone_from(&app.tracks);
                                }
                                let prev_track = shared.current_track.load(Ordering::Relaxed);
                                let replay_track = if topology_changed {
                                    app.ui.cursor_track
                                } else {
                                    prev_track
                                }
                                .min(app.tracks.len().saturating_sub(1));
                                if topology_changed || replay_track != prev_track {
                                    shared.select_single_track(replay_track, app.tracks.len());
                                } else {
                                    shared.prune_selected_tracks(app.tracks.len());
                                }
                                *shared.bus_state.lock().unwrap() = app.buses.clone();
                                *shared.bus_node_ids.lock().unwrap() =
                                    app.graph.bus_node_ids.clone();
                                *shared.track_groups.lock().unwrap() = app.groups.clone();
                                if topology_changed {
                                    {
                                        let mut pan_ids = shared.track_pan_ids.lock().unwrap();
                                        *pan_ids = app
                                            .graph
                                            .track_node_ids
                                            .iter()
                                            .map(|ids| ids.pan_id)
                                            .collect();
                                        push_solo_mutes(shared.lg_raw, &app, &shared.state);
                                    }
                                    meters.cached_track_peak_levels = read_track_peak_levels(
                                        app.graph.lg,
                                        &app.graph.track_node_ids,
                                    );
                                    meters.cached_bus_peak_levels =
                                        read_bus_peak_levels(app.graph.lg, &app);
                                    (
                                        meters.cached_modulator_phases,
                                        meters.cached_modulator_levels,
                                    ) = read_modulator_display_values(app.graph.lg, &app);
                                    meters.last_meter_poll_at = Instant::now();
                                    *shared.record_armed.lock().unwrap() =
                                        app.graph.record_armed.clone();
                                    *shared.track_groups.lock().unwrap() = app.groups.clone();
                                }
                                let rt = editor.runtime_mut();
                                if topology_changed {
                                    sync_track_topology_state(
                                        rt,
                                        &app,
                                        &shared.state,
                                        &mut track_names,
                                        replay_track,
                                        &shared.accumulator_names,
                                    );
                                    rt.clear_subtree_effects_for_named_target("*sequencer*");
                                }
                                crate::param_words::set_track_word_names(&track_names);
                                rt.run_reactive_cycle();
                                editor.refresh_runtime_side_effects();
                                if topology_changed {
                                    refresh_visible_track_topology_layouts(&mut editor);
                                    frame.prev_track_playheads =
                                        track_playheads_snapshot(&shared.state, &app);
                                    frame.prev_track_button_states =
                                        track_button_state_snapshot(&shared.state);
                                }
                                if !app.buses.is_empty() {
                                    shared.ui_invalidations.push(UiInvalidation::BusMixer {
                                        bus: 0,
                                        change: BusMixerInvalidation::Volume,
                                    });
                                }
                                shared
                                    .ui_invalidations
                                    .push(UiInvalidation::Pattern(PatternInvalidation::AllTracks));
                                shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
                                shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
                                match shortcut {
                                    SequencerHistoryShortcut::Undo => {
                                        format!("Undid {}", result.label)
                                    }
                                    SequencerHistoryShortcut::Redo => {
                                        format!("Redid {}", result.label)
                                    }
                                }
                            }
                            (app::history::HistoryReplay::Unavailable, _) => match shortcut {
                                SequencerHistoryShortcut::Undo => "Nothing to undo".to_string(),
                                SequencerHistoryShortcut::Redo => "Nothing to redo".to_string(),
                            },
                            (app::history::HistoryReplay::Failed(error), _) => match shortcut {
                                SequencerHistoryShortcut::Undo => {
                                    format!("Could not undo: {error:?}")
                                }
                                SequencerHistoryShortcut::Redo => {
                                    format!("Could not redo: {error:?}")
                                }
                            },
                        };
                        editor.show_transient_message(message);
                        editor.mark_needs_redraw();
                        ui_loop_stats.note_event(event_started.elapsed(), editor.needs_redraw());
                        return Ok(HostLoopControl::WaitUntil(Instant::now()));
                    }
                    if handle_metal_command_shortcut_with_ui_epoch(
                        &mut editor,
                        &raw_key,
                        &shared.state,
                        &shared.current_track,
                        &shared.selected_steps,
                        &shared.step_clipboard,
                        &shared.ui_epoch,
                    ) {
                        if key_should_reveal_sequencer_track(&raw_key) {
                            let track = shared.current_track.load(Ordering::Relaxed);
                            reveal_sequencer_current_track(&mut editor, &app, track);
                        }
                        editor.mark_needs_redraw();
                        ui_loop_stats.note_event(event_started.elapsed(), editor.needs_redraw());
                        return Ok(HostLoopControl::WaitUntil(Instant::now()));
                    }
                    let key = normalize_command_shortcuts(raw_key);
                    if key.kind == crossterm::event::KeyEventKind::Press
                        && key.code == crossterm::event::KeyCode::Esc
                        && editor.minibuffer_prompt().is_none()
                        && editor.prompt_text().is_none()
                    {
                        // Placement can be armed while the toolbar owns focus.
                        // Escape must cancel it before ordinary selection handling.
                        if matches!(editor.runtime_mut().eval_str(
                            "(eseq.arrangement/cancel-placement)"
                        ), Ok(Some(Value::Bool(true)))) {
                            editor.refresh_runtime_side_effects();
                            editor.mark_needs_redraw();
                            return Ok(HostLoopControl::WaitUntil(Instant::now()));
                        }
                        let cleared_neural_selection = {
                            let mut selection = shared.selected_neural_neurons.lock().unwrap();
                            let had_selection = !selection.is_empty();
                            selection.clear();
                            had_selection
                        };
                        if cleared_neural_selection {
                            editor.mark_needs_redraw();
                            ui_loop_stats.note_event(event_started.elapsed(), editor.needs_redraw());
                            return Ok(HostLoopControl::WaitUntil(Instant::now()));
                        }
                    }
                    if should_toggle_play_on_space(&editor, &key) {
                        let _ = editor.runtime_mut().eval_str("(seq-toggle-play)");
                        editor.refresh_runtime_side_effects();
                        ui_loop_stats.note_event(event_started.elapsed(), editor.needs_redraw());
                        return Ok(HostLoopControl::WaitUntil(Instant::now()));
                    }
                    if handle_metal_soft_step_param_key(
                        &mut editor,
                        &key,
                        &mut app,
                        &shared.current_track,
                        &shared.selected_steps,
                        &mut soft_step_param_edit,
                    ) {
                        ui_loop_stats.note_event(event_started.elapsed(), editor.needs_redraw());
                        return Ok(HostLoopControl::WaitUntil(Instant::now()));
                    }
                    let recording_key_outcome =
                        dispatch_live_keyboard_event(&mut editor, &mut app, &shared, &key);
                    let intercepted = recording_key_outcome.consumed();
                    live_key_consumed = intercepted;
                    // Only pass Press events to the editor (Release is only for note-off)
                    if !intercepted && key.kind == crossterm::event::KeyEventKind::Press {
                        // Rebuilding every panel's dispatch is heavy; only an
                        // evaluated panel source (ui.lisp) needs it.
                        let should_reload_custom_ui = should_reload_custom_ui_after_key(&key)
                            && active_buffer_is_custom_ui_source(&editor);
                        let was_text_input = editor.focused_widget_captures_text_input();
                        let previous_track = shared.current_track.load(Ordering::Relaxed);
                        editor.handle_key(key);
                        if should_reload_custom_ui {
                            reload_custom_instrument_ui(&mut editor);
                        }
                        let next_track = shared.current_track.load(Ordering::Relaxed);
                        if editor.active_buffer().name == "*sequencer*"
                            && next_track != previous_track
                        {
                            let track = shared.current_track.load(Ordering::Relaxed);
                            reveal_sequencer_current_track(&mut editor, &app, track);
                        }
                        // Plain typing / caret navigation inside a focused text
                        // input can drain queued bursts before rendering one
                        // frame so heavy CPU load doesn't snowball input lag.
                        if was_text_input
                            && !should_reload_custom_ui
                            && editor.focused_widget_captures_text_input()
                            && !key.modifiers.intersects(
                                crossterm::event::KeyModifiers::CONTROL
                                    | crossterm::event::KeyModifiers::SUPER,
                            )
                            && matches!(
                                key.code,
                                crossterm::event::KeyCode::Char(_)
                                    | crossterm::event::KeyCode::Backspace
                                    | crossterm::event::KeyCode::Delete
                                    | crossterm::event::KeyCode::Left
                                    | crossterm::event::KeyCode::Right
                                    | crossterm::event::KeyCode::Up
                                    | crossterm::event::KeyCode::Down
                                    | crossterm::event::KeyCode::Home
                                    | crossterm::event::KeyCode::End
                            )
                        {
                            live_key_consumed = true;
                        }
                    }
                }
                BackendEvent::Terminal(Event::Mouse(mouse)) => {
                    if matches!(mouse.kind, crossterm::event::MouseEventKind::Down(_)) {
                        pointer_is_down = true;
                        gesture.pointer_down = true;
                        external_drag_attempted = false;
                        gesture.scroll_inertia.cancel();
                        if soft_step_param_edit.is_active() {
                            soft_step_param_edit.clear_with_editor(&mut editor);
                            editor.mark_needs_redraw();
                        }
                    }
                    let (precise_col, precise_row) = backend
                        .take_last_precise_mouse()
                        .unwrap_or((mouse.column as f32, mouse.row as f32));
                    if matches!(
                        mouse.kind,
                        crossterm::event::MouseEventKind::Drag(crossterm::event::MouseButton::Left)
                    ) {
                        pending_drag = Some((mouse, (precise_col, precise_row)));
                        live_key_consumed = true;
                    } else {
                        if matches!(mouse.kind, crossterm::event::MouseEventKind::Moved) {
                            live_key_consumed = true;
                        }
                        if matches!(mouse.kind, crossterm::event::MouseEventKind::Up(_)) {
                            // The backend may deliver drag and release in the same
                            // poll batch. Preserve their order instead of letting
                            // release discard the final coalesced drag position.
                            if flush_pending_pointer_drag(
                                &mut pending_drag,
                                |pending_mouse, pending_col, pending_row| {
                                    editor.handle_tiled_mouse_precise(
                                        pending_mouse,
                                        pending_col,
                                        pending_row,
                                        0,
                                    );
                                },
                            ) {
                                backend.set_widget_cursor(editor.widget_cursor());
                            }
                            pointer_released_this_loop = true;
                            pointer_is_down = false;
                            gesture.pointer_down = false;
                            external_drag_attempted = false;
                        }
                        editor.handle_tiled_mouse_precise(mouse, precise_col, precise_row, 0);
                        backend.set_widget_cursor(editor.widget_cursor());
                    }
                }
                BackendEvent::Terminal(Event::Resize(_, _)) => editor.mark_needs_redraw(),
                _ => {}
            }
            ui_loop_stats.note_event(event_started.elapsed(), editor.needs_redraw());
            if !input_batch.should_drain(
                live_key_consumed, editor.has_pending_host_commands(), Instant::now(),
            ) {
                break;
            }
        }
        // Hardware MIDI notes queued since the last iteration (bead
        // eseq-egs6). Note-ons need an arm target; a note-off always goes
        // through so a release never strands a sounding voice.
        if let Some(midi_input) = &midi_input {
            let mut dispatched_to_lisp = false;
            for event in midi_input.drain() {
                use sequencer::midi_input::service::Event;
                let event = match event {
                    Event::PortConnected { port, id, name } => {
                        midi_dispatch::sync_midi_port(&mut editor, port, Some((id, name)));
                        continue;
                    }
                    Event::Message(event) => event,
                    Event::Snapshot(snapshot) => {
                        midi_dispatch::sync_midi_devices(&mut editor, snapshot);
                        dispatched_to_lisp = true;
                        continue;
                    }
                    Event::ResetPort(port) => {
                        midi_dispatch::reset_midi_port(&mut editor, &shared.state, port);
                        for channel in 0..16 {
                            let _ = shared.keyboard_tx.send(
                                sequencer::sequencer::LiveInputEvent::ResetControllers { port, channel });
                        }
                        continue;
                    }
                };
                let port = event.port;
                let note_source = match event.message {
                    sequencer::midi_input::MidiMessage::Note { channel, note } => Some((
                        LiveNoteSource::Midi {
                            port,
                            channel,
                            note: note.note,
                        },
                        channel,
                        note,
                    )),
                    _ => None,
                };
                let held = note_source
                    .is_some_and(|(source, _, _)| held_note_for_source(&shared.held_notes, source));
                // Lisp mappings (content/ui/midi.lisp) see every message
                // first; a consumed message never reaches the live keyboard.
                // Whether a mapping consumes a note is decided at event time
                // against mutable state (an armed rack, a reloaded init.lisp),
                // so a note-off is routed like its note-on rather than asked
                // again: a note the live keyboard holds always gets its
                // release, and a note-on Lisp consumed keeps its note-off.
                let consumed = dispatch_midi_input(&mut editor, &shared.state, &event);
                dispatched_to_lisp = true;
                if !consumed {
                    use sequencer::midi_input::MidiMessage;
                    use sequencer::sequencer::LiveInputEvent;
                    let controller = match event.message {
                        MidiMessage::Aftertouch { channel, value } =>
                            Some(LiveInputEvent::Pressure { port, channel, note: None, value }),
                        MidiMessage::PolyPressure { channel, note, value } =>
                            Some(LiveInputEvent::Pressure { port, channel, note: Some(note), value }),
                        MidiMessage::PitchBend { channel, value } =>
                            Some(LiveInputEvent::PitchBend { port, channel, value }),
                        MidiMessage::ControlChange { channel, controller: 1, value } =>
                            Some(LiveInputEvent::ModWheel { port, channel, value: value as f32 / 127.0 }),
                        MidiMessage::ControlChange { channel, controller: 74, value } =>
                            Some(LiveInputEvent::Slide { port, channel, value: value as f32 / 127.0 }),
                        MidiMessage::ControlChange { channel, controller: 121, .. } =>
                            Some(LiveInputEvent::ResetControllers { port, channel }),
                        _ => None,
                    };
                    if let Some(controller) = controller {
                        let _ = shared.keyboard_tx.send(controller);
                    }
                }
                let route_to_live_keyboard = match note_source {
                    Some((source, _, note)) if note.on => {
                        if consumed {
                            lisp_consumed_midi_notes.insert(source);
                        }
                        !consumed
                    }
                    Some((source, _, _)) => {
                        let consumed_on = lisp_consumed_midi_notes.remove(&source);
                        held || !(consumed || consumed_on)
                    }
                    None => false,
                };
                if !route_to_live_keyboard {
                    continue;
                }
                let Some((_, channel, event)) = note_source else {
                    continue;
                };
                let any_armed = shared.record_armed.lock().unwrap().iter().any(|a| *a)
                    || shared.armed_rack.lock().unwrap().is_some();
                if !(any_armed || held) {
                    continue;
                }
                let outcome = handle_midi_note(
                    port,
                    channel,
                    event,
                    &mut app,
                    &shared.state,
                    &shared.record_armed,
                    &shared.armed_rack,
                    &shared.recording,
                    &shared.keyboard_tx,
                    &shared.held_notes,
                    &shared.roll_record,
                    &shared.ui_invalidations,
                );
                // A hardware note is never a text keystroke, so unlike musical
                // typing it can arrive while a text widget is focused; that
                // edit must survive the note (only stale non-text focus, e.g.
                // a number picker, is dropped).
                let blur_focus = !focused_widget_captures_text_input(&editor);
                apply_live_note_outcome(outcome, blur_focus, &mut app, &mut editor);
            }
            // One runtime refresh per drained batch, not per message: a CC
            // sweep can queue dozens of messages between iterations.
            if dispatched_to_lisp {
                editor.refresh_runtime_side_effects();
            }
        }

        // Touchpad gestures
        let gestures_started = Instant::now();
        let mut magnified = false;
        while let Some((delta, (precise_col, precise_row))) = backend.take_pending_magnify() {
            editor.handle_tiled_touchpad_magnify(precise_col, precise_row, 0, delta);
            magnified = true;
        }
        if magnified {
            gesture.scroll_inertia.cancel();
        }
        let line_px = backend.viewport_size().1.max(1) as f32 / (rows.max(1) as f32);
        let mut coalesced_scroll: Option<((f32, f32), (f32, f32))> = None;
        while let Some(((delta_x, delta_y), pos)) = backend.take_pending_scroll() {
            coalesced_scroll = Some(match coalesced_scroll {
                Some(((acc_x, acc_y), _)) => ((acc_x + delta_x, acc_y + delta_y), pos),
                None => ((delta_x, delta_y), pos),
            });
        }
        if let Some((delta, pos)) = coalesced_scroll {
            gesture.scroll_inertia.note_scroll(Instant::now(), delta, pos);
            apply_touchpad_scroll_delta(
                &mut editor,
                line_px,
                &mut scroll_accum_x,
                &mut scroll_accum_y,
                delta,
                pos,
            );
        }
        if backend.take_scroll_phase_ended() {
            gesture.scroll_inertia.note_phase_ended(Instant::now());
        }
        // Momentum after the fingers lift: one synthetic delta per frame,
        // through the same path as real input.
        if let Some((delta, pos)) = gesture.scroll_inertia.tick(Instant::now()) {
            apply_touchpad_scroll_delta(
                &mut editor,
                line_px,
                &mut scroll_accum_x,
                &mut scroll_accum_y,
                delta,
                pos,
            );
        }

        // Flush the latest coalesced drag every loop iteration. Waiting for the
        // render boundary makes slider/knob drags feel stale and can drop the
        // final motion segment if mouse-up lands before the next frame.
        if flush_pending_pointer_drag(&mut pending_drag, |mouse, precise_col, precise_row| {
            editor.handle_tiled_mouse_precise(mouse, precise_col, precise_row, 0);
        }) {
            backend.set_widget_cursor(editor.widget_cursor());
        }
        // Native OS drag-out handoff: once a sample drag leaves the window,
        // hand it to AppKit so the user can drop it into Ableton Live, Finder,
        // or any other app while keeping internal drop targets untouched inside
        // the window.
        if external_drag_handoff.is_some() && !backend.external_file_drag_in_progress() {
            // The OS drag ended without our window's file-drop handler taking
            // it (that path clears the handoff above). Released over the
            // window with nobody accepting: still an in-app drop. Otherwise
            // it went to another app or was cancelled.
            external_drag_handoff = None;
            match backend.pointer_cell_position_in_window() {
                Some(position) if !backend.external_file_drag_accepted() => {
                    finish_handed_off_widget_drag(&mut editor, Some(position));
                }
                _ => editor.cancel_active_widget_drag(),
            }
            backend.set_widget_cursor(editor.widget_cursor());
        }
        if pointer_is_down && !external_drag_attempted && backend.cursor_outside_window() {
            if let Some((drag_type, payload)) = editor.active_widget_drag() {
                if drag_type == "sample" {
                    external_drag_attempted = true;
                    match external_drag::prepare_sample_drag_file(&payload) {
                        Ok(staged_path) => {
                            if backend.begin_external_file_drag(std::slice::from_ref(&staged_path)) {
                                // Keep the widget drag: AppKit owns the pointer
                                // until the session ends, then it resolves.
                                external_drag_handoff = Some(staged_path);
                                backend.set_widget_cursor(editor.widget_cursor());
                                pending_drag = None;
                                pointer_is_down = false;
                                gesture.pointer_down = false;
                            }
                        }
                        Err(error) => {
                            editor.handle_host_event(HostEvent::Status(error));
                        }
                    }
                }
            }
        }
        // Hidden-cursor infinite drag: hide/lock the pointer while a gesture
        // on an opted-in widget is live, restore it the moment it is not.
        let hidden_drag_wanted = editor.hidden_drag_gesture_active();
        if hidden_drag_wanted != hidden_drag_started {
            if hidden_drag_wanted {
                backend.begin_hidden_drag();
            } else {
                backend.end_hidden_drag();
            }
            hidden_drag_started = hidden_drag_wanted;
        }

        ui_loop_stats.note_gestures(gestures_started.elapsed());

        if !app.has_pending_project_load() {
            pull_named_scratch_buffer_into_project(&editor, &mut app);
        }

        // Input may have closed a prompt or changed focus this pass. Resolve
        // menu predicates before delivering actions, including search results.
        // Install native menus only after polling the backend: the first poll
        // finishes AppKit launch, when winit installs its default menu. An
        // earlier installation would be replaced without a Lisp revision change.
        application_menu::sync_context(&menu_state, &mut editor);
        mark_loop_pass("input");
        #[cfg(target_os = "macos")]
        native_menu.sync(&mut editor);
        #[cfg(target_os = "macos")]
        native_menu.drain(&mut editor);
        mark_loop_pass("menu");

        // Kind `:on-tick` hooks (spores-spec §5.5), before the drain so the
        // commands they queue land this frame. No epoch bump: only the
        // hooks' own writes dirty their readers.
        if editor.runtime_mut().run_instance_ticks(Instant::now()) {
            editor.runtime_mut().run_reactive_cycle();
            editor.refresh_runtime_side_effects();
            editor.mark_needs_redraw();
        }

        // 1b. Drain host commands (sample browser etc.)
        let host_commands_started = Instant::now();
        let drained_host_commands = editor.drain_host_commands();
        for command in drained_host_commands {
            match command {
                HostCommand::AuthoringTransactionBegin { id, label } => {
                    sessions
                        .pending_lisp_history_transactions
                        .insert(id, (label, app.history.clone(), app.history.undo_len()));
                    continue;
                }
                HostCommand::AuthoringTransactionEnd { id, success } => {
                    if let Some((label, checkpoint, checkpoint_len)) =
                        sessions.pending_lisp_history_transactions.remove(&id)
                    {
                        if success {
                            app::edit::squash_history_since(&mut app, checkpoint_len, label);
                        } else if let Err(error) =
                            app::edit::rollback_history_to(&mut app, checkpoint)
                        {
                            editor.handle_host_event(HostEvent::Error(format!(
                                "Lisp authoring rollback failed: {error:?}"
                            )));
                        }
                    }
                    publish_evaluated_project_scratch(&editor, &mut app, id, success);
                    continue;
                }
                HostCommand::Custom { name, payload } => {
                    if name == "native-menu-activate" {
                        if let Value::String(id) = &payload {
                            application_menu::activate(&menu_state, &mut editor, id);
                        }
                        continue;
                    }
                    let _ = current_track_for_app(&mut app, &shared.current_track);
                    if name != "set-note" {
                        // A script note drag's pending frame lands first.
                        host_commands::notes::flush_note_drag(
                            &mut app,
                            &mut editor,
                            &mut LoopCtx {
                                sessions: &mut sessions,
                                meters: &mut meters,
                                frame: &mut frame,
                                gesture: &mut gesture,
                                track_names: &mut track_names,
                                shared: &shared,
                            },
                        );
                    }
                    match handle_macro_host_command(
                        &name,
                        &payload,
                        &mut app,
                        &shared.state,
                        shared.current_track.load(Ordering::Relaxed),
                    ) {
                        MacroHostCommandOutcome::Applied => {
                            shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
                            continue;
                        }
                        MacroHostCommandOutcome::Ignored => continue,
                        MacroHostCommandOutcome::NotMacro => {}
                    }
                    dispatch_custom_host_command(
                        &name,
                        payload,
                        &mut app,
                        &mut editor,
                        &mut LoopCtx {
                            sessions: &mut sessions,
                            meters: &mut meters,
                            frame: &mut frame,
                            gesture: &mut gesture,
                            track_names: &mut track_names,
                            shared: &shared,
                        },
                    );
                }
                HostCommand::CompileInstrument { .. } | HostCommand::CompileEffect { .. } => {}
            }
        }
        // A script note drag's frame: once per batch, before the host kinds
        // sync reads the notes.
        {
            let mut ctx = LoopCtx {
                sessions: &mut sessions,
                meters: &mut meters,
                frame: &mut frame,
                gesture: &mut gesture,
                track_names: &mut track_names,
                shared: &shared,
            };
            host_commands::notes::flush_note_drag(&mut app, &mut editor, &mut ctx);
            // A queued project import or kit load runs once its off-thread DSP
            // precompilation finishes (or one turn later so its toast draws).
            crate::project_import_ui::run_pending_import(&mut app, &mut editor, &mut ctx);
            host_commands::poll_pending_kit_load(&mut app, &mut editor, &mut ctx);
        }

        let mut project_load_still_pending = false;
        if app.has_pending_project_load() {
            if live_audio_analyzer.suspend_for_project_load() {
                editor.mark_needs_redraw();
            }
            let was_pending = true;
            match app.advance_pending_project_load_nonblocking() {
                Ok(()) => {
                    if let Some((message, progress)) = app.pending_project_load_progress() {
                        editor.show_loading_toast(message, Some(progress));
                        project_load_still_pending = true;
                    } else if was_pending {
                        if let Err(error) = clear_project_script_tabs(&mut editor) {
                            editor.handle_host_event(HostEvent::Status(error));
                        }
                        push_project_scratch_to_named_buffer(&mut editor, &app);
                        push_project_views_to_ui(&mut editor, &app);
                        eprintln!(
                            "metal_seq: project load completed tracks={} current_project={:?}",
                            app.tracks.len(),
                            app.current_project_name
                        );
                        // Register all sampler track WAVs with eseqlisp for waveform display
                        for (t, path) in app.sampler_paths.iter().enumerate() {
                            if app.is_sampler_track(t) {
                                if let Some(p) = path {
                                    register_waveform_sample(p);
                                }
                            }
                        }
                        track_names = app.tracks.clone();
                        sync_shared_track_collapsed(&shared.track_collapsed, &app);
                        // `clear_project_arrangement_state` drops the region
                        // selection App-side; the clipboard lives out here and
                        // stores pattern/take IDS rather than content, so
                        // carrying it into another project would paste
                        // whatever now happens to hold those ids.
                        *shared.arrangement_clipboard.lock().unwrap() = None;
                        let restored_track = if app.tracks.is_empty() {
                            0
                        } else {
                            app.ui.cursor_track.min(app.tracks.len() - 1)
                        };
                        shared.select_single_track(restored_track, app.tracks.len());
                        app.ui.cursor_track = restored_track;
                        {
                            let mut pan_ids = shared.track_pan_ids.lock().unwrap();
                            *pan_ids = app
                                .graph
                                .track_node_ids
                                .iter()
                                .map(|ids| ids.pan_id)
                                .collect();
                            push_solo_mutes(shared.lg_raw, &app, &shared.state);
                        }
                        *shared.bus_node_ids.lock().unwrap() = app.graph.bus_node_ids.clone();
                        *shared.record_armed.lock().unwrap() = vec![false; track_names.len()];
                        *shared.armed_rack.lock().unwrap() = None;
                        shared.recording.store(false, Ordering::Relaxed);
                        frame.recording_history_open = false;
                        // Keep the shared bus mirror in sync with the loaded buses,
                        // else pull_shared_bus_state clobbers app.buses (length
                        // mismatch) and drops the group's backing bus from the UI.
                        *shared.bus_state.lock().unwrap() = app.buses.clone();
                        // Push loaded groups into the shared runtime store; the
                        // host kinds publish them.
                        *shared.track_groups.lock().unwrap() = app.groups.clone();

                        let ct = shared.current_track.load(Ordering::Relaxed);
                        let playhead = if app.tracks.is_empty() {
                            0
                        } else {
                            shared.state.transport.track_playheads[ct].load(Ordering::Relaxed)
                        };
                        let bpm = shared.state.transport.bpm.load(Ordering::Relaxed);
                        if meters.last_cpu_ui_poll_at.elapsed() >= CPU_UI_POLL_INTERVAL {
                            meters.cached_cpu_load_bits =
                                shared.state.transport.cpu_load_pct.load(Ordering::Relaxed);
                            meters.last_cpu_ui_poll_at = Instant::now();
                        }
                        let playing = shared.state.transport.playing.load(Ordering::Relaxed);
                        let epoch = shared.state.transport.pattern_epoch.load(Ordering::Relaxed);
                        meters.cached_peak_l_level = meter_display_level(f32::from_bits(
                            shared.state.transport.peak_l.load(Ordering::Relaxed),
                        ));
                        meters.cached_peak_r_level = meter_display_level(f32::from_bits(
                            shared.state.transport.peak_r.load(Ordering::Relaxed),
                        ));
                        meters.cached_track_peak_levels = read_track_peak_levels(
                            app.graph.lg,
                            &app.graph.track_node_ids,
                        );
                        meters.cached_bus_peak_levels =
                            read_bus_peak_levels(app.graph.lg, &app);
                        (
                            meters.cached_modulator_phases,
                            meters.cached_modulator_levels,
                        ) = read_modulator_display_values(app.graph.lg, &app);
                        meters.last_meter_poll_at = Instant::now();
                        let rt = editor.runtime_mut();

                        sync_project_replacement(rt, &shared.state);
                        record_preset_listings();
                        crate::param_words::set_track_word_names(&track_names);

                        if !app.tracks.is_empty() {
                            *shared.accumulator_names.lock().unwrap() =
                                build_accumulator_names(&app);
                            sync_sidebar_browser(&app, ct);
                        }

                        rt.clear_subtree_effects_for_named_target("*sequencer*");
                        rt.run_reactive_cycle();
                        editor.refresh_runtime_side_effects();
                        editor.refresh_visible_layouts_for_buffer_named("*sequencer*");
                        if let Err(error) =
                            evaluate_project_scratch_on_ui_runtime(&mut editor, &app)
                        {
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Scratch UI eval error: {error}"
                            )));
                        }
                        let _ = editor.runtime_mut().eval_str("(eseq.browser/refresh-buffer)");
                        editor.refresh_runtime_side_effects();
                        shared.ui_invalidations.clear();

                        frame.prev_current_track = ct;
                        frame.prev_playhead = playhead;
                        frame.prev_bpm = bpm;
                        frame.prev_playing = playing;
                        frame.prev_pattern_epoch = epoch;
                        frame.prev_track_playheads = track_playheads_snapshot(&shared.state, &app);
                        frame.prev_track_button_states = track_button_state_snapshot(&shared.state);
                        frame.prev_ui_epoch = shared.ui_epoch.load(Ordering::Relaxed);

                        if let Some((status, _)) = app.editor.status_message.take() {
                            eprintln!("metal_seq: project load status={status}");
                            editor.handle_host_event(HostEvent::Status(status));
                        }
                        match app.current_project_name.as_deref() {
                            Some(name) => editor.show_toast(format!("Loaded {name}"), eseqlisp::ToastKind::Success),
                            None => editor.dismiss_loading_toast(),
                        }
                    }
                }
                Err(error) => {
                    eprintln!("metal_seq: project load advance failed error={error}");
                    editor.show_toast(format!("Project load failed: {error}"), eseqlisp::ToastKind::Error);
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Error loading project: {error}"
                    )));
                }
            }
        }
        if pointer_released_this_loop && gesture.rack_control_snapshot_dirty {
            shared.state.publish_scheduler_snapshot();
            gesture.rack_control_snapshot_dirty = false;
        }
        if pointer_released_this_loop {
            // Device-param print is a hold gesture. It shares the same
            // pointer-release boundary as coalesced knob-edit history, but
            // does not create a device-p-lock gesture entry of its own.
            {
                let mut print = shared.step_print.lock().unwrap();
                print.release_device_param_gesture(&shared.state);
            }
            app.release_automation(true, false);
            app::edit::finish_active_gesture(&mut app);
        } else if !pointer_is_down {
            app.release_automation(false, false);
            app::edit::finish_active_gesture_if_idle(&mut app);
        }
        // A drag still held: sequenced triggers hear it from the snapshot.
        app::edit::publish_open_gesture_device_values(&mut app);
        ui_loop_stats.note_host_commands(host_commands_started.elapsed());

        if let Some(completed_load) =
            sessions
                .pending_saved_instrument_load
                .as_ref()
                .and_then(|pending| match pending.receiver.try_recv() {
                    Ok(result) => Some(result),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        Some(Err("Instrument load compile thread crashed".to_string()))
                    }
                })
        {
            let pending = sessions
                .pending_saved_instrument_load
                .take()
                .expect("completed saved instrument load must have pending state");
            let _ = editor
                .runtime_mut()
                .eval_str("(eseq.browser/show-loading! \"\")");
            let display_name = instrument_display_name(&pending.name);
            match &completed_load {
                Ok(_) => editor.show_toast(format!("Loaded {display_name}"), eseqlisp::ToastKind::Success),
                Err(error) => editor.show_toast(
                    format!("Couldn't load {display_name}: {error}"),
                    eseqlisp::ToastKind::Error,
                ),
            }
            match completed_load {
                Ok(result) => match apply_compiled_saved_instrument(
                    &mut app,
                    pending.target,
                    &pending.name,
                    &pending.source,
                    pending.run_mode,
                    result,
                ) {
                    Ok(SavedInstrumentLoadApply::Added { track, group_id, pad_note }) => {
                        let committed = finish_added_instrument_track(
                            track,
                            AddTrackInstrumentCtx {
                                app: &mut app,
                                editor: &mut editor,
                                shared: &shared,
                                track_names: &mut track_names,
                                group_id,
                                pad_note,
                            },
                        );
                        if let (true, Some(preset)) = (committed, pending.preset.as_deref()) {
                            apply_dropped_instrument_preset(
                                &mut app,
                                &mut editor,
                                track,
                                preset,
                                &shared.current_track,
                                &shared.ui_epoch,
                            );
                        }
                        editor.mark_needs_redraw();
                    }
                    Ok(SavedInstrumentLoadApply::Swapped {
                        track,
                        summary,
                        preserve_track_selection,
                    }) => {
                        finish_swapped_instrument_track(
                            &pending.name,
                            track,
                            summary,
                            preserve_track_selection,
                            SwapTrackInstrumentCtx {
                                app: &mut app,
                                editor: &mut editor,
                                shared: &shared,
                                track_names: &mut track_names,
                            },
                        );
                        if let Some(preset) = pending.preset.as_deref() {
                            apply_dropped_instrument_preset(
                                &mut app,
                                &mut editor,
                                track,
                                preset,
                                &shared.current_track,
                                &shared.ui_epoch,
                            );
                        }
                        editor.mark_needs_redraw();
                    }
                    Err(error) => {
                        editor.show_toast(
                            format!("Couldn't load {display_name}: {error}"),
                            eseqlisp::ToastKind::Error,
                        );
                        let action = match pending.target {
                            SavedInstrumentLoadTarget::AddTrack { .. } => "adding instrument track",
                            SavedInstrumentLoadTarget::SwapTrack { .. } => "swapping instrument",
                        };
                        editor.handle_host_event(HostEvent::Status(format!(
                            "Error {action}: {error}"
                        )));
                        editor.mark_needs_redraw();
                    }
                },
                Err(error) => {
                    let action = match pending.target {
                        SavedInstrumentLoadTarget::AddTrack { .. } => "loading instrument",
                        SavedInstrumentLoadTarget::SwapTrack { .. } => {
                            "loading instrument for swap"
                        }
                    };
                    editor.handle_host_event(HostEvent::Status(format!("Error {action}: {error}")));
                    editor.mark_needs_redraw();
                }
            }
        }

        if let Some(completed_cancel_restore) = sessions
            .pending_instrument_cancel_restore
            .as_ref()
            .and_then(|pending| match pending.receiver.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Instrument restore compile thread crashed".to_string()))
                }
            })
        {
            let pending = sessions
                .pending_instrument_cancel_restore
                .take()
                .expect("completed cancel restore must have pending state");
            let session = pending.session;
            match completed_cancel_restore {
                Ok(result) => match if let Some((seq_track, seq_slot)) = session.sequencer_target {
                    app.apply_compiled_sequencer_slot(seq_track, seq_slot, &session.name, result)
                } else {
                    app.apply_compiled_instrument_engine(
                        session.engine_id,
                        &session.name,
                        &pending.persisted_source,
                        result,
                    )
                } {
                    Ok(()) => {
                        // A fork-cancel discards its draft only now that the
                        // original is audible again; a failed restore below
                        // hands the draft session back intact.
                        if let Some(draft_dir) = pending.fork_draft_dir.as_deref() {
                            let _ = std::fs::remove_dir_all(draft_dir);
                        }
                        if let Some(buf_name) = sessions.editor_buffer_name.take() {
                            if let Err(error) = editor
                                .runtime_mut()
                                .eval_str(restore_instrument_patcher_layout_source())
                            {
                                editor.handle_host_event(HostEvent::Error(format!(
                                    "Failed to restore main editor layout: {error:?}"
                                )));
                            }
                            editor.refresh_runtime_side_effects();
                            editor.remove_buffer_by_name(&buf_name);
                        }
                        sessions.editor_mode = None;
                        crate::custom_ui::clear_session_instrument_ui_and_reload(&mut editor);
                        let rt = editor.runtime_mut();
                        present_editor_closed(rt);
                        rt.run_reactive_cycle();
                        editor.refresh_runtime_side_effects();
                        shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
                        editor.handle_host_event(HostEvent::Status("Editor cancelled".to_string()));
                        editor.mark_needs_redraw();
                    }
                    Err(error) => {
                        sessions.instrument_edit_session = Some(session);
                        let rt = editor.runtime_mut();
                        present_editor(rt, |e| {
                            e.canceling = false;
                            e.error = format!("Failed to restore instrument: {error}");
                        });
                        rt.run_reactive_cycle();
                        editor.refresh_runtime_side_effects();
                        editor.mark_needs_redraw();
                    }
                },
                Err(error) => {
                    sessions.instrument_edit_session = Some(session);
                    let rt = editor.runtime_mut();
                    present_editor(rt, |e| {
                        e.canceling = false;
                        e.error = format!("Failed to restore instrument: {error}");
                    });
                    rt.run_reactive_cycle();
                    editor.refresh_runtime_side_effects();
                    editor.mark_needs_redraw();
                }
            }
        }

        if let Some(completed_cancel_restore) = sessions
            .pending_effect_cancel_restore
            .as_ref()
            .and_then(|pending| match pending.receiver.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Some(Err("Effect restore compile thread crashed".to_string()))
                }
            })
        {
            let pending = sessions
                .pending_effect_cancel_restore
                .take()
                .expect("completed effect cancel restore must have pending state");
            let session = pending.session;
            match completed_cancel_restore {
                Ok(result) => {
                    // The restore compiled the persisted source (fork restores
                    // compile the fork origin's) with Custom origin; retain
                    // that same source rather than re-reading it by name.
                    let (restore_source, restore_asset_base) = match session.fork_restore.as_ref()
                    {
                        Some(restore) => (
                            restore.persisted_source.clone(),
                            restore.origin_path.parent().map(Path::to_path_buf),
                        ),
                        None => (
                            match &session.mode {
                                EffectEditMode::EditExisting { persisted_source } => {
                                    persisted_source.clone()
                                }
                                EffectEditMode::CreateDraft { .. } => {
                                    session.last_valid_source.clone()
                                }
                            },
                            session.path.parent().map(Path::to_path_buf),
                        ),
                    };
                    match apply_compiled_effect_edit_session(
                        &mut app,
                        &session,
                        &session.name,
                        result,
                        &restore_source,
                        restore_asset_base,
                        sequencer::lisp_host::DGenSourceOrigin::Custom,
                    ) {
                        Ok(()) => {
                            // See the instrument restore above: the forked
                            // draft dir outlives a failed restore.
                            if let Some(draft_dir) = pending.fork_draft_dir.as_deref() {
                                let _ = std::fs::remove_dir_all(draft_dir);
                            }
                            if let Some(buf_name) = sessions.editor_buffer_name.take() {
                                if let Err(error) = editor
                                    .runtime_mut()
                                    .eval_str(restore_instrument_patcher_layout_source())
                                {
                                    editor.handle_host_event(HostEvent::Error(format!(
                                        "Failed to restore main editor layout: {error:?}"
                                    )));
                                }
                                editor.refresh_runtime_side_effects();
                                editor.remove_buffer_by_name(&buf_name);
                            }
                            sessions.editor_mode = None;
                            crate::custom_ui::clear_session_audio_fx_ui_and_reload(&mut editor);
                            let rt = editor.runtime_mut();
                            present_editor_closed(rt);
                            if let EffectEditTarget::Bus { .. } = session.target {
                                *shared.bus_state.lock().unwrap() = app.buses.clone();
                            }
                            rt.run_reactive_cycle();
                            editor.refresh_runtime_side_effects();
                            editor.refresh_visible_layouts_for_buffer_named("*fx*");
                            shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
                            shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
                            editor.handle_host_event(HostEvent::Status(
                                "Editor cancelled".to_string(),
                            ));
                            editor.mark_needs_redraw();
                        }
                        Err(error) => {
                            sessions.effect_edit_session = Some(session);
                            let rt = editor.runtime_mut();
                            present_editor(rt, |e| {
                                e.canceling = false;
                                e.error = format!("Failed to restore effect: {error}");
                            });
                            rt.run_reactive_cycle();
                            editor.refresh_runtime_side_effects();
                            editor.mark_needs_redraw();
                        }
                    }
                }
                Err(error) => {
                    sessions.effect_edit_session = Some(session);
                    let rt = editor.runtime_mut();
                    present_editor(rt, |e| {
                        e.canceling = false;
                        e.error = format!("Failed to restore effect: {error}");
                    });
                    rt.run_reactive_cycle();
                    editor.refresh_runtime_side_effects();
                    editor.mark_needs_redraw();
                }
            }
        }

        if let Some(completed_preview) =
            sessions
                .pending_instrument_preview
                .as_ref()
                .and_then(|pending| match pending.receiver.try_recv() {
                    Ok(result) => Some(Ok((
                        pending.generation,
                        pending.layout.clone(),
                        result,
                    ))),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(())),
                })
        {
            let _ = sessions.pending_instrument_preview.take();
            let mut replan_after_preview = false;
            match completed_preview {
                Ok((generation, layout_override, outcome)) => {
                    if let Some(session) = sessions.instrument_edit_session.as_mut() {
                        if session.preview_generation == generation {
                            publish_preview_shapes(outcome.shapes, &session.path);
                            // Cable shapes and the failed-node border are
                            // derived paint state: repaint even when no
                            // presented value changes (a repeat failure).
                            editor.mark_needs_redraw();
                            match outcome.result {
                                Ok(CompiledPreview { source, layout, result }) => {
                                  let generated_c = result.manifest.dylib_path.with_extension("c");
                                  let apply_result = if let Some((seq_track, seq_slot)) =
                                      session.sequencer_target
                                  {
                                      app.apply_compiled_sequencer_slot(
                                          seq_track,
                                          seq_slot,
                                          &session.name,
                                          result,
                                      )
                                  } else {
                                      app.apply_compiled_instrument_engine(
                                          session.engine_id,
                                          &session.name,
                                          &source,
                                          result,
                                      )
                                  };
                                  match apply_result {
                                    Ok(()) => {
                                        if session.sequencer_target.is_some() {
                                            shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
                                        }
                                        sessions.editor_generated_c = Some((session.path.clone(), generated_c));
                                        super::host_commands::refresh_generated_c_buffer(
                                            &mut editor,
                                            sessions.editor_generated_c.as_ref().map(|(_, c)| c.as_path()),
                                        );
                                        session.last_valid_source = source;
                                        session.last_valid_layout = layout_override.or(layout);
                                        session.visible_revision_valid = true;
                                        replan_after_preview = session.learn_target_path.is_some();
                                        let dirty = session.is_dirty();
                                        let rt = editor.runtime_mut();
                                        present_editor(rt, |e| {
                                            e.error.clear();
                                            e.dirty = dirty;
                                        });
                                        rt.run_reactive_cycle();
                                        editor.refresh_runtime_side_effects();
                                        shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
                                        editor.handle_host_event(HostEvent::Status(format!(
                                            "Previewed instrument '{}'",
                                            session.name
                                        )));
                                    }
                                    Err(error) => {
                                        session.visible_revision_valid = false;
                                        editor_error(&mut editor, error);
                                    }
                                  }
                                },
                                Err(error) => {
                                    session.visible_revision_valid = false;
                                    editor_error(&mut editor, error);
                                }
                            }
                        }
                    }
                }
                Err(()) => {
                    if let Some(session) = sessions.instrument_edit_session.as_mut() {
                        session.visible_revision_valid = false;
                        editor_error(&mut editor, "Instrument preview compile thread crashed");
                    }
                }
            }
            if replan_after_preview {
                if let Some(session) = sessions.instrument_edit_session.as_ref() {
                    match launch_learn_job(
                        &app,
                        session,
                        LearnLaunchKind::Plan,
                        sequencer::learn_job::LearnTrainingConfig::default(),
                        None,
                        None,
                    ) {
                        Ok(job) => {
                            replace_learn_job(&mut sessions.pending_learn_job, job);
                            present_learn(editor.runtime_mut(), |l| {
                                l.phase = "planning".to_string()
                            });
                            editor.runtime_mut().run_reactive_cycle();
                            editor.refresh_runtime_side_effects();
                        }
                        Err(error) => {
                            let rt = editor.runtime_mut();
                            present_learn_error(rt, error);
                            rt.run_reactive_cycle();
                            editor.refresh_runtime_side_effects();
                        }
                    }
                }
            }
        }

        if let Some(completed_preview) =
            sessions
                .pending_effect_preview
                .as_ref()
                .and_then(|pending| match pending.receiver.try_recv() {
                    Ok(result) => Some(Ok((
                        pending.generation,
                        pending.layout.clone(),
                        result,
                    ))),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(())),
                })
        {
            let _ = sessions.pending_effect_preview.take();
            match completed_preview {
                Ok((generation, layout_override, outcome)) => {
                    if let Some(session) = sessions.effect_edit_session.as_mut() {
                        if session.preview_generation == generation {
                            publish_preview_shapes(outcome.shapes, &session.path);
                            // Cable shapes and the failed-node border are
                            // derived paint state: repaint even when no
                            // presented value changes (a repeat failure).
                            editor.mark_needs_redraw();
                            match outcome.result {
                                Ok(CompiledPreview { source, layout, result }) => {
                                    let name = session.name.clone();
                                    let generated_c = result.manifest.dylib_path.with_extension("c");
                                    match apply_compiled_effect_edit_session(
                                        &mut app,
                                        session,
                                        &name,
                                        result,
                                        &source,
                                        session.path.parent().map(Path::to_path_buf),
                                        sequencer::lisp_host::DGenSourceOrigin::Draft,
                                    ) {
                                        Ok(()) => {
                                            session.last_valid_source = source;
                                            session.last_valid_layout = layout_override.or(layout);
                                            session.visible_revision_valid = true;
                                            let dirty = session.is_dirty();
                                            sessions.editor_generated_c = Some((session.path.clone(), generated_c));
                                            super::host_commands::refresh_generated_c_buffer(
                                                &mut editor,
                                                sessions.editor_generated_c.as_ref().map(|(_, c)| c.as_path()),
                                            );
                                            let rt = editor.runtime_mut();
                                            present_editor(rt, |e| {
                                                e.error.clear();
                                                e.dirty = dirty;
                                            });
                                            if let EffectEditTarget::Bus { .. } = session.target {
                                                *shared.bus_state.lock().unwrap() =
                                                    app.buses.clone();
                                            }
                                            rt.run_reactive_cycle();
                                            editor.refresh_runtime_side_effects();
                                            editor.refresh_visible_layouts_for_buffer_named("*fx*");
                                            shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
                                            shared.ui_epoch.fetch_add(1, Ordering::Relaxed);
                                            editor.handle_host_event(HostEvent::Status(format!(
                                                "Previewed effect '{}'",
                                                session.name
                                            )));
                                        }
                                        Err(error) => {
                                            session.visible_revision_valid = false;
                                            editor_error(&mut editor, error);
                                        }
                                    }
                                }
                                Err(error) => {
                                    session.visible_revision_valid = false;
                                    editor_error(&mut editor, error);
                                }
                            }
                        }
                    }
                }
                Err(()) => {
                    if let Some(session) = sessions.effect_edit_session.as_mut() {
                        session.visible_revision_valid = false;
                        editor_error(&mut editor, "Effect preview compile thread crashed");
                    }
                }
            }
        }
        let drafts_finished = host_commands::drafts::poll_draft_compiles(
            &mut app,
            &mut editor,
            &mut sessions,
            &shared.ui_epoch,
        );
        host_commands::shape_lab::poll_draft_outcomes(
            &mut editor,
            &mut sessions.shape_solves,
            drafts_finished,
            &sessions.pending_draft_compiles,
        );
        host_commands::shape_lab::poll_shape_solves(&mut editor, &mut sessions.shape_solves);
        host_commands::script_solves::poll_script_solves(&mut editor, &mut sessions.script_solves);
        poll_learn_job(
            &mut app,
            &mut sessions,
            &mut editor,
        );
        crate::explorer::poll_explorer_job(&app, &mut sessions, &shared, &mut editor);
        crate::sample_import_ui::stems::poll_stem_jobs(&mut editor);
        // Jev ghost-cable suggestions (eseq-c049): the patcher render pass
        // queues one request per newly selected node. Hold each until the
        // selection has settled on it (clicking through nodes sends one call,
        // not one per node), send it on its own thread, and hand answers back
        // as they land.
        let due_jev_requests = take_due_jev_requests(
            &mut sessions.queued_jev_suggestions,
            eseqlisp::widget_render::patcher::take_jev_suggestion_requests(),
            Instant::now(),
            eseqlisp::widget_render::patcher::jev_suggestion_wanted,
        );
        for request in due_jev_requests {
            // An older request for this widget is superseded: its answer would
            // be dropped on arrival, so stop waiting on it now.
            sessions
                .pending_jev_suggestions
                .retain(|pending| pending.key != request.key);
            let (tx, rx) = std::sync::mpsc::channel();
            let body = request.body;
            std::thread::spawn(move || {
                let _ = tx.send(sequencer::agent::jev::system_one(&body));
            });
            sessions.pending_jev_suggestions.push(PendingJevSuggestion {
                key: request.key,
                fingerprint: request.fingerprint,
                receiver: rx,
            });
        }
        let mut jev_changed = false;
        let mut jev_errors = Vec::new();
        sessions.pending_jev_suggestions.retain(|pending| {
            // The selection moved on while this was in flight; nothing will
            // draw its answer, so it must not hold the loop at active cadence.
            if !eseqlisp::widget_render::patcher::jev_suggestion_wanted(
                pending.key,
                pending.fingerprint,
            ) {
                return false;
            }
            let result = match pending.receiver.try_recv() {
                Ok(result) => result,
                Err(std::sync::mpsc::TryRecvError::Empty) => return true,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err("jev worker disconnected".to_string())
                }
            };
            let failed = result.as_ref().err().cloned();
            if eseqlisp::widget_render::patcher::resolve_jev_suggestions(
                pending.key,
                pending.fingerprint,
                result,
            ) {
                jev_changed = true;
                jev_errors.extend(failed);
            }
            false
        });
        for error in jev_errors {
            editor.handle_host_event(HostEvent::Status(format!(
                "Jev suggestions failed: {error}"
            )));
        }
        if jev_changed {
            editor.mark_needs_redraw();
        }
        let mut completed_agentic = Vec::new();
        for (key, pending) in &sessions.pending_agentic_bubbles {
            match pending.receiver.try_recv() {
                Ok(result) => completed_agentic.push((key.clone(), result)),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => completed_agentic
                    .push((key.clone(), Err("request worker disconnected".to_string()))),
            }
        }
        for (key, result) in completed_agentic {
            let Some(pending) = sessions.pending_agentic_bubbles.remove(&key) else {
                continue;
            };
            match result {
                Ok(output) => match output {
                    sequencer::agent::agentic_bubble::AgenticBubbleOutput::Macro {
                        macro_name,
                        source,
                    } => match eseqlisp::widget_render::patcher::resolve_agentic_bubble(
                        &pending.path,
                        pending.intent,
                        &pending.bubble_id,
                        pending.generation,
                        &macro_name,
                        &source,
                    ) {
                        Ok(()) => {
                            eprintln!(
                                "[agentic-bubble] host materialized path={} bubble={} generation={} macro={}",
                                pending.path.display(),
                                pending.bubble_id,
                                pending.generation,
                                macro_name
                            );
                            editor.refresh_runtime_side_effects();
                            editor.mark_needs_redraw();
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Generated macro '{}'",
                                macro_name
                            )));
                        }
                        Err(error) => {
                            eprintln!(
                                "[agentic-bubble] host materialize failed path={} bubble={} generation={} error={}",
                                pending.path.display(),
                                pending.bubble_id,
                                pending.generation,
                                error
                            );
                            eseqlisp::widget_render::patcher::fail_agentic_bubble(
                                &pending.path,
                                &pending.bubble_id,
                                pending.generation,
                                "materialize failed",
                                error.clone(),
                            );
                            editor.mark_needs_redraw();
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Agentic bubble failed: {error}"
                            )));
                        }
                    },
                    sequencer::agent::agentic_bubble::AgenticBubbleOutput::MacroEdit { source } => {
                        let macro_name = extract_macro_name_from_defmacro(&source)
                            .unwrap_or_else(|| "macro".to_string());
                        match eseqlisp::widget_render::patcher::resolve_agentic_bubble_macro_edit(
                            &pending.path,
                            pending.intent,
                            &pending.bubble_id,
                            pending.generation,
                            &macro_name,
                            &source,
                        ) {
                            Ok(()) => {
                                // The edit landed in dsp.lisp without touching
                                // interaction state, so no writeback payload
                                // (and therefore no compile) is coming from the
                                // patcher — kick one here or the new macro is
                                // visible but silent until an unrelated edit.
                                match std::fs::read_to_string(&pending.path) {
                                    Ok(source) => match pending.intent {
                                        eseqlisp::widget_render::patcher::PatcherIntent::Instrument => {
                                            if let Some(session) =
                                                sessions.instrument_edit_session.as_mut()
                                            {
                                                edit_sessions::queue_instrument_preview_compile(
                                                    session,
                                                    &mut sessions.pending_instrument_preview,
                                                    source,
                                                    app.graph.sample_rate,
                                                );
                                            }
                                        }
                                        eseqlisp::widget_render::patcher::PatcherIntent::Effect => {
                                            if let Some(session) =
                                                sessions.effect_edit_session.as_mut()
                                            {
                                                edit_sessions::queue_effect_preview_compile(
                                                    session,
                                                    &mut sessions.pending_effect_preview,
                                                    source,
                                                    app.graph.sample_rate,
                                                );
                                            }
                                        }
                                    },
                                    Err(error) => eprintln!(
                                        "[agentic-bubble] macro edit recompile skipped path={} error={error}",
                                        pending.path.display()
                                    ),
                                }
                                editor.refresh_runtime_side_effects();
                                editor.mark_needs_redraw();
                                editor.handle_host_event(HostEvent::Status(format!(
                                    "Updated macro '{}'",
                                    macro_name
                                )));
                            }
                            Err(error) => {
                                eseqlisp::widget_render::patcher::fail_agentic_bubble(
                                    &pending.path,
                                    &pending.bubble_id,
                                    pending.generation,
                                    "materialize failed",
                                    error.clone(),
                                );
                                editor.mark_needs_redraw();
                                editor.handle_host_event(HostEvent::Status(format!(
                                    "Agentic bubble failed: {error}"
                                )));
                            }
                        }
                    }
                    sequencer::agent::agentic_bubble::AgenticBubbleOutput::Connections { ops } => {
                        match eseqlisp::widget_render::patcher::resolve_agentic_bubble_connections(
                            &pending.path,
                            pending.intent,
                            &pending.bubble_id,
                            pending.generation,
                            &ops,
                        ) {
                            Ok(report) => {
                                // The plan bypassed the widget's own event
                                // handling, so nothing has told the patch to
                                // recompile. Fire the same semantic change a
                                // mouse-drawn cable does, or the cables appear
                                // and the patch stays silent.
                                editor.notify_patcher_semantic_change(&pending.path);
                                // The applied cables and inlined values are text
                                // the patcher has never measured, and it only
                                // wraps text whose glyph widths a measure pass
                                // cached.
                                editor.runtime_mut().invalidate_layout_deferred();
                                editor.refresh_runtime_side_effects();
                                editor.mark_needs_redraw();
                                let mut status = report.applied.join("; ");
                                if !report.skipped.is_empty() {
                                    status.push_str(&format!(
                                        " (skipped: {})",
                                        report.skipped.join("; ")
                                    ));
                                }
                                editor.handle_host_event(HostEvent::Status(status));
                            }
                            Err(error) => {
                                eseqlisp::widget_render::patcher::fail_agentic_bubble(
                                    &pending.path,
                                    &pending.bubble_id,
                                    pending.generation,
                                    "connection plan rejected",
                                    error.clone(),
                                );
                                editor.mark_needs_redraw();
                                editor.handle_host_event(HostEvent::Status(format!(
                                    "Agentic bubble failed: {error}"
                                )));
                            }
                        }
                    }
                    sequencer::agent::agentic_bubble::AgenticBubbleOutput::Answer { text } => {
                        eseqlisp::widget_render::patcher::resolve_agentic_bubble_answer(
                            &pending.path,
                            &pending.bubble_id,
                            pending.generation,
                            text,
                        );
                        // The answer is text the patcher has never measured, and
                        // it only wraps text whose glyph widths are cached by a
                        // measure pass. Without a relayout the bubble draws
                        // nothing until some later interaction forces one.
                        editor.runtime_mut().invalidate_layout_deferred();
                        editor.refresh_runtime_side_effects();
                        editor.mark_needs_redraw();
                        editor.handle_host_event(HostEvent::Status(
                            "Agentic bubble answered".to_string(),
                        ));
                    }
                },
                Err(error) => {
                    eprintln!(
                        "[agentic-bubble] host generation failed path={} bubble={} generation={} error={}",
                        pending.path.display(),
                        pending.bubble_id,
                        pending.generation,
                        error
                    );
                    eseqlisp::widget_render::patcher::fail_agentic_bubble(
                        &pending.path,
                        &pending.bubble_id,
                        pending.generation,
                        "generation failed",
                        error.clone(),
                    );
                    editor.mark_needs_redraw();
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Agentic bubble failed: {error}"
                    )));
                }
            }
        }
        if project_load_still_pending {
            // Loading skips the reactive tick (App state is half-built), but
            // the editor still holds the pre-load UI, so present it with the
            // progress toast on top between steps.
            if (editor.needs_redraw() || editor.toast_animating())
                && frame_pacer.is_due(Instant::now())
            {
                render_live_resize(&mut editor, &mut backend, &mut frame_pacer, &mut ui_loop_stats);
            }
            // Keep asynchronous progress bounded by the existing UI cadence
            // instead of spinning.
            return Ok(HostLoopControl::WaitUntil(Instant::now() + frame_interval));
        }

        let (cols, rows) =
            sync_backend_zoom_and_grid(&mut editor, backend, &mut last_persisted_ui_zoom);
        mark_loop_pass("commands");
        match reactive_tick_and_render(
            &mut app,
            &mut editor,
            &mut backend,
            &mut LoopCtx {
                sessions: &mut sessions,
                meters: &mut meters,
                frame: &mut frame,
                gesture: &mut gesture,
                track_names: &mut track_names,
                shared: &shared,
            },
            TickInputs {
                cols,
                rows,
            },
            &mut frame_pacer,
            &mut ui_loop_stats,
        )? {
            TickFlow::Quit => return Ok(HostLoopControl::Exit),
            TickFlow::Continue => {
                if !window_revealed {
                    backend.show_window();
                    window_revealed = true;
                }
            }
        }
        // The palette's search entries are walked here, between frames while
        // input is quiet, rather than on the first letter typed into it: the
        // walk scans the instrument and package trees on disk (~0.1s warm,
        // near 1s on a cold disk). The tick above drops the entries when what
        // they list moved, so this re-walks them after startup and after
        // each change. Waits out the preset index build, whose unfinished
        // names would be walked as empty and walked again when it lands.
        // A held pointer is a drag that may only be resting.
        if !editor.palette_search_warm()
            && !gesture.pointer_down
            && frame.last_input_at.0.elapsed() >= PALETTE_WARM_INPUT_QUIET
            && !sequencer::lisp_host::preset_name_index_building()
        {
            editor.warm_palette_search();
        }
        Ok(HostLoopControl::WaitUntil(frame_pacer.next_host_tick(
            Instant::now(),
            editor.needs_redraw() || host_animation_active(&editor, backend, &gesture),
            shared.state.transport.playing.load(Ordering::Relaxed) || sessions.pending_learn_job.is_some() || sessions.explorer.is_active() || !sessions.pending_jev_suggestions.is_empty() || !sessions.queued_jev_suggestions.is_empty()
                || sessions.shape_solves.busy() || sessions.script_solves.busy() || !sessions.pending_draft_compiles.is_empty()
                || shared.sample_browser.borrow().is_pending()
                || sessions.pending_kit_load.is_some()
                || sessions.pending_project_import.is_some()
                || sessions.pending_saved_instrument_load.is_some(),
        )))
    })?;

    #[cfg(target_os = "macos")]
    drop(native_menu);
    let _ = backend.teardown();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    #[test]
    fn pending_pointer_drag_is_dispatched_before_release_can_clear_it() {
        let drag = MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: 17,
            row: 4,
            modifiers: KeyModifiers::NONE,
        };
        let mut pending = Some((drag, (17.75, 4.25)));
        let mut dispatched = Vec::new();

        let flushed = flush_pending_pointer_drag(&mut pending, |mouse, col, row| {
            dispatched.push((mouse.kind, col, row));
        });

        assert!(flushed);
        assert!(pending.is_none());
        assert_eq!(
            dispatched,
            vec![(MouseEventKind::Drag(MouseButton::Left), 17.75, 4.25)]
        );
    }
}
