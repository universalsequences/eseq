//! The saved-project preparation boundary. Construction completes loading,
//! analysis, song preflight and compensation before any output file is created.
use super::*;
use super::worker::{check_cancel_file, ExportOptions};
use crate::app::{import_forms, App, LatencyPlan};
use crate::audio::{engine, offline::OfflineAudioSession};
use crate::lisp_host::{kind_is_registered, kind_may_play, scheduler_scratch_runtime_with_fallbacks};
use crate::paths::user_init_path;
use crate::scheduler::build_scheduler_scratch_runtime;
use crate::sequencer::{AudibleSongRowApplied, SequencerState, SongPlaybackNotice};
use std::{collections::VecDeque, sync::Arc};

#[cfg(test)]
#[path = "park_probe.rs"]
mod park_probe;

/// Graph teardown follows all App/session state, including on preparation errors.
pub(super) struct WorkerEngine(pub engine::HeadlessEngine);
impl Drop for WorkerEngine {
    fn drop(&mut self) { unsafe { self.0.destroy(); } }
}

pub(super) struct PreparedExport {
    app: App,
    engine: WorkerEngine,
    plan: BouncePlan,
    latency: LatencyPlan,
    /// Declared last: the graph nodes hold these pointers' addresses, so they
    /// are dropped after the engine.
    stems: Vec<Stem>,
    capture_tap: Option<Box<super::tap::AudioCaptureBuffer>>,
    /// The dynamics effects whose gain meters are read as the render runs.
    dynamics: Vec<super::dynamics::DynamicsWatch>,
}

/// One track's or bus's post-fader output, measured as the master renders.
struct Stem {
    kind: &'static str,
    index: usize,
    name: String,
    meter: Box<crate::mix_analysis::StemMeter>,
}

/// Tap every track and bus after its fader and delay compensation, where it
/// leaves for the mix.
fn install_stem_taps(app: &App, engine: &engine::HeadlessEngine) -> io::Result<Vec<Stem>> {
    let tracks = app.graph.track_node_ids.iter().enumerate().map(|(index, nodes)| {
        ("track", index, app.tracks.get(index).cloned().unwrap_or_default(), nodes.pdc_id)
    });
    let buses = app.graph.bus_node_ids.iter().enumerate().map(|(index, nodes)| {
        ("bus", index, app.buses.get(index).map(|bus| bus.name.clone()).unwrap_or_default(), nodes.pdc_id)
    });
    let mut stems = Vec::new();
    for (kind, index, name, source) in tracks.chain(buses).collect::<Vec<_>>() {
        let mut meter = crate::mix_analysis::StemMeter::new(engine.sample_rate);
        unsafe {
            crate::mix_analysis::add_stem_tap(engine.lg_ptr.0, &format!("stem_tap_{kind}_{index}"), source, &mut meter)
        }
        .map_err(io::Error::other)?;
        stems.push(Stem { kind, index, name, meter });
    }
    Ok(stems)
}

fn write_stem_analysis(
    path: &std::path::Path,
    sample_rate: u32,
    stems: &mut [Stem],
    dynamics: &[super::dynamics::DynamicsWatch],
) -> io::Result<()> {
    let rows: Vec<serde_json::Value> = stems
        .iter_mut()
        .map(|stem| {
            serde_json::json!({
                "kind": stem.kind,
                "index": stem.index,
                "name": stem.name,
                "report": stem.meter.report(),
            })
        })
        .collect();
    let document = serde_json::json!({
        "sample_rate": sample_rate,
        "stems": rows,
        "dynamics": super::dynamics::rows(dynamics),
    });
    std::fs::write(path, serde_json::to_vec(&document)?)
}

fn unmute_target_in_project(project: &mut crate::project::ProjectFile, target: BounceTarget) {
    match target {
        BounceTarget::Master => {}
        BounceTarget::Track { index, .. } => {
            for bus in &mut project.buses {
                bus.solo = false;
            }
            for pattern in &mut project.patterns {
                for params in &mut pattern.track_params {
                    params.solo = false;
                }
                if let Some(params) = pattern.track_params.get_mut(index) {
                    params.mute = false;
                }
            }
        }
        BounceTarget::Group { bus_id } => {
            for bus in &mut project.buses {
                bus.solo = false;
                if bus.id == bus_id {
                    bus.mute = false;
                }
            }
            for pattern in &mut project.patterns {
                for params in &mut pattern.track_params {
                    params.solo = false;
                }
            }
        }
    }
}

fn install_capture_tap(
    app: &App,
    engine: &engine::HeadlessEngine,
    target: BounceTarget,
) -> io::Result<Option<Box<super::tap::AudioCaptureBuffer>>> {
    let (name, left_node, left_port, right_node, right_port) = match target {
        BounceTarget::Master => return Ok(None),
        BounceTarget::Track { index, pre_fx } => {
            let nodes = app
                .graph
                .track_node_ids
                .get(index)
                .ok_or_else(|| invalid(format!("Bounce target track {index} does not exist")))?;
            if pre_fx {
                (
                    format!("bounce_tap_track_{index}_prefx"),
                    nodes.voice_sum_id,
                    0,
                    nodes.voice_sum_r_id,
                    0,
                )
            } else {
                (format!("bounce_tap_track_{index}"), nodes.pdc_id, 0, nodes.pdc_id, 1)
            }
        }
        BounceTarget::Group { bus_id } => {
            let nodes = app
                .graph
                .bus_node_ids
                .iter()
                .find(|nodes| nodes.id.0 == bus_id)
                .ok_or_else(|| invalid(format!("Bounce target group bus {bus_id} does not exist")))?;
            (format!("bounce_tap_bus_{bus_id}"), nodes.pdc_id, 0, nodes.pdc_id, 1)
        }
    };
    let mut buffer = super::tap::AudioCaptureBuffer::new(engine.block_size);
    unsafe {
        super::tap::add_audio_capture_tap(
            engine.lg_ptr.0,
            &name,
            left_node,
            left_port,
            right_node,
            right_port,
            &mut buffer,
        )
    }
    .map_err(io::Error::other)?;
    Ok(Some(buffer))
}

impl PreparedExport {
    pub(super) fn prepare(
        options: &ExportOptions,
        mut project: crate::project::ProjectFile,
        cancel: &BounceCancellation,
    ) -> io::Result<Self> {
        unmute_target_in_project(&mut project, options.target);
        let name = project.name.clone();
        let owner = WorkerEngine(
            engine::init_headless_engine(options.sample_rate, 2)
                .map_err(|error| io::Error::other(error.to_string()))?,
        );
        let engine = &owner.0;
        let mut app = App::new(
            Arc::clone(&engine.state),
            engine.lg_ptr,
            engine.sample_rate,
            engine.buses.clone(),
            Arc::clone(&engine.master_recorder),
            engine.keyboard_tx.clone(),
        );
        app.sample_analysis = crate::analysis::AnalysisService::synchronous();
        app.queue_bounce_project(&name, project)
            .map_err(io::Error::other)?;
        while app.has_pending_project_load() {
            check_cancel_file(options, cancel)?;
            app.advance_pending_project_load()
                .map_err(io::Error::other)?;
            if !unsafe { crate::audiograph::prepare_graph_for_render(engine.lg_ptr.0) } {
                return Err(io::Error::other("Project graph preparation failed"));
            }
        }
        let mut dynamics = Vec::new();
        let mut needs_graph_prepare = false;
        let stems = if options.analysis_path.is_some() {
            let stems = install_stem_taps(&app, engine)?;
            dynamics = super::dynamics::install(&app, engine.lg_ptr.0);
            needs_graph_prepare = true;
            stems
        } else {
            Vec::new()
        };
        let capture_tap = install_capture_tap(&app, engine, options.target)?;
        if capture_tap.is_some() {
            needs_graph_prepare = true;
        }
        if needs_graph_prepare && !unsafe { crate::audiograph::prepare_graph_for_render(engine.lg_ptr.0) } {
            return Err(io::Error::other("Project graph preparation failed after adding bounce taps"));
        }
        let end_beat = engine
            .state
            .committed_arrangement()
            .ok_or_else(|| invalid("Project has no arrangement"))?
            .end_beat;
        app.sample_analysis.require_complete().map_err(io::Error::other)?;
        app.publish_all_sampler_analysis_runtime();
        publish_instance_sequencers(&app, &engine.state)?;
        // A sequencer may fire slices of any audio track clip
        // (`seq-emit-slice`): their sources and edit renders must be ready
        // before the first block, and nothing here loads them later.
        // The arrangement's combo lane fires them too, with no sequencer.
        let records_slices = engine
            .state
            .with_committed_arrangement(|arrangement| arrangement.is_some_and(|arrangement| !arrangement.combo_lane.is_empty()));
        if records_slices || !engine.state.published_sequencers().is_empty() || !engine.state.scratch_source().trim().is_empty() {
            app.load_audio_clip_sources().map_err(io::Error::other)?;
        }
        // The first block is scheduled before its control pass runs: the
        // voice pool must be published before a slice can claim a voice
        // (docs/voice-pool-spec.md §4).
        app.sync_voice_pool(0);
        // So must the arrangement's combo lane: the scheduler fires what
        // it recorded (docs/combo-recording-spec.md §7).
        app.sync_combo_lane();
        // Each block is scheduled before its controls run, so what a control
        // pass schedules (automation, recorded pushes) must reach the end of
        // the block after it.
        engine.state.set_scheduler_lookahead_samples(2 * engine.block_size as u64);
        app.start_bounce_playback(options.selection.map(|(_, end)| end).unwrap_or(end_beat))
            .map_err(io::Error::other)?;
        let latency = unsafe { app.prepare_bounce_latency() }.map_err(io::Error::other)?;
        let preroll_latency = if matches!(options.target, BounceTarget::Track { pre_fx: true, .. }) {
            0
        } else {
            latency.mix_latency
        };
        let plan = BouncePlan::new(
            engine.sample_rate,
            engine.block_size,
            engine.state.latest_scheduler_snapshot().transport.bpm,
            end_beat,
            options.selection,
            preroll_latency,
            options.tail_seconds,
        )?;
        check_cancel_file(options, cancel)?;
        Ok(Self { app, engine: owner, plan, latency, stems, capture_tap, dynamics })
    }

    pub(super) fn render(
        mut self, options: &ExportOptions, cancel: &BounceCancellation,
        mut progress: impl FnMut(BounceProgress),
    ) -> Result<BounceSummary, ExportError> {
        let app = &mut self.app;
        let engine = &self.engine.0;
        let plan = &self.plan;
        let latency = &self.latency;
        let dynamics = &mut self.dynamics;
        let capture_tap = &mut self.capture_tap;
        let source_end = plan.source_range().end;
        let mut renderer = OfflineAudioSession::new(engine, source_end).map_err(ExportError::preparation)?;
        let mut rows = VecDeque::<AudibleSongRowApplied>::new();
        let summary = render_to_wav(
            plan,
            &options.destination,
            if options.replace {
                Publication::ReplaceConfirmed
            } else {
                Publication::CreateNew
            },
            cancel,
            |start, output| {
                check_cancel_file(options, cancel)?;
                if let Some(tap) = capture_tap.as_deref_mut() {
                    tap.clear();
                }
                renderer.render_block_with_controls(start, output, |frame| {
                    for notice in engine.state.drain_song_playback_notices() {
                        match notice {
                            SongPlaybackNotice::RowApplied(row) => rows.push_back(row),
                            SongPlaybackNotice::StartFailed { error } => return Err(io::Error::other(error)),
                            // The render owner releases gates at E and preserves the tail;
                            // the interactive transport-stop operation resets too much.
                            SongPlaybackNotice::Ended { .. } => {}
                        }
                    }
                    if engine.state.song_playback().take_notice_overflow() {
                        return Err(io::Error::other("Export lost a song control transition"));
                    }
                    let control_frame = frame.min(source_end - 1);
                    while rows.front().is_some_and(|row| row.effective_sample <= control_frame) {
                        let row = rows.pop_front().unwrap();
                        let outcome = app.drain_due_mixer_controls(row.effective_sample);
                        if !outcome.errors.is_empty() { return Err(io::Error::other(outcome.errors.join("; "))); }
                        app.mirror_song_row_applied(&row).map_err(io::Error::other)?;
                    }
                    app.drive_arrangement_params_at_sample(control_frame);
                    let outcome = app.drain_due_mixer_controls(control_frame);
                    if !outcome.errors.is_empty() { return Err(io::Error::other(outcome.errors.join("; "))); }
                    let installed = unsafe { app.prepare_bounce_latency() }.map_err(io::Error::other)?;
                    if !installed.same_compensation(latency) {
                        return Err(io::Error::other(format!(
                            "Arrangement changes processing latency or nonzero compensation at sample {frame}; export requires fixed delay compensation",
                        )));
                    }
                    Ok(())
                })?;
                if let Some(tap) = capture_tap.as_deref() {
                    let copied = tap.interleaved.len().min(output.len());
                    output[..copied].copy_from_slice(&tap.interleaved[..copied]);
                    if copied < output.len() {
                        output[copied..].fill(0.0);
                    }
                }
                for watch in dynamics.iter_mut() {
                    watch.sample(engine.lg_ptr.0);
                }
                Ok(())
            },
            |update| progress(update),
        )?;
        drop(renderer);
        if let Some(path) = &options.analysis_path {
            write_stem_analysis(path, engine.sample_rate, &mut self.stems, &self.dynamics).map_err(ExportError::writing)?;
        }
        Ok(summary)
    }
}

/// Kind instances (neural sequencers etc.) publish only once Lisp has
/// evaluated their `def-kind`. The live UI republishes them whenever the kind
/// registry moves; this worker has no UI loop, so register the kinds the
/// project imports (its scratch, then the user's init.lisp imports) and
/// publish every instance before playback starts. An instance whose kind
/// still did not register fails the export rather than silently dropping
/// its notes, unless its `def-kind` declares neither a `:sequencer` nor a
/// `:generator`: a view-only kind (alez/mixer, which imports the factory UI
/// modules this headless runtime cannot load) has no notes to drop.
fn publish_instance_sequencers(app: &App, state: &Arc<SequencerState>) -> io::Result<()> {
    let any_unregistered = || {
        app.instances.list.iter().any(|instance| !kind_is_registered(&instance.kind))
    };
    let mut errors = Vec::new();
    if any_unregistered() {
        // The scheduler's own runtime build: library sources, then the scratch.
        let (runtime, scratch_errors) =
            build_scheduler_scratch_runtime(Arc::clone(state), &state.scratch_source(), false);
        errors.extend(scratch_errors);
        let mut runtime = runtime
            .unwrap_or_else(|| scheduler_scratch_runtime_with_fallbacks(Arc::clone(state), 0, 0));
        if any_unregistered() {
            // init.lisp also configures the UI, so load only its package imports.
            let init = user_init_path()
                .and_then(|path| std::fs::read_to_string(path).ok())
                .unwrap_or_default();
            let mut seen = std::collections::HashSet::new();
            for (module, _) in import_forms(&init) {
                if seen.insert(module.clone()) && !crate::lisp_host::scheduler_may_skip_import(&module) {
                    if let Err(error) = runtime.eval(&format!("(import {module})")) {
                        errors.push(format!("init.lisp import {module}: {error}"));
                    }
                }
            }
        }
        // A kind whose module needs the editor (a package's `needs_ui`
        // kind) registers from its `def-kind` form's playing slots,
        // whoever imported it in the live session.
        let mut modules: Vec<String> = app.instances.list.iter()
            .filter(|instance| !kind_is_registered(&instance.kind))
            .filter_map(|instance| crate::lisp_host::declared_module_for_kind(&instance.kind))
            .collect();
        modules.dedup();
        for module in modules {
            if let Some(stub) = crate::lisp_host::headless_kind_source(&module) {
                if let Err(error) = runtime.eval(&stub) {
                    errors.push(format!("kind module {module}: {error}"));
                }
            }
        }
    }
    app.publish_instance_sequencers();
    let missing: Vec<String> = app.instances.list.iter()
        .filter(|instance| !kind_is_registered(&instance.kind))
        .filter(|instance| {
            kind_may_play(&instance.kind)
        })
        .map(|instance| format!("{} ({})", instance.label, instance.kind))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let mut message = format!(
        "Export cannot play sequencers whose package is not attached: {}",
        missing.join(", "),
    );
    if !errors.is_empty() {
        message.push_str(&format!(" ({})", errors.join("; ")));
    }
    Err(io::Error::other(message))
}
