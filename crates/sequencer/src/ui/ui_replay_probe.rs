//! Deterministic saved-project UI replay. Uses the real sync/frame/Metal
//! paths with synthetic playheads and process histories. The existing headless
//! audio pump services graph commands; this is not an audio deadline test or
//! a measurement of OS input/display latency. Never writes the saved project.
use crate::*;

pub(super) fn run(editor: &mut Editor, app: &mut app::App, shared: &SharedHandles) {
    let out = std::path::PathBuf::from(std::env::var("ESEQ_UI_REPLAY_OUT")
        .expect("set ESEQ_UI_REPLAY_OUT to the report JSON path"));
    if let Some(parent) = out.parent() { std::fs::create_dir_all(parent).unwrap(); }
    // The fixture loaded its project after creating SharedHandles. Mirror the
    // live project-load publication before the first tick can pull stale buses
    // back into App and discard the project's group buses.
    *shared.bus_state.lock().unwrap() = app.buses.clone();
    *shared.track_groups.lock().unwrap() = app.groups.clone();
    let extra_tracks: usize = std::env::var("ESEQ_UI_REPLAY_EMPTY_TRACKS")
        .ok().map(|value| value.parse().expect("empty track count")).unwrap_or(0);
    for _ in 0..extra_tracks {
        app.graph_controller().add_blank_sampler_track().expect("add empty sampler");
    }
    // `ESEQ_UI_REPLAY_SIZE=3024x1898@2` replays at a real window's physical
    // size and backing scale, which is what GPU time depends on.
    let (width, height, scale) = std::env::var("ESEQ_UI_REPLAY_SIZE").ok().map(|size| {
        let (pixels, scale) = size.split_once('@').unwrap_or((&size, "1"));
        let (width, height) = pixels.split_once('x').expect("ESEQ_UI_REPLAY_SIZE is WIDTHxHEIGHT[@SCALE]");
        (width.parse::<u32>().expect("replay width"), height.parse::<u32>().expect("replay height"),
            scale.parse::<f64>().expect("replay scale"))
    }).unwrap_or((2000, 1200, 1.0));
    let mut backend = create_offscreen_capture_backend(editor, width, height, scale).unwrap();
    let (cell_w, cell_h) = backend.cell_dimensions();
    let (cols, rows) = ((width as f32 / cell_w) as usize, (height as f32 / cell_h) as usize);
    let target = backend.create_tiled_capture_target(width, height).unwrap_or_else(|_| panic!("create replay target"));
    editor.set_layout_viewport(cols as u16, rows as u16);
    editor.update_tile_rects(cols as u16, rows as u16);
    shared.current_track.store(0, Ordering::Relaxed);
    let mode = std::env::var("ESEQ_UI_REPLAY_MODE").unwrap_or_default();
    let solo_replay = mode == "solo";
    let gesture_replay = mode == "select" || mode == "play";
    assert!(mode.is_empty() || solo_replay || gesture_replay, "unknown ESEQ_UI_REPLAY_MODE {mode:?}");
    if solo_replay || gesture_replay {
        shared.state.stop_playback();
    } else {
        shared.state.start_playback();
    }
    let mut sessions = EditSessionState::default();
    let mut frame = FrameDiffState::default();
    let mut gesture = GestureState::default();
    let mut track_names = app.tracks.clone();
    let mut stats = UiLoopStats::new();
    let mut meters = MeterCache {
        cached_peak_l_level: 0.0,
        cached_peak_r_level: 0.0,
        cached_track_peak_levels: vec![[0.0; 2]; app.tracks.len()],
        cached_bus_peak_levels: vec![[0.0; 2]; app.buses.len()],
        cached_modulator_phases: Vec::new(),
        cached_modulator_levels: Vec::new(),
        cached_mod_port_levels: Default::default(),
        cached_mod_display_values: Default::default(),
        watched_display_modulators: Default::default(),
        mod_display_poll_fx_epoch: usize::MAX,
        mod_display_poll_track: None,
        cached_cpu_load_bits: 0,
        last_meter_poll_at: Instant::now(),
        last_cpu_ui_poll_at: Instant::now(),
        last_voice_count_log_at: Instant::now(),
    };

    if gesture_replay {
        let mut ctx = LoopCtx {
            sessions: &mut sessions, meters: &mut meters, frame: &mut frame,
            gesture: &mut gesture, track_names: &mut track_names, shared,
        };
        return run_gestures(editor, app, &mut ctx, &mut stats, &mode, &out, |editor| {
            let tiled = eseqlisp::frame::build_tiled_render_frame_borderless(editor, cols, rows);
            backend.render_tiled_capture(&tiled, &target).unwrap_or_else(|_| panic!("render gesture frame"));
        });
    }
    let mut reports = Vec::new();
    let verify_target = std::env::var_os("ESEQ_UI_REPLAY_VERIFY").map(|_|
        backend.create_tiled_capture_target(width, height).unwrap_or_else(|_| panic!("create verify target")));
    let (mut verify_frames, mut verify_partial, mut verify_failures) = (0usize, 0usize, Vec::<String>::new());
    if solo_replay {
        let bus_count = app.buses.len();
        // Exercise the real native -> targeted invalidation -> reactive tick ->
        // frame path. Selection is held fixed to isolate mute/solo publication.
        for _ in 0..4 {
            editor.sync_reactive_bindings_for_visible_layouts();
            sync_reactive_tick(app, editor, &mut LoopCtx {
                sessions: &mut sessions, meters: &mut meters, frame: &mut frame,
                gesture: &mut gesture, track_names: &mut track_names, shared,
            }, &mut stats);
            let tiled = eseqlisp::frame::build_tiled_render_frame_borderless(editor, cols, rows);
            backend.render_tiled_capture(&tiled, &target).unwrap_or_else(|_| panic!("render solo warmup"));
        }
        assert_eq!(app.buses.len(), bus_count, "warmup must retain every project bus");
        for (native, count) in [
            ("seq-toggle-track-solo", app.tracks.len()),
            ("seq-toggle-track-mute", app.tracks.len()),
            ("seq-toggle-bus-solo", app.buses.len()),
            ("seq-toggle-bus-mute", app.buses.len()),
        ] {
            for index in 0..count {
                for toggle in 0..2 {
                    let enabled = |app: &app::App| match native {
                        "seq-toggle-track-solo" => app.state.pattern.track_params[index].is_solo(),
                        "seq-toggle-track-mute" => app.state.pattern.track_params[index].is_muted(),
                        "seq-toggle-bus-solo" => app.buses[index].solo,
                        "seq-toggle-bus-mute" => app.buses[index].mute,
                        _ => unreachable!(),
                    };
                    let was_enabled = enabled(app);
                    let before = editor.runtime().ui_work_counters();
                    let started = Instant::now();
                    editor.runtime_mut().eval_str(&format!("({native} {index})")).unwrap();
                    let commands = editor.drain_host_commands();
                    assert!(!commands.is_empty(), "{native} must enqueue its history command");
                    for command in commands {
                        let eseqlisp::HostCommand::Custom { name, payload } = command else {
                            panic!("unexpected solo probe host command");
                        };
                        dispatch_custom_host_command(&name, payload, app, editor, &mut LoopCtx {
                            sessions: &mut sessions, meters: &mut meters, frame: &mut frame,
                            gesture: &mut gesture, track_names: &mut track_names, shared,
                        });
                    }
                    assert_ne!(enabled(app), was_enabled, "{native} {index} must change actual state");
                    sync_reactive_tick(app, editor, &mut LoopCtx {
                        sessions: &mut sessions, meters: &mut meters, frame: &mut frame,
                        gesture: &mut gesture, track_names: &mut track_names, shared,
                    }, &mut stats);
                    let sync_ms = started.elapsed().as_secs_f64() * 1000.0;
                    let build_started = Instant::now();
                    let tiled = eseqlisp::frame::build_tiled_render_frame_borderless(editor, cols, rows);
                    let build_ms = build_started.elapsed().as_secs_f64() * 1000.0;
                    let render = backend.render_tiled_capture(&tiled, &target).unwrap_or_else(|_| panic!("render solo frame"));
                    let after = editor.runtime().ui_work_counters();
                    reports.push(serde_json::json!({"native": native, "index": index, "toggle": toggle,
                        "enabled": enabled(app), "sync_ms": sync_ms, "frame_build_ms": build_ms, "render": render,
                        "full_reruns": after.full_buffer_reruns - before.full_buffer_reruns,
                        "subtree_reruns": after.subtree_reruns - before.subtree_reruns,
                        "relayout_full": after.relayout_full - before.relayout_full,
                        "relayout_subtree": after.relayout_subtree - before.relayout_subtree}));
                    assert_eq!(after, before, "{native} {index} toggle {toggle} rebuilt UI: {:?}",
                        editor.runtime().last_ui_invalidation_trace());
                    if native == "seq-toggle-track-solo" && index == 0 && toggle == 0 {
                        target.save_png(&out.with_extension("png")).unwrap();
                    }
                }
            }
        }
        std::fs::write(&out, serde_json::to_vec_pretty(&serde_json::json!({
            "scope": "saved-project mute/solo native dispatch, reactive sync, frame and Metal capture; fixed selection; no OS input or display scanout",
            "project": std::env::var("ESEQ_UI_REPLAY_PROJECT").unwrap(),
            "tracks": app.tracks.len(), "buses": app.buses.len(), "samples": reports,
        })).unwrap()).unwrap();
        eprintln!("Solo replay report: {}", out.display());
        return;
    }
    // `ESEQ_UI_REPLAY_PHASES=panels,scroll` runs a subset, for a project
    // without the compressor `live-panels` requires.
    let phases = std::env::var("ESEQ_UI_REPLAY_PHASES").unwrap_or("panels,live-panels,scroll,scratch".into());
    for phase in phases.split(',') {
        assert!(matches!(phase, "panels" | "live-panels" | "scroll" | "scratch"), "unknown replay phase {phase}");
        if phase == "scratch" {
            let buffer = editor.buffers.iter().find(|buffer| buffer.name == "*scratch*").expect("scratch").id;
            editor.set_active_buffer(buffer);
            editor.runtime_mut().eval_str("(delete-other-windows)").unwrap();
            editor.refresh_runtime_side_effects();
        } else {
            assert!(editor.switch_active_tile_to_buffer_named(if phase == "scroll" { "*sequencer*" } else { "*fx*" }));
        }
        editor.mark_needs_redraw();
        let compressor_keys = editor.visible_widget_layouts().iter().flat_map(|layout|
            eseqlisp::widget_render::compressor_display::collect_compressor_meter_requests(layout)
                .into_iter().map(|request| request.data_key)).collect::<std::collections::HashSet<_>>();
        let spectra = if std::env::var_os("ESEQ_UI_REPLAY_SPECTRA").is_some() {
            editor.visible_widget_layouts().iter().flat_map(|layout|
                eseqlisp::widget_render::spectrogram::collect_spectrogram_requests(layout)).collect::<Vec<_>>()
        } else { Vec::new() };
        if phase == "live-panels" { assert!(!compressor_keys.is_empty(), "fixture needs a visible compressor"); }
        eprintln!("replay {phase}: {} mounted spectra, {} compressors", spectra.len(), compressor_keys.len());
        // `ESEQ_UI_REPLAY_FRAMES` lengthens a phase and `ESEQ_UI_REPLAY_PACE_HZ`
        // paces it like the live loop, so system GPU utilization can be read
        // beside it; unpaced, frames run back to back.
        let frames: u32 = std::env::var("ESEQ_UI_REPLAY_FRAMES").ok()
            .map(|value| value.parse().expect("replay frame count")).unwrap_or(210);
        let pace = std::env::var("ESEQ_UI_REPLAY_PACE_HZ").ok()
            .map(|value| Duration::from_secs_f64(1.0 / value.parse::<f64>().expect("replay pace")));
        let mut next_frame_at = Instant::now();
        for index in 0..frames {
            if let Some(pace) = pace {
                std::thread::sleep(next_frame_at.saturating_duration_since(Instant::now()));
                next_frame_at += pace;
            }
            for track in 0..app.tracks.len() {
                let steps = shared.state.pattern.track_params[track].get_num_steps().max(1);
                shared.state.transport.track_playheads[track].store((index / 6) % steps as u32, Ordering::Relaxed);
            }
            // Histories use real process owners and state-cell names, so the
            // normal projection and authored reactive readers are exercised.
            let published = shared.state.published_process_authoring();
            let mut histories = std::collections::HashMap::new();
            for track in 0..app.tracks.len() {
                if let Some(chain) = shared.state.composed_track_process_chain(track) {
                    for slot in &chain.slots {
                        let id = sequencer::process::track_process_slot_runtime_id(slot, track).0;
                        let name = published.defs.iter().find(|def| def.name == slot.class_name)
                            .and_then(|def| def.state.first()).map(|cell| cell.name.clone()).unwrap_or("value".into());
                        histories.insert(id, std::collections::HashMap::from([(name,
                            (0..64).map(|sample| ((index + sample) as f32 * 0.1).sin()).collect())]));
                    }
                }
            }
            shared.state.publish_process_scope_values(histories);
            // Match the live analyzer's publication boundary without depending
            // on audio clock scheduling. Keys come from the mounted widgets;
            // history length and stride match the real compressor ring.
            if matches!(phase, "live-panels" | "scroll") {
                for key in &compressor_keys {
                    eseqlisp::live_audio::publish_compressor_meter_frame(key.clone(), eseqlisp::live_audio::CompressorMeterFrame {
                        revision: index as u64, gr_db: -3.0, out_db: -12.0, sample_rate: 48_000.0,
                        stride: sequencer::effects::compressor::METER_STRIDE,
                        history: std::sync::Arc::new((0..sequencer::effects::compressor::METER_RING_LEN)
                            .map(|sample| [-12.0 + ((sample + index as usize) as f32 * 0.1).sin() * 6.0, -3.0]).collect()),
                    });
                }
                for request in &spectra {
                    let bins = request.fft_size / 2 + 1;
                    let smoothed: Vec<_> = (0..bins).map(|bin|
                        (0.45 + 0.3 * ((bin + index as usize) as f32 * 0.07).sin()).max(0.0)).collect();
                    eseqlisp::live_audio::publish_spectrogram_frame(&request.data_key, eseqlisp::live_audio::SpectrogramFrame {
                        revision: index as u64, bins: bins as u32, time_slices: request.time_slices as u32,
                        write_head: index % request.time_slices as u32, sample_rate: 48_000.0,
                        waterfall: std::sync::Arc::new(smoothed.repeat(request.time_slices)),
                        smoothed: std::sync::Arc::new(smoothed),
                    });
                }
                if !compressor_keys.is_empty() || !spectra.is_empty() { editor.mark_needs_redraw(); }
            }
            // Exercise playback publishers even when the replay runs faster
            // than their wall-clock cadence. The previous probe left these
            // mostly idle, hiding work paid by actual scratch-only playback.
            meters.last_meter_poll_at = Instant::now() - METER_POLL_INTERVAL;
            shared.state.transport.playhead.store(index, Ordering::Relaxed);
            shared.state.append_track_output_events([sequencer::sequencer::TrackOutputEvent {
                track: 0, sample_time: index as u64 * 512, beat: index as f64 / 6.0,
                transpose: 0.0, velocity: 1.0, ..Default::default()
            }]);
            let started = Instant::now();
            if phase == "scroll" { editor.apply_smooth_widget_scroll(0.0, if index % 60 < 30 { -0.5 } else { 0.5 }); }
            editor.sync_reactive_bindings_for_visible_layouts();
            sync_reactive_tick(app, editor, &mut LoopCtx {
                sessions: &mut sessions, meters: &mut meters, frame: &mut frame,
                gesture: &mut gesture, track_names: &mut track_names, shared,
            }, &mut stats);
            let sync_ms = started.elapsed().as_secs_f64() * 1000.0;
            let redraw = editor.needs_redraw();
            if index >= 30 && phase == "scratch" {
                assert!(!redraw, "hidden playback displays must not request scratch frames");
                assert!(meters.watched_display_modulators.is_empty());
                assert!(frame.watched_sampler_voice_ids.is_empty());
            }
            let mut build_ms = 0.0;
            let mut render = None;
            let mut verify_tiled = None;
            if redraw {
                let build_started = Instant::now();
                let tiled = eseqlisp::frame::build_tiled_render_frame_borderless(editor, cols, rows);
                build_ms = build_started.elapsed().as_secs_f64() * 1000.0;
                render = Some(backend.render_tiled_capture(&tiled, &target).unwrap_or_else(|_| panic!("render replay frame")));
                editor.clear_needs_redraw();
                if verify_target.is_some() { verify_tiled = Some(tiled); }
            }
            // `ESEQ_UI_REPLAY_VERIFY` redraws each frame in full and requires
            // the damage-limited frame to match it pixel for pixel.
            if let (Some(reference), Some(timing), Some(tiled)) = (&verify_target, &render, &verify_tiled) {
                let shown = target.rgba();
                backend.render_tiled_capture_full(tiled, reference).unwrap_or_else(|_| panic!("render reference frame"));
                let full = reference.rgba();
                let differing = shown.chunks_exact(4).zip(full.chunks_exact(4)).filter(|(a, b)| a != b).count();
                if differing > 0 {
                    let stem = out.file_stem().unwrap().to_string_lossy().into_owned();
                    target.save_png(&out.with_file_name(format!("{stem}-{phase}-{index}-damage.png"))).unwrap();
                    reference.save_png(&out.with_file_name(format!("{stem}-{phase}-{index}-full.png"))).unwrap();
                    verify_failures.push(format!("{phase} frame {index}: {differing} pixels differ (partial {}, {} rects)",
                        timing.partial, timing.damage_rects));
                }
                verify_frames += 1;
                verify_partial += timing.partial as usize;
            }
            // `ESEQ_UI_REPLAY_HASH` records every frame's pixels, to compare a
            // run against one made with `ESEQ_UI_DAMAGE=0`.
            let pixel_hash = (std::env::var_os("ESEQ_UI_REPLAY_HASH").is_some()).then(|| {
                use std::hash::{Hash, Hasher};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                target.rgba().hash(&mut hasher);
                format!("{:016x}", hasher.finish())
            });
            if let Some(dir) = std::env::var_os("ESEQ_UI_REPLAY_DUMP_FRAMES") {
                let _ = std::fs::create_dir_all(&dir);
                target.save_png(&std::path::Path::new(&dir).join(format!("{phase}-{index:04}.png"))).unwrap();
            }
            if index >= 30 {
                reports.push(serde_json::json!({"phase": phase, "redraw": redraw, "pixel_hash": pixel_hash,
                    "sync_ms": sync_ms, "frame_build_ms": build_ms, "render": render,
                    "cpu_ms": sync_ms + build_ms + render.map_or(0.0, |render| render.cpu_ms)}));
            }
        }
        target.save_png(&out.with_file_name(format!("{}-{phase}.png", out.file_stem().unwrap().to_string_lossy()))).unwrap();
    }
    // The reopen check needs the scratch phase to have hidden the panels.
    if phases.split(',').any(|phase| phase == "scratch") {
        // Restore the real panel layout and verify the meters sample before
        // their ordinary wall-clock interval elapses: the first tick's sync
        // observes the reopened views' meter fields, the second polls on that
        // rising edge (`poll_observed_meters`, eseq-0l17.79).
        editor.runtime_mut().eval_str("(eseq.seq-layout/apply-fx-layout)").unwrap();
        editor.refresh_runtime_side_effects();
        editor.update_tile_rects(cols as u16, rows as u16);
        editor.sync_reactive_bindings_for_visible_layouts();
        meters.cached_peak_l_level = -1.0;
        meters.cached_track_peak_levels.clear();
        meters.last_meter_poll_at = Instant::now();
        for _ in 0..2 {
            sync_reactive_tick(app, editor, &mut LoopCtx {
                sessions: &mut sessions, meters: &mut meters, frame: &mut frame,
                gesture: &mut gesture, track_names: &mut track_names, shared,
            }, &mut stats);
        }
        assert!(
            meters.cached_peak_l_level >= 0.0,
            "reopened master meter samples on the tick after the sync that observes it"
        );
        assert_eq!(meters.cached_track_peak_levels.len(), app.tracks.len());
        let tiled = eseqlisp::frame::build_tiled_render_frame_borderless(editor, cols, rows);
        backend.render_tiled_capture(&tiled, &target).unwrap_or_else(|_| panic!("render reopened panels"));
        target.save_png(&out.with_file_name(format!("{}-reopened.png", out.file_stem().unwrap().to_string_lossy()))).unwrap();
    }
    if verify_target.is_some() {
        eprintln!("damage verify: {verify_frames} frames compared, {verify_partial} partial, {} mismatched",
            verify_failures.len());
        for failure in verify_failures.iter().take(20) { eprintln!("  {failure}"); }
        assert!(verify_failures.is_empty(), "damage-limited frames must match full redraws");
    }
    let report = serde_json::json!({
        "scope": "saved-project UI replay with synthetic playheads/process histories/compressor rings; no scheduler, OS input or display scanout",
        "project": std::env::var("ESEQ_UI_REPLAY_PROJECT").unwrap(), "tracks": app.tracks.len(),
        "groups_open": app.groups.iter().all(|group| !group.collapsed), "width": width, "height": height,
        "samples": reports,
    });
    std::fs::write(&out, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    eprintln!("UI replay report: {}", out.display());
}

/// `ESEQ_UI_REPLAY_MODE=select` clicks through the tracks, `=play` toggles the
/// transport with every track armed and Record on. Each gesture is timed from
/// its Lisp entry point to the drawn frame: a key pressed meanwhile waits that
/// long. `ESEQ_UI_REPLAY_GESTURES` sets how many. `ESEQLISP_PROFILE_UI=1` prints
/// the sync's phases and the effects it re-ran.
fn run_gestures(
    editor: &mut Editor,
    app: &mut app::App,
    ctx: &mut LoopCtx<'_>,
    stats: &mut UiLoopStats,
    mode: &str,
    out: &std::path::Path,
    mut draw: impl FnMut(&mut Editor),
) {
    let ms = |started: Instant| started.elapsed().as_secs_f64() * 1000.0;
    let mut settle = |frames: usize, app: &mut app::App, editor: &mut Editor, ctx: &mut LoopCtx<'_>| {
        for _ in 0..frames {
            editor.sync_reactive_bindings_for_visible_layouts();
            sync_reactive_tick(app, editor, ctx, stats);
            draw(editor);
        }
    };
    settle(6, app, editor, ctx);
    // Lisp to run first, such as opening the sidebar tab under test.
    if let Ok(setup) = std::env::var("ESEQ_UI_REPLAY_SETUP") {
        editor.runtime_mut().eval_str(&setup).expect("replay setup");
        editor.refresh_runtime_side_effects();
        settle(3, app, editor, ctx);
    }
    let tracks = app.tracks.len();
    if mode == "play" {
        *ctx.shared.record_armed.lock().unwrap() = vec![true; tracks];
        ctx.shared.recording.store(true, Ordering::Relaxed);
    }
    let mut samples = Vec::new();
    let gestures: usize = std::env::var("ESEQ_UI_REPLAY_GESTURES").ok()
        .map(|value| value.parse().expect("gesture count")).unwrap_or(24);
    for index in 0..gestures {
        let (label, script) = if mode == "select" {
            let track = (index + 1) % tracks;
            (format!("track-{track}"),
                format!("(eseq.mixer/select-track (nth (eseq.kinds/tracks) {track}))"))
        } else {
            (if index % 2 == 0 { "play" } else { "stop" }.to_string(), "(seq-toggle-play)".to_string())
        };
        let started = Instant::now();
        editor.runtime_mut().eval_str(&script).unwrap();
        editor.refresh_runtime_side_effects();
        let input_ms = ms(started);
        let commands_started = Instant::now();
        for command in editor.drain_host_commands() {
            let eseqlisp::HostCommand::Custom { name, payload } = command else {
                panic!("unexpected gesture probe host command");
            };
            dispatch_custom_host_command(&name, payload, app, editor, ctx);
        }
        let command_ms = ms(commands_started);
        // The frame showing the gesture, then the ticks settling after it.
        let mut frames = Vec::new();
        for _ in 0..3 {
            let sync_started = Instant::now();
            editor.sync_reactive_bindings_for_visible_layouts();
            sync_reactive_tick(app, editor, ctx, stats);
            let sync_ms = ms(sync_started);
            let draw_started = Instant::now();
            if editor.needs_redraw() {
                draw(editor);
                editor.clear_needs_redraw();
            }
            frames.push((sync_ms, ms(draw_started)));
        }
        let total_ms = input_ms + command_ms + frames[0].0 + frames[0].1;
        eprintln!("[{mode} {index} {label}] total={total_ms:.1} input={input_ms:.1} commands={command_ms:.1} frames={frames:.1?}");
        samples.push(serde_json::json!({"gesture": label, "total_ms": total_ms, "input_ms": input_ms,
            "command_ms": command_ms, "frames": frames}));
    }
    std::fs::write(out, serde_json::to_vec_pretty(&serde_json::json!({
        "scope": "gesture to drawn frame on a saved project; no scheduler, OS input or display scanout",
        "project": std::env::var("ESEQ_UI_REPLAY_PROJECT").unwrap(), "tracks": tracks, "samples": samples,
    })).unwrap()).unwrap();
}
