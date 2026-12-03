use super::*;

pub(crate) fn midi_fx_option_index(fx_name: &str, param_idx: usize, label: &str) -> Option<usize> {
    sequencer::lisp_host::load_midi_fx_descriptor(fx_name)
        .and_then(|desc| desc.params.get(param_idx).cloned())
        .and_then(|param| match param.kind {
            sequencer::effects::ParamKind::Enum { labels } => {
                labels.iter().position(|item| item == label)
            }
            _ => None,
        })
}

pub(super) const METER_FLOOR_DBFS: f32 = -60.0;

pub(crate) fn master_meter_level(peak: f32) -> f64 {
    if peak <= 0.0 || !peak.is_finite() {
        0.0
    } else {
        let db = 20.0 * peak.log10();
        ((db - METER_FLOOR_DBFS) / -METER_FLOOR_DBFS).clamp(0.0, 1.0) as f64
    }
}

pub(crate) fn quantize_meter_level(level: f64) -> f64 {
    ((level.clamp(0.0, 1.0) * METER_LEVEL_STEPS).round()) / METER_LEVEL_STEPS
}

pub(crate) fn meter_display_level(peak: f32) -> f64 {
    quantize_meter_level(master_meter_level(peak))
}

/// The rack panel's view state reset on a project replacement
/// (`content/ui/effects/state.lisp`).
const RESET_RACK_PANEL_VIEWS: &str = "eseq.effects.state/reset-rack-panel-views!";

/// A project replaced the previous one (a load, a new project): publish its
/// patterns and forget the rack panels' views (they are keyed by track ids,
/// which restart with every project). Not a playback update. The scene bank
/// view resets through the host kinds: a load replaces every bank instance.
pub(crate) fn sync_project_replacement(rt: &mut Runtime, state: &Arc<SequencerState>) {
    sync_scene_slot_state(rt, state);
    if rt.has_global(RESET_RACK_PANEL_VIEWS) {
        if let Err(error) = rt.invoke_global(RESET_RACK_PANEL_VIEWS, Vec::new()) {
            eprintln!("[project] could not reset the rack panel views: {error:?}");
        }
    }
}

/// Re-list the saved Sounds and kits into the presented record (the
/// `browser.sound-presets` / `kit-presets` source).
pub(crate) fn record_preset_listings() {
    record_sound_presets();
    record_kit_presets();
}

/// Lists the drum-rack kits the browser's Kits tab shows
/// (docs/drum-rack-v2-spec.md, "Polish") into the presented record, the
/// `browser.kit-presets` source. One entry per `.kit` file, with the pad
/// count so a kit reads as a kit and not as another Sound.
pub(crate) fn record_kit_presets() {
    let kits = sequencer::project::list_kit_presets().unwrap_or_default();
    let files = kits
        .into_iter()
        .filter_map(|path| {
            let kit = sequencer::project::load_kit_preset_summary(&path).ok()?;
            let name = if kit.metadata.name.trim().is_empty() {
                path.file_stem()?.to_str()?.to_string()
            } else {
                kit.metadata.name
            };
            Some(crate::presented::PresetFile {
                file_type: "kit",
                icon: "sampler",
                name,
                path: path.to_string_lossy().to_string(),
                pads: kit.pad_count,
                author: kit.metadata.author,
                tags: kit.metadata.tags,
            })
        })
        .collect();
    crate::presented::present_kit_presets(files);
}

/// Browser icon for a saved Sound. Every Sound is serialized as a rack track,
/// but most hold a single slot: those read as the instrument they wrap
/// (custom instrument or sampler) so the Sounds tab matches the Instruments
/// and Samples tabs. Anything with several slots is a genuine instrument
/// rack and takes the sidebar's rack glyph.
pub(crate) fn sound_preset_icon(preset: &sequencer::project::ProjectSoundPreset) -> &'static str {
    use sequencer::project::{ProjectInstrumentType, ProjectTrackKind};
    let ProjectTrackKind::Rack { slots, .. } = &preset.track.kind else {
        return "piano";
    };
    match slots.as_slice() {
        [slot] => match slot.instrument_type {
            ProjectInstrumentType::Empty => "",
            ProjectInstrumentType::Sampler => "waveform",
            ProjectInstrumentType::Modulator => "sine",
            ProjectInstrumentType::Custom | ProjectInstrumentType::Rack => "piano",
        },
        _ => "sampler",
    }
}

/// Lists the saved Sounds the browser's Sounds tab shows into the presented
/// record, the `browser.sound-presets` source.
pub(crate) fn record_sound_presets() {
    let sounds = sequencer::project::list_sound_presets().unwrap_or_default();
    let files = sounds
        .into_iter()
        .filter_map(|path| {
            let preset = sequencer::project::load_sound_preset(&path).ok()?;
            let icon = sound_preset_icon(&preset);
            let name = if preset.metadata.name.trim().is_empty() {
                path.file_stem()?.to_str()?.to_string()
            } else {
                preset.metadata.name
            };
            Some(crate::presented::PresetFile {
                file_type: "sound",
                icon,
                name,
                path: path.to_string_lossy().to_string(),
                pads: 0,
                author: preset.metadata.author,
                tags: preset.metadata.tags,
            })
        })
        .collect();
    crate::presented::present_sound_presets(files);
}

pub(crate) const PROJECT_SCRATCH_BUFFER_NAME: &str = "*scratch*";

pub(super) fn project_scratch_source_path() -> PathBuf {
    sequencer::paths::project_scratch_source_path()
}

pub(crate) fn clear_project_script_tabs(editor: &mut Editor) -> Result<(), String> {
    editor
        .runtime_mut()
        .eval_str("(eseq.seq-step-tabs/seq-clear-project-script-tabs)")
        .map_err(|error| format!("Failed to clear project script tabs: {error:?}"))?;
    editor.refresh_runtime_side_effects();
    Ok(())
}

pub(super) fn project_script_load_path(line: &str) -> Option<String> {
    let tokens = Parser::new(line.to_string()).parse().ok()?;
    let expressions = ASTParser::new(tokens).parse().ok()?;
    let [Expression::List(items)] = expressions.as_slice() else {
        return None;
    };
    match items.as_slice() {
        [Expression::Symbol(load), Expression::String(path)] if load == "load" => {
            Some(path.clone())
        }
        _ => None,
    }
}

pub(super) fn canonical_project_script_path(path: &str) -> PathBuf {
    let path = Path::new(path);
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        sequencer::app_paths::app_paths()
            .project_script_root()
            .join(path)
    };
    std::fs::canonicalize(&absolute).unwrap_or(absolute)
}

pub(crate) fn remove_project_script_from_scratch(editor: &mut Editor, source_path: &str) -> bool {
    let target = canonical_project_script_path(source_path);
    let Some(buffer) = editor
        .buffers
        .iter_mut()
        .find(|buffer| buffer.name == PROJECT_SCRATCH_BUFFER_NAME)
    else {
        return false;
    };

    let mut removed = false;
    let mut previous_blank = true;
    let mut kept = Vec::with_capacity(buffer.lines.len());
    for line in &buffer.lines {
        let matches_target = project_script_load_path(line)
            .is_some_and(|path| canonical_project_script_path(&path) == target);
        if matches_target {
            removed = true;
            continue;
        }
        let blank = line.trim().is_empty();
        if blank && previous_blank {
            continue;
        }
        kept.push(line.clone());
        previous_blank = blank;
    }
    while kept.last().is_some_and(|line| line.trim().is_empty()) {
        kept.pop();
    }
    if removed {
        buffer.set_text(&kept.join("\n"));
        editor.mark_needs_redraw();
    }
    removed
}

/// `Some(module)` when `line` is a one-line `(import module …)` form.
pub(crate) fn project_script_import_module(line: &str) -> Option<String> {
    let tokens = Parser::new(line.to_string()).parse().ok()?;
    let expressions = ASTParser::new(tokens).parse().ok()?;
    let [Expression::List(items)] = expressions.as_slice() else {
        return None;
    };
    match items.as_slice() {
        [Expression::Symbol(import), Expression::Symbol(module), ..] if import == "import" => {
            Some(module.clone())
        }
        _ => None,
    }
}

pub(crate) fn push_project_scratch_to_named_buffer(editor: &mut Editor, app: &app::App) {
    let scratch_text = app.editor.scratch_buffer.clone();
    let scratch_cursor = app.editor.scratch_cursor;

    let id = editor.upsert_scratch_buffer(PROJECT_SCRATCH_BUFFER_NAME, &scratch_text);
    let scratch_path = project_scratch_source_path();
    if let Some(buffer) = editor.buffers.iter_mut().find(|buffer| buffer.id == id) {
        buffer.path = Some(scratch_path);
    }

    if editor.active_buffer().name == PROJECT_SCRATCH_BUFFER_NAME {
        let buffer = editor.active_buffer_mut();
        let row = scratch_cursor.0.min(buffer.lines.len().saturating_sub(1));
        let col = scratch_cursor.1.min(buffer.lines[row].len());
        buffer.cursor = (row, col);
    }
}

/// Bring back every LEGACY rack-owned graph sequencer (a plain script a rack
/// recorded), each evaluated under its rack. Kind instances never come
/// through here: they are project data, published once their kind registers
/// (instance-kinds spec §5), and recorded `(import …)` sources of kind
/// modules were migrated to instances when the project opened (§10).
fn replay_rack_sequencer_sources(editor: &mut Editor, app: &app::App) -> Result<(), String> {
    let mut failures = Vec::new();
    for group in &app.groups {
        let Some(rack) = group.rack.as_ref() else { continue };
        for sequencer in &rack.sequencers {
            if sequencer.source.trim().is_empty() {
                continue;
            }
            if let Err(error) = crate::host_commands::evaluate_rack_sequencer_source(
                editor,
                app,
                group.id,
                &sequencer.source,
            ) {
                failures.push(format!("{} ({}): {error}", sequencer.sequencer_name, group.name));
            }
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!("Rack sequencers: {}", failures.join("; ")))
    }
}

pub(crate) fn evaluate_project_scratch_on_ui_runtime(
    editor: &mut Editor,
    app: &app::App,
) -> Result<(), String> {
    let scratch_text = app.state.scratch_source();
    if scratch_text.trim().is_empty() {
        crate::host_commands::packages::sync_package_overrides(editor, &app.state);
        return replay_rack_sequencer_sources(editor, app);
    }

    let overlays = editor.snapshot_file_backed_sources();
    let report = editor.runtime_mut().eval_source_transactional(
        Some(project_scratch_source_path()),
        &scratch_text,
        overlays,
    );
    let result = if report.success {
        replay_rack_sequencer_sources(editor, app)
    } else {
        let failure = report.failure_message();
        eprintln!(
            "metal_seq: project scratch UI eval failed path={} error={failure}",
            project_scratch_source_path().display()
        );
        Err(failure)
    };
    editor.process_lisp_reload_report(report);
    // The project's packages show and the previous project's stop showing.
    crate::host_commands::packages::sync_package_overrides(editor, &app.state);
    if let Some(status) = editor.runtime_mut().take_status_message() {
        editor.show_transient_message(status);
    }
    result
}

/// Before a save: the views rail's state, as `eseq.views/saved-state` gives
/// it, printed for the project file. Left as it was when the views module is
/// not loaded (a host without the Lisp UI).
pub(crate) fn pull_views_state_into_project(editor: &mut Editor, app: &mut app::App) {
    if let Ok(Some(value)) = editor.runtime_mut().eval_str("(eseq.views/saved-state)") {
        app.editor.views_state = eseqlisp::vm::format_lisp_value(&value);
    }
}

/// After a project opened (or a new one started): hand the saved views back
/// to `eseq.views/restore-state`, nil when the project carries none.
pub(crate) fn push_project_views_to_ui(editor: &mut Editor, app: &app::App) {
    let state = app.editor.views_state.trim();
    let source = if state.is_empty() {
        "(eseq.views/restore-state nil)".to_string()
    } else {
        // The state is a printed list of plain values: quoted, it reads back.
        format!("(eseq.views/restore-state '{state})")
    };
    if let Err(error) = editor.runtime_mut().eval_str(&source) {
        // Tolerated: a host without the views module, or a state this
        // version cannot read. The project still opens, on Main.
        eprintln!("metal_seq: views were not restored: {error:?}");
        let _ = editor.runtime_mut().eval_str("(eseq.views/restore-state nil)");
    }
    editor.refresh_runtime_side_effects();
}

pub(crate) fn pull_named_scratch_buffer_into_project(editor: &Editor, app: &mut app::App) {
    let Some(buffer) = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == PROJECT_SCRATCH_BUFFER_NAME)
    else {
        return;
    };

    let text = buffer.text();
    let cursor = buffer.cursor;
    if app.editor.scratch_buffer != text || app.editor.scratch_cursor != cursor {
        // Keep the draft current for project persistence, but do not publish it to
        // the scheduler. Editing *scratch* must have no execution side effects.
        app.editor.scratch_buffer = text;
        app.editor.scratch_cursor = cursor;
    }
}

pub(crate) fn publish_evaluated_project_scratch(
    editor: &Editor,
    app: &mut app::App,
    transaction_id: u64,
    success: bool,
) -> bool {
    if !success {
        return false;
    }
    let Some(buffer) = editor.buffers.iter().find(|buffer| {
        buffer.id as u64 == transaction_id && buffer.name == PROJECT_SCRATCH_BUFFER_NAME
    }) else {
        return false;
    };

    app.state.set_scratch_source(buffer.text());
    app.editor.scratch_runtime = None;
    true
}

pub(crate) fn current_custom_instrument_name(app: &app::App, track: usize) -> Option<String> {
    if app.tracks.is_empty() || app.is_sampler_track(track) {
        None
    } else if let Some(Some(engine_id)) = app.graph.track_engine_ids.get(track) {
        app.editor
            .engine_registry
            .get(*engine_id)
            .map(|engine| engine.name.clone())
    } else {
        app.tracks.get(track).cloned()
    }
}

/// The loaded preset name of the first `count` tracks ("" when none):
/// the `track` host kind's `preset`.
pub(crate) fn track_loaded_presets(app: &app::App, count: usize) -> Vec<String> {
    let sound = app.state.pattern.track_sound_state.lock().unwrap();
    (0..count)
        .map(|t| {
            sound
                .get(t)
                .and_then(|meta| meta.loaded_preset.clone())
                .unwrap_or_default()
        })
        .collect()
}

/// Record what the browser sidebar shows for `track` (the `browser` host
/// kind reads it through `presented`).
pub(crate) fn sync_sidebar_browser(app: &app::App, track: usize) {
    present_sidebar_from(app, sidebar_inputs(app, track));
}

fn present_sidebar_from(app: &app::App, inputs: SidebarInputs) {
    let track = inputs.track;
    LAST_SIDEBAR_INPUTS.with(|last| *last.borrow_mut() = Some(inputs));
    let started = std::time::Instant::now();
    let sidebar = sidebar_browser(app, track);
    let build_elapsed = started.elapsed();
    crate::presented::present_sidebar(sidebar);
    if crate::profile::pattern_switch_profile_enabled() {
        eprintln!(
            "[pattern-switch-profile][sidebar] track={track} build={:.2}ms present={:.2}ms",
            crate::profile::duration_ms(build_elapsed),
            crate::profile::duration_ms(started.elapsed() - build_elapsed),
        );
    }
}

/// [`sync_sidebar_browser`], skipped while the sidebar's inputs match the
/// ones it was last synced from (by any caller). A song-row change moves
/// these only when the row swaps the track's sound; rebuilding regardless
/// re-resolves the preset banks on every row (~30-60ms on the UI thread,
/// a visible hitch in the arrangement scroll). Preset saves change the lists
/// without changing the inputs, so they call the unconditional sync.
pub(crate) fn sync_sidebar_browser_if_inputs_changed(app: &app::App, track: usize) {
    let inputs = sidebar_inputs(app, track);
    if LAST_SIDEBAR_INPUTS.with(|last| last.borrow().as_ref() == Some(&inputs)) {
        return;
    }
    present_sidebar_from(app, inputs);
}

thread_local! {
    /// The inputs the presented sidebar was last built from.
    static LAST_SIDEBAR_INPUTS: std::cell::RefCell<Option<SidebarInputs>> =
        const { std::cell::RefCell::new(None) };
}

/// Everything [`sidebar_browser`] reads except the preset banks themselves.
#[derive(PartialEq)]
struct SidebarInputs {
    track: usize,
    instrument_type: Option<sequencer::sequencer::InstrumentType>,
    instrument: Option<String>,
    engine_id: Option<usize>,
    track_name: Option<String>,
    sample: Option<std::path::PathBuf>,
    preset: Option<String>,
    slots: Vec<(sequencer::sequencer::InstrumentType, String, Option<String>)>,
    engines: Vec<String>,
}

fn sidebar_inputs(app: &app::App, track: usize) -> SidebarInputs {
    let slots = app
        .state
        .pattern
        .rack_tracks
        .lock()
        .unwrap()
        .get(track)
        .and_then(Option::as_ref)
        .map(|rack| {
            rack.slots
                .iter()
                .enumerate()
                .map(|(slot_idx, slot)| {
                    (
                        slot.instrument_type,
                        rack_slot_raw_name(app, slot_idx, slot),
                        slot.track_sound_state.loaded_preset.clone(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    SidebarInputs {
        track,
        instrument_type: app.graph.track_instrument_types.get(track).copied(),
        instrument: current_custom_instrument_name(app, track),
        engine_id: app.graph.track_engine_ids.get(track).copied().flatten(),
        track_name: app.tracks.get(track).cloned(),
        sample: app.sampler_path_for_track(track),
        preset: app
            .state
            .pattern
            .track_sound_state
            .lock()
            .unwrap()
            .get(track)
            .and_then(|meta| meta.loaded_preset.clone()),
        slots,
        engines: project_instrument_engine_names(app),
    }
}

/// What the browser sidebar shows for `track`: its instrument (a sampler's
/// sample), the presets it can load, a drum rack's slots' presets, and the
/// project's instrument engines. The `browser` host kind's source (through
/// `presented`).
fn sidebar_browser(app: &app::App, track: usize) -> crate::presented::Sidebar {
    use crate::presented::{Sidebar, SlotPresets};
    // Each slot independently of the edit cursor: only the explicit
    // delete-target selection opts the browser into slot presets.
    let slots = {
        let racks = app.state.pattern.rack_tracks.lock().unwrap();
        racks
            .get(track)
            .and_then(Option::as_ref)
            .map(|rack| {
                rack.slots
                    .iter()
                    .enumerate()
                    .map(|(slot_idx, slot)| {
                        (
                            slot_idx,
                            slot.instrument_type,
                            rack_slot_raw_name(app, slot_idx, slot),
                            slot.track_sound_state
                                .loaded_preset
                                .clone()
                                .unwrap_or_default(),
                        )
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let slots = slots
        .into_iter()
        .map(|(slot, kind, name, preset)| {
            let (mut presets, user_presets) = if kind
                == sequencer::sequencer::InstrumentType::Custom
            {
                (
                    sequencer::lisp_host::load_instrument_preset_names(&name).unwrap_or_default(),
                    sequencer::lisp_host::load_user_instrument_preset_names(&name)
                        .unwrap_or_default(),
                )
            } else {
                (Vec::new(), Vec::new())
            };
            presets.sort();
            SlotPresets {
                track,
                slot,
                instrument_label: instrument_display_name(&name),
                instrument: name,
                presets,
                user_presets,
                preset,
            }
        })
        .collect();
    let engines = project_instrument_engine_names(app);
    let instrument_type = app.graph.track_instrument_types.get(track);
    if instrument_type == Some(&sequencer::sequencer::InstrumentType::Sampler) {
        let sample = app
            .sampler_path_for_track(track)
            .map(|path| path.to_string_lossy().to_string())
            .unwrap_or_default();
        return Sidebar {
            track,
            sample,
            engines,
            slots,
            ..Sidebar::default()
        };
    }
    let instrument = if instrument_type == Some(&sequencer::sequencer::InstrumentType::Rack) {
        app.tracks.get(track).cloned().unwrap_or_default()
    } else {
        current_custom_instrument_name(app, track).unwrap_or_default()
    };
    let preset = app
        .state
        .pattern
        .track_sound_state
        .lock()
        .unwrap()
        .get(track)
        .and_then(|meta| meta.loaded_preset.clone())
        .unwrap_or_default();
    Sidebar {
        track,
        instrument_kind: if instrument_type == Some(&sequencer::sequencer::InstrumentType::Empty) {
            "empty"
        } else {
            "instrument"
        },
        instrument_label: instrument_display_name(&instrument),
        instrument,
        preset,
        presets: visible_preset_items_for_track(app, track),
        user_presets: visible_user_preset_items_for_track(app, track),
        sample: String::new(),
        engines,
        slots,
    }
}

pub(crate) fn load_instrument_preset_into_track(
    app: &mut app::App,
    track: usize,
    preset_name: &str,
) -> Result<(), String> {
    load_instrument_preset_into_track_as(app, track, preset_name, true)
}

/// `record` false writes the preset without an undo entry: a live preview
/// bracketed by `app.preset_preview`'s checkpoint.
pub(crate) fn load_instrument_preset_into_track_as(
    app: &mut app::App,
    track: usize,
    preset_name: &str,
    record: bool,
) -> Result<(), String> {
    let instrument_name = current_custom_instrument_name(app, track)
        .ok_or_else(|| "Current track is not a custom instrument".to_string())?;
    let presets = sequencer::lisp_host::load_instrument_presets_shared(&instrument_name)
        .map_err(|e| e.to_string())?;
    let preset = presets
        .iter()
        .find(|preset| preset.name == preset_name)
        .cloned()
        .ok_or_else(|| format!("Preset '{preset_name}' not found"))?;
    let desc = app
        .graph
        .instrument_descriptors
        .get(track)
        .cloned()
        .ok_or_else(|| "Instrument descriptor unavailable".to_string())?;

    let engine_id = app.graph.track_engine_ids.get(track).and_then(|id| *id);
    let preset_label = preset.name.clone();
    let mutate = move |app: &mut app::App| {
        let slot = &app.state.pattern.instrument_slots[track];
        for (param_idx, param) in desc.params.iter().enumerate() {
            let value = preset
                .params
                .get(&param.name)
                .copied()
                .unwrap_or(param.default);
            let clamped = param.clamp(value);
            slot.defaults.set(param_idx, clamped);
            app.send_instrument_param(track, param_idx, clamped);
        }
        sequencer::effects::restore_key_locks_by_param_name(
            slot,
            &desc,
            &preset.key_locks,
        );
        app.state.pattern.instrument_base_note_offsets[track]
            .store(preset.base_note_offset.to_bits(), Ordering::Relaxed);
        app.state.schedule_mod_resync();
        if let Some(meta) = app
            .state
            .pattern
            .track_sound_state
            .lock()
            .unwrap()
            .get_mut(track)
        {
            meta.engine_id = engine_id;
            meta.loaded_preset = Some(preset.name.clone());
            meta.dirty = false;
        }
        Ok(())
    };
    if record {
        sequencer::app::edit::apply_recorded_instrument_values_mutation(
            app,
            track,
            format!("Load preset '{preset_label}'"),
            mutate,
        )
        .map(|_| ())
    } else {
        sequencer::app::edit::apply_unrecorded_instrument_values_mutation(app, track, None, mutate)
    }
    .map_err(|error| format!("{error:?}"))
}

/// True when `track` already runs saved instrument `instrument_name`, so a
/// dropped preset of that instrument only switches the preset.
pub(crate) fn track_runs_instrument(app: &app::App, track: usize, instrument_name: &str) -> bool {
    app.graph.track_instrument_types.get(track)
        == Some(&sequencer::sequencer::InstrumentType::Custom)
        && current_custom_instrument_name(app, track).as_deref() == Some(instrument_name)
}

/// True when a rack slot already runs saved instrument `instrument_name`, so a
/// preset of that instrument can load in place instead of replacing the layer.
pub(crate) fn rack_slot_runs_instrument(
    app: &app::App,
    track: usize,
    slot_idx: usize,
    instrument_name: &str,
) -> bool {
    app.rack_slot_effect_snapshot(track, slot_idx).is_ok_and(|slot| {
        slot.instrument_type == sequencer::sequencer::InstrumentType::Custom
            && rack_slot_raw_name(app, slot_idx, &slot) == instrument_name
    })
}

pub(crate) fn load_instrument_preset_into_rack_slot(
    app: &mut app::App,
    track: usize,
    slot_idx: usize,
    instrument_name: &str,
    preset_name: &str,
) -> Result<(), String> {
    load_instrument_preset_into_rack_slot_as(app, track, slot_idx, instrument_name, preset_name, true)
}

pub(crate) fn load_instrument_preset_into_rack_slot_as(
    app: &mut app::App,
    track: usize,
    slot_idx: usize,
    instrument_name: &str,
    preset_name: &str,
    record: bool,
) -> Result<(), String> {
    let slot = app.rack_slot_effect_snapshot(track, slot_idx)?;
    if slot.instrument_type != sequencer::sequencer::InstrumentType::Custom
        || rack_slot_raw_name(app, slot_idx, &slot) != instrument_name
    {
        return Err("Rack slot instrument changed; select its preset again".to_string());
    }
    let desc = app.rack_slot_instrument_descriptor(&slot)
        .ok_or_else(|| "Rack instrument descriptor unavailable".to_string())?;
    let presets = sequencer::lisp_host::load_instrument_presets_shared(instrument_name)
        .map_err(|error| error.to_string())?;
    let preset = presets.iter().find(|preset| preset.name == preset_name)
        .cloned().ok_or_else(|| format!("Preset '{preset_name}' not found"))?;
    // Reuse the ordinary preset key-lock validation and stable parameter IDs.
    let key_lock_state = sequencer::effects::EffectSlotState::new(&desc, 0);
    slot.instrument_slot.restore(&key_lock_state);
    sequencer::effects::restore_key_locks_by_param_name(&key_lock_state, &desc, &preset.key_locks);
    let key_locks = sequencer::effects::EffectSlotSnapshot::capture(&key_lock_state);
    let defaults: Vec<f32> = desc.params.iter().map(|param| {
        param.clamp(preset.params.get(&param.name).copied().unwrap_or(param.default))
    }).collect();
    let label = format!("Load preset '{}'", preset.name);
    let mutate = move |app: &mut app::App| {
        if !app.state.update_live_rack_slot(track, slot_idx, |slot| {
            slot.instrument_slot.defaults = defaults.clone();
            slot.instrument_slot.key_locks = key_locks.key_locks.clone();
            slot.instrument_slot.key_lock_param_ids = key_locks.key_lock_param_ids.clone();
            slot.instrument_base_note_offset = preset.base_note_offset;
            slot.track_sound_state.loaded_preset = Some(preset.name.clone());
            slot.track_sound_state.dirty = false;
        }) {
            return Err("Rack slot no longer exists".to_string());
        }
        for (param_idx, value) in defaults.iter().copied().enumerate() {
            app.send_rack_slot_instrument_param(track, slot_idx, param_idx, value);
        }
        app.state.schedule_mod_resync();
        Ok(())
    };
    if record {
        sequencer::app::edit::apply_recorded_rack_instrument_values_mutation(app, track, slot_idx, label, mutate)
            .map(|_| ())
    } else {
        sequencer::app::edit::apply_unrecorded_instrument_values_mutation(app, track, Some(slot_idx), mutate)
    }
    .map_err(|error| format!("{error:?}"))
}

/// Convert a preset's parameter values into the user/display domain that
/// `ProjectRackPad.values` stores. Every sound parameter in `desc` gets either
/// its preset value or its default so the variant pad is self-contained and
/// never bleeds the plain pad's tweaks; the device's `enabled` bypass stays
/// owned by the track.
fn preset_pad_variant_values(
    desc: &sequencer::effects::EffectDescriptor,
    preset: &sequencer::lisp_host::InstrumentPreset,
) -> std::collections::BTreeMap<String, f32> {
    let enabled_idx = desc.enabled_param_idx();
    let mut values = std::collections::BTreeMap::new();
    for (idx, param) in desc.params.iter().enumerate() {
        if Some(idx) == enabled_idx {
            continue;
        }
        let raw = preset
            .params
            .get(&param.name)
            .copied()
            .filter(|value| value.is_finite())
            .unwrap_or(param.default);
        let stored = param.clamp(raw);
        let user = param.stored_to_user(stored);
        if user.is_finite() {
            values.insert(param.name.clone(), user);
        }
    }
    values
}

pub(crate) fn load_instrument_preset_into_pad_variant(
    app: &mut app::App,
    track: usize,
    group_id: u64,
    pad_note: i32,
    preset_name: &str,
) -> Result<(), String> {
    load_instrument_preset_into_pad_variant_as(app, track, group_id, pad_note, preset_name, true)
}

/// Pad-lock `preset_name` of `track`'s custom instrument onto the drum-rack
/// variant pad `(group_id, pad_note)`. `record` false writes without an undo
/// entry (a live preview bracketed by `app.preset_preview`).
pub(crate) fn load_instrument_preset_into_pad_variant_as(
    app: &mut app::App,
    track: usize,
    group_id: u64,
    pad_note: i32,
    preset_name: &str,
    record: bool,
) -> Result<(), String> {
    let instrument_name = current_custom_instrument_name(app, track)
        .ok_or_else(|| "Current track is not a custom instrument".to_string())?;
    let presets = sequencer::lisp_host::load_instrument_presets_shared(&instrument_name)
        .map_err(|e| e.to_string())?;
    let preset = presets
        .iter()
        .find(|preset| preset.name == preset_name)
        .cloned()
        .ok_or_else(|| format!("Preset '{preset_name}' not found"))?;
    let desc = app
        .graph
        .instrument_descriptors
        .get(track)
        .cloned()
        .ok_or_else(|| "Instrument descriptor unavailable".to_string())?;
    let values = preset_pad_variant_values(&desc, &preset);
    app.apply_rack_pad_variant_preset_values(
        group_id,
        track,
        pad_note,
        &preset.name,
        values,
        true,
        record,
    )
    .map(|_| ())
    .map_err(|error| format!("{error:?}"))
}

pub(crate) fn load_rack_slot_preset_into_pad_variant(
    app: &mut app::App,
    track: usize,
    slot_idx: usize,
    instrument_name: &str,
    group_id: u64,
    pad_note: i32,
    preset_name: &str,
) -> Result<(), String> {
    load_rack_slot_preset_into_pad_variant_as(
        app,
        track,
        slot_idx,
        instrument_name,
        group_id,
        pad_note,
        preset_name,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn load_rack_slot_preset_into_pad_variant_as(
    app: &mut app::App,
    track: usize,
    slot_idx: usize,
    instrument_name: &str,
    group_id: u64,
    pad_note: i32,
    preset_name: &str,
    record: bool,
) -> Result<(), String> {
    let slot = app.rack_slot_effect_snapshot(track, slot_idx)?;
    if slot.instrument_type != sequencer::sequencer::InstrumentType::Custom
        || rack_slot_raw_name(app, slot_idx, &slot) != instrument_name
    {
        return Err("Rack slot instrument changed; select its preset again".to_string());
    }
    let desc = app
        .rack_slot_instrument_descriptor(&slot)
        .ok_or_else(|| "Rack instrument descriptor unavailable".to_string())?;
    let presets = sequencer::lisp_host::load_instrument_presets_shared(instrument_name)
        .map_err(|error| error.to_string())?;
    let preset = presets
        .iter()
        .find(|preset| preset.name == preset_name)
        .cloned()
        .ok_or_else(|| format!("Preset '{preset_name}' not found"))?;
    let values = preset_pad_variant_values(&desc, &preset);
    app.apply_rack_pad_variant_preset_values(
        group_id,
        track,
        pad_note,
        &preset.name,
        values,
        false,
        record,
    )
    .map(|_| ())
    .map_err(|error| format!("{error:?}"))
}

/// Optional drum-rack variant pad target (`:pad-group-id` + `:pad-note`)
/// attached when a preset is loaded or previewed while a variant pad is
/// focused in the instrument's `pads` tab.
pub(crate) fn extract_pad_variant_target_from_payload(payload: &Value) -> Option<(u64, i32)> {
    let Value::Map(map) = payload else {
        return None;
    };
    let group_id = match &*map.get("pad-group-id")?.borrow() {
        Value::Number(n) if n.is_finite() && *n >= 0.0 => *n as u64,
        _ => return None,
    };
    let pad_note = match &*map.get("pad-note")?.borrow() {
        Value::Number(n) if n.is_finite() => n.round() as i32,
        _ => return None,
    };
    Some((group_id, pad_note))
}

/// Extract the :path string from a host-command payload dict.
pub(crate) fn extract_path_from_payload(payload: &Value) -> Option<String> {
    extract_string_from_payload(payload, "path")
}

pub(crate) fn extract_string_from_payload(payload: &Value, key: &str) -> Option<String> {
    if let Value::Map(map) = payload {
        if let Some(cell) = map.get(key) {
            if let Value::String(s) | Value::Keyword(s) | Value::Symbol(s) = &*cell.borrow() {
                return Some(s.clone());
            }
        }
    }
    None
}

pub(crate) fn extract_usize_from_payload(payload: &Value, key: &str) -> Option<usize> {
    if let Value::Map(map) = payload {
        if let Some(cell) = map.get(key) {
            if let Value::Number(n) = &*cell.borrow() {
                return (*n >= 0.0).then_some(*n as usize);
            }
        }
    }
    None
}

pub(crate) fn extract_i32_from_payload(payload: &Value, key: &str) -> Option<i32> {
    if let Value::Map(map) = payload {
        if let Some(cell) = map.get(key) {
            if let Value::Number(n) = &*cell.borrow() {
                return Some(*n as i32);
            }
        }
    }
    None
}

pub(crate) fn extract_f32_from_payload(payload: &Value, key: &str) -> Option<f32> {
    if let Value::Map(map) = payload {
        if let Some(cell) = map.get(key) {
            if let Value::Number(n) = &*cell.borrow() {
                return Some(*n as f32);
            }
        }
    }
    None
}

pub(crate) fn extract_bool_from_payload(payload: &Value, key: &str) -> bool {
    if let Value::Map(map) = payload {
        if let Some(cell) = map.get(key) {
            return matches!(&*cell.borrow(), Value::Bool(true));
        }
    }
    false
}

/// A payload list of scene indices (the "Export as kit…" checklist, §7.2):
/// non-negative integers, in the order given, deduplicated.
pub(crate) fn extract_usize_list_from_payload(payload: &Value, key: &str) -> Vec<usize> {
    let Value::Map(map) = payload else { return Vec::new() };
    let Some(cell) = map.get(key) else { return Vec::new() };
    let Value::List(items) = &*cell.borrow() else { return Vec::new() };
    let mut out: Vec<usize> = Vec::new();
    for item in items {
        if let Value::Number(value) = &*item.borrow() {
            if value.is_finite() && *value >= 0.0 {
                let value = *value as usize;
                if !out.contains(&value) {
                    out.push(value);
                }
            }
        }
    }
    out
}

/// A drum rack track's selected slot and that slot's voice count; `None`
/// for any other track (`selection.rack-slot`).
pub(crate) fn rack_slot_selection(app: &app::App, track: usize) -> Option<(usize, usize)> {
    if app.graph.track_instrument_types.get(track)
        != Some(&sequencer::sequencer::InstrumentType::Rack)
    {
        return None;
    }
    let rack = app
        .state
        .pattern
        .rack_tracks
        .lock()
        .unwrap()
        .get(track)
        .cloned()
        .flatten()?;
    let selected_slot = app.selected_rack_slot_index_for_rack(track, &rack)?;
    let max_polyphony = rack.slots.get(selected_slot)?.max_polyphony;
    Some((selected_slot, max_polyphony))
}

/// Whether the track's instrument honours voice priority and mono trigger
/// (`track.supports-mono-trigger`): rack
/// slots read the parent track's.
pub(crate) fn track_supports_mono_trigger(app: &app::App, track: usize) -> bool {
    matches!(
        app.graph.track_instrument_types.get(track),
        Some(sequencer::sequencer::InstrumentType::Custom)
            | Some(sequencer::sequencer::InstrumentType::Rack)
    )
}

#[cfg(test)]
mod sound_icon_tests {
    use super::sound_preset_icon;
    use sequencer::project::ProjectSoundPreset;

    fn preset_with_slots(slots: &str) -> ProjectSoundPreset {
        let json = format!(
            r#"{{
                "version": 1,
                "metadata": {{ "name": "Fixture" }},
                "track": {{ "id": 1, "kind": "rack", "routing": "broadcast", "slots": [{slots}] }},
                "rack": {{ "routing": "broadcast", "slots": [] }}
            }}"#
        );
        serde_json::from_str(&json).expect("fixture Sound should parse")
    }

    #[test]
    fn single_slot_sounds_take_the_wrapped_instrument_icon() {
        let custom = preset_with_slots(r#"{"instrument_type":"custom","instrument_name":"pluck"}"#);
        assert_eq!(sound_preset_icon(&custom), "piano");
        let sampler = preset_with_slots(r#"{"instrument_type":"sampler","sample_path":"a.wav"}"#);
        assert_eq!(sound_preset_icon(&sampler), "waveform");
    }

    #[test]
    fn multi_slot_sounds_take_the_rack_icon() {
        let rack = preset_with_slots(
            r#"{"instrument_type":"custom","instrument_name":"a"},{"instrument_type":"custom","instrument_name":"b"}"#,
        );
        assert_eq!(sound_preset_icon(&rack), "sampler");
    }
}

#[cfg(test)]
mod views_state_tests {
    /// `ProjectFile::views` is `eseq.views/saved-state` printed, and comes
    /// back to `restore-state` as a quoted literal: what is printed has to
    /// read back as the same value (strings quoted, keywords kept, empty
    /// lists still lists or nil).
    #[test]
    fn a_printed_views_state_reads_back_quoted() {
        let mut runtime = eseqlisp::runtime::Runtime::new();
        let state = runtime
            .eval_str(
                r#"(list 1
                     (list (list "view-1" "View 1" (list :rows 0.7 "*jaki 1*" 0.3 "*mixer*")))
                     (list)
                     (list (list "view-1" "Mix desk"))
                     (list "view-1")
                     (list)
                     1)"#,
            )
            .expect("build state")
            .expect("a value");
        let printed = eseqlisp::vm::format_lisp_value(&state);
        let back = runtime
            .eval_str(&format!("'{printed}"))
            .expect("the printed state reads back")
            .expect("a value");
        assert_eq!(eseqlisp::vm::format_lisp_value(&back), printed);
        let check = |runtime: &mut eseqlisp::runtime::Runtime, source: String| {
            let value = runtime.eval_str(&source).expect("eval").expect("a value");
            eseqlisp::vm::format_lisp_value(&value)
        };
        assert_eq!(
            check(&mut runtime, format!("(= (first (nth (first (nth '{printed} 1)) 2)) :rows)")),
            "true",
            "the body's split keyword survives"
        );
        assert_eq!(
            check(&mut runtime, format!("(nth (first (nth '{printed} 3)) 1)")),
            "\"Mix desk\"",
            "strings come back as strings"
        );
    }
}
