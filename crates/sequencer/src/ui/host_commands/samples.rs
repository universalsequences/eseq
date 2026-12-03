use crate::*;

pub(super) const COMMANDS: &[&str] = &[
    "audition-sample",
    "preview-sample",
    "stop-sample-preview",
    "reanalyze-sample",
    "load-sample-into-track",
    "convert-track-to-sampler",
];

#[allow(clippy::too_many_lines)]
pub(super) fn handle(
    name: &str,
    payload: Value,
    mut app: &mut app::App,
    mut editor: &mut Editor,
    ctx: &mut LoopCtx<'_>,
) {
    let lg_raw = ctx.shared.lg_raw;
    let current_track = ctx.shared.current_track.clone();
    match name {
        "audition-sample" => {
            let path_str = extract_path_from_payload(&payload);
            eprintln!(
                "sample-host-command: audition-sample payload={payload:?}; extracted_path={path_str:?}"
            );
            if let Some(path_str) = path_str {
                if app.tracks.is_empty() {
                    editor.handle_host_event(HostEvent::Status(
                        "Add a track before auditioning samples".to_string(),
                    ));
                    return;
                }
                let path = Path::new(&path_str);
                let Some(track) = current_track_for_app(&mut app, &current_track)
                else {
                    editor.handle_host_event(HostEvent::Status(
                        "Add a track before auditioning samples".to_string(),
                    ));
                    return;
                };
                // When the current track is an Instrument Rack whose selected
                // slot is a sampler, auditioning replaces that slot's sample
                // instead of collapsing the rack into a plain sampler track.
                let selected_rack_sampler_slot =
                    if app.graph.track_instrument_types.get(track)
                        == Some(&sequencer::sequencer::InstrumentType::Rack)
                    {
                        crate::state_values::rack_slot_selection(app, track).and_then(
                            |(slot, _)| {
                                app.state
                                    .live_rack_track_snapshot(track)
                                    .and_then(|rack| rack.slots.get(slot).map(|s| s.instrument_type))
                                    .filter(|kind| {
                                        *kind == sequencer::sequencer::InstrumentType::Sampler
                                    })
                                    .map(|_| slot)
                            },
                        )
                    } else {
                        None
                    };
                if let Some(slot) = selected_rack_sampler_slot {
                    match app.swap_rack_slot_to_sample(track, slot, path, app::SwapScope::Bank(None))
                    {
                        Ok(_) => {
                            register_waveform_sample(path);
                            reset_sampler_waveform_view(&mut editor);
                            sync_after_instrument_track_apply(
                                &mut app,
                                &mut editor,
                                ctx.shared,
                                track,
                                &mut *ctx.track_names,
                            );
                            ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
                            let name = sequencer::sample_db::display_title_for_sample_path(path)
                                .unwrap_or_else(|| app.rack_slot_display_name(track, slot));
                            editor.handle_host_event(HostEvent::Status(format!("Audition: {name}")));
                        }
                        Err(e) => {
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Error loading sample: {e}"
                            )));
                        }
                    }
                    return;
                }
                match load_or_convert_sampler_track(
                    &mut app,
                    &mut editor,
                    ctx.shared,
                    &mut *ctx.track_names,
                    track,
                    Some(path),
                    false,
                ) {
                    Ok(result) => {
                        let status = result.reset_summary.map_or_else(
                            || format!("Audition: {}", result.name),
                            |summary| {
                                host_commands::instrument_swap_status(
                                    "sampler", summary,
                                )
                            },
                        );
                        editor.handle_host_event(HostEvent::Status(status));
                    }
                    Err(e) => {
                        editor.handle_host_event(HostEvent::Status(format!(
                            "Error loading sample: {e}"
                        )));
                    }
                }
            }
        }
        // Browser preview: play the file straight off the audio callback's
        // preview mixer (no track, no graph, not captured into exports).
        "preview-sample" => {
            let Some(path_str) = extract_path_from_payload(&payload) else {
                editor.handle_host_event(HostEvent::Status(
                    "Choose a sample file to preview".to_string(),
                ));
                return;
            };
            let path = sequencer::app_paths::resolve_sample_ref(Path::new(&path_str));
            match eseqlisp::audio::sample::load_wav_file(&path) {
                Ok(decoded) => {
                    let channels = decoded.channels.max(1) as usize;
                    let mut stereo = Vec::with_capacity(decoded.frames * 2);
                    for frame in 0..decoded.frames {
                        let base = frame * channels;
                        let l = decoded.samples.get(base).copied().unwrap_or(0.0);
                        let r = if channels > 1 {
                            decoded.samples.get(base + 1).copied().unwrap_or(l)
                        } else {
                            l
                        };
                        stereo.push(l);
                        stereo.push(r);
                    }
                    sequencer::audio::preview::play(
                        std::sync::Arc::new(stereo),
                        decoded.sample_rate,
                    );
                    // `browser.preview-playing` / `preview-position` read
                    // the player itself (live host kind fields).
                    editor.mark_needs_redraw();
                    let name = path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(&path_str);
                    editor.handle_host_event(HostEvent::Status(format!("Preview: {name}")));
                }
                Err(e) => {
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Error previewing sample: {e}"
                    )));
                }
            }
        }
        "stop-sample-preview" => {
            sequencer::audio::preview::stop();
            editor.mark_needs_redraw();
        }
        "reanalyze-sample" => {
            let Some(track) = current_track_for_app(&mut app, &current_track) else {
                editor.handle_host_event(HostEvent::Status(
                    "No sample loaded on this track".to_string(),
                ));
                return;
            };
            let Some(path) = app
                .sampler_paths
                .get(track)
                .and_then(|path| path.as_ref())
                .cloned()
            else {
                editor.handle_host_event(HostEvent::Status(
                    "No sample loaded on this track".to_string(),
                ));
                return;
            };
            match sequencer::instruments::sampler::load_wav_buffer(lg_raw, &path) {
                Ok(loaded) => {
                    app.submit_sample_analysis(&loaded);
                    let new_buffer_id = loaded.buffer_id;
                    let sample_rate = loaded.sample_rate;
                    app.graph_controller().send_sample_to_all_voices(
                        track,
                        new_buffer_id,
                        sample_rate,
                    );
                    app.graph.track_buffer_ids[track] = new_buffer_id;
                    app.graph.track_sample_rates[track] = sample_rate;
                    let sample_name = app.tracks[track].clone();
                    app.register_loaded_sample_path(
                        &sample_name,
                        new_buffer_id,
                        path.clone(),
                    );
                    app.publish_sampler_analysis_runtime(track);
                    let rt = editor.runtime_mut();
                    rt.run_reactive_cycle();
                    editor.refresh_runtime_side_effects();
                    editor.handle_host_event(HostEvent::Status(
                        "Re-analyzing sample".to_string(),
                    ));
                }
                Err(error) => {
                    editor.handle_host_event(HostEvent::Status(format!(
                        "Error re-analyzing sample: {error}"
                    )));
                }
            }
        }
        "load-sample-into-track" | "convert-track-to-sampler" => {
            let path_str = extract_path_from_payload(&payload);
            let track = extract_usize_from_payload(&payload, "track");
            let preserve_browser_context =
                extract_bool_from_payload(&payload, "preserve-browser-context");
            let preserve_track_selection =
                extract_bool_from_payload(&payload, "preserve-track-selection");
            eprintln!(
                "sample-host-command: load-sample-into-track payload={payload:?}; extracted_path={path_str:?}; extracted_track={track:?}; preserve_browser_context={preserve_browser_context}"
            );
            match (track, path_str) {
                (Some(track), Some(path_str)) => {
                    if preserve_browser_context {
                        preserve_sample_browser_context_for_loaded_sample(
                            &mut editor,
                            &path_str,
                        );
                    }
                    let path = Path::new(&path_str);
                    // A sample onto a synth track another bank plays: the
                    // track becomes an Instrument Rack and the sampler plays
                    // in the viewed bank only (docs/rig-spec.md §4). A sample
                    // onto a sampler track is content, loaded as before.
                    let bank = super::scene_banks::scene_bank_id(&payload);
                    match app.swap_track_to_sample_for_bank(track, path, bank) {
                        Ok(None) => {}
                        Ok(Some(outcome)) => {
                            sync_after_instrument_track_apply_with_selection(
                                &mut app,
                                &mut editor,
                                ctx.shared,
                                track,
                                &mut *ctx.track_names,
                                preserve_track_selection,
                            );
                            ctx.shared.fx_epoch.fetch_add(1, Ordering::Relaxed);
                            editor.handle_host_event(HostEvent::Status(
                                "Replaced the instrument for this bank with a sampler".to_string(),
                            ));
                            super::rack::show_kept_banks_notice(&app, &mut editor, &outcome);
                            return;
                        }
                        Err(error) => {
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Error swapping to a sampler for this bank: {error}"
                            )));
                            return;
                        }
                    }
                    match load_or_convert_sampler_track(
                        &mut app,
                        &mut editor,
                        ctx.shared,
                        &mut *ctx.track_names,
                        track,
                        Some(path),
                        preserve_track_selection,
                    ) {
                        Ok(result) => {
                            let status = result.reset_summary.map_or_else(
                                || {
                                    format!(
                                        "Loaded sample on track {}: {}",
                                        app.track_number(track),
                                        result.name
                                    )
                                },
                                |summary| {
                                    format!(
                                        "{}; loaded {}",
                                        host_commands::instrument_swap_status(
                                            "sampler", summary,
                                        ),
                                        result.name
                                    )
                                },
                            );
                            editor.handle_host_event(HostEvent::Status(status));
                        }
                        Err(e) => {
                            if preserve_browser_context {
                                preserve_sample_browser_context_for_loaded_sample(
                                    &mut editor,
                                    "",
                                );
                            }
                            editor.handle_host_event(HostEvent::Status(format!(
                                "Error loading sample: {e}"
                            )));
                        }
                    }
                }
                _ => {
                    editor.handle_host_event(HostEvent::Status(
                        "Sample drop is missing a track or path".to_string(),
                    ));
                }
            }
        }
        _ => {}
    }
}
