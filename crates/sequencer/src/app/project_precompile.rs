//! Concurrent background DSP precompilation for project loading.
//!
//! A project may reference many custom instruments, rack-slot instruments,
//! DGenLisp sequencer devices, custom effects, and DGenLisp-backed built-in
//! effects whose compiled dylibs are not yet in the on-disk cache. Running
//! `DGenLisp` + `clang`/`lld` synchronously inside `advance_project_load`
//! blocks the main macOS UI/event-loop thread (freezing the window) and
//! compiles every unit serially.
//!
//! Before [`PendingProjectLoadPhase::ClearExisting`] touches the live project,
//! [`ProjectPrecompileJob`] deduplicates every DSP unit referenced by the
//! incoming [`ProjectFile`] and warms [`DylibCacheManager`] on a bounded
//! background thread pool. The UI event loop polls it non-blockingly so input,
//! window movement/resize, and the loading toast stay fluid; headless callers
//! wait on the completion channel without busy-spinning.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use crate::effects::filter_table::TableEngine;
use crate::lisp_host::{
    dylib_cache::DylibCacheManager, DGenCompileKind, DGenSourceOrigin,
};
use crate::project::{
    ProjectFile, ProjectInstrumentType, ProjectTrackKind,
};
use crate::sequencer::SequencerDeviceKind;

/// Upper bound on concurrent `DGenLisp` + `clang`/`lld` subprocesses during
/// project precompilation, keeping CPU headroom for UI/audio and bounding peak
/// compiler memory.
const MAX_PRECOMPILE_WORKERS: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum PrecompileTarget {
    SavedInstrument(String),
    SavedEffect(String),
    DgenBuiltinEffect(String),
    FilterTableEngine(TableEngine),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PrecompileTask {
    pub(super) target: PrecompileTarget,
    pub(super) label: String,
    /// True for track/rack/bus DSP whose compile failure aborts project load;
    /// false for best-effort sequencer devices whose runtime sync ignores
    /// compile errors.
    pub(super) fatal_on_error: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PrecompilePoll {
    Pending,
    Done,
    Failed(String),
}

enum PrecompileEvent {
    Started {
        label: String,
    },
    Finished {
        label: String,
        compiled: bool,
        result: Result<(), String>,
        fatal_on_error: bool,
    },
}

pub(super) struct ProjectPrecompileJob {
    total: usize,
    completed: usize,
    compiled_count: usize,
    in_flight: Vec<String>,
    cancelled: Arc<AtomicBool>,
    receiver: mpsc::Receiver<PrecompileEvent>,
}

impl Drop for ProjectPrecompileJob {
    /// Signal workers to skip any unstarted queued tasks when a project load
    /// is replaced or aborted. Never joins on the calling (UI) thread.
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl ProjectPrecompileJob {
    pub(super) fn start(
        tasks: Vec<PrecompileTask>,
        cache: DylibCacheManager,
        sample_rate: u32,
    ) -> Self {
        Self::start_with_runner(tasks, move |target| {
            warm_target(&cache, target, sample_rate)
        })
    }

    pub(super) fn start_with_runner<F>(tasks: Vec<PrecompileTask>, runner: F) -> Self
    where
        F: Fn(&PrecompileTarget) -> Result<bool, String> + Send + Sync + 'static,
    {
        let total = tasks.len();
        let worker_count = precompile_worker_count(total);
        let queue = Arc::new(Mutex::new(VecDeque::from(tasks)));
        let cancelled = Arc::new(AtomicBool::new(false));
        let runner = Arc::new(runner);
        let (sender, receiver) = mpsc::channel();

        for worker_idx in 0..worker_count {
            let queue = Arc::clone(&queue);
            let cancelled = Arc::clone(&cancelled);
            let runner = Arc::clone(&runner);
            let sender = sender.clone();
            let spawn = std::thread::Builder::new()
                .name(format!("project-precompile-{worker_idx}"))
                .stack_size(crate::REQUIRED_THREAD_STACK_SIZE)
                .spawn(move || {
                    worker_loop(&queue, &cancelled, &*runner, &sender);
                });
            if let Err(error) = spawn {
                eprintln!(
                    "project-load: failed to spawn precompile worker {worker_idx}: {error}"
                );
            }
        }
        // Drop the main thread's copy so `receiver` sees `Disconnected` if all
        // worker threads exit unexpectedly.
        drop(sender);

        Self {
            total,
            completed: 0,
            compiled_count: 0,
            in_flight: Vec::new(),
            cancelled,
            receiver,
        }
    }

    pub(super) fn total(&self) -> usize {
        self.total
    }

    pub(super) fn completed(&self) -> usize {
        self.completed
    }

    pub(super) fn compiled_count(&self) -> usize {
        self.compiled_count
    }

    pub(super) fn active_label(&self) -> Option<&str> {
        self.in_flight.first().map(String::as_str)
    }

    /// Drain completed worker events without blocking the calling thread.
    pub(super) fn poll_nonblocking(&mut self) -> PrecompilePoll {
        loop {
            match self.receiver.try_recv() {
                Ok(event) => {
                    if let Err(error) = self.apply_event(event) {
                        return PrecompilePoll::Failed(error);
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    if self.completed < self.total {
                        return PrecompilePoll::Failed(
                            "Background DSP precompile worker stopped unexpectedly".to_string(),
                        );
                    }
                    break;
                }
            }
        }
        if self.completed >= self.total {
            PrecompilePoll::Done
        } else {
            PrecompilePoll::Pending
        }
    }

    /// Block until every worker task finishes (used by headless/test/bounce
    /// callers so they benefit from parallel compilation without busy-spinning).
    pub(super) fn wait_all(&mut self) -> Result<(), String> {
        while self.completed < self.total {
            match self.receiver.recv() {
                Ok(event) => self.apply_event(event)?,
                Err(mpsc::RecvError) => {
                    if self.completed < self.total {
                        return Err(
                            "Background DSP precompile worker stopped unexpectedly".to_string(),
                        );
                    }
                    break;
                }
            }
        }
        Ok(())
    }

    fn apply_event(&mut self, event: PrecompileEvent) -> Result<(), String> {
        match event {
            PrecompileEvent::Started { label } => {
                self.in_flight.push(label);
                Ok(())
            }
            PrecompileEvent::Finished {
                label,
                compiled,
                result,
                fatal_on_error,
            } => {
                if let Some(pos) = self.in_flight.iter().position(|item| item == &label) {
                    self.in_flight.remove(pos);
                }
                self.completed += 1;
                if compiled {
                    self.compiled_count += 1;
                }
                match result {
                    Ok(()) => Ok(()),
                    Err(error) if fatal_on_error => {
                        self.cancelled.store(true, Ordering::Relaxed);
                        Err(format!("Failed to compile '{label}': {error}"))
                    }
                    Err(error) => {
                        eprintln!(
                            "project-load: non-fatal precompile error for '{label}': {error}"
                        );
                        Ok(())
                    }
                }
            }
        }
    }
}

fn worker_loop<F>(
    queue: &Mutex<VecDeque<PrecompileTask>>,
    cancelled: &AtomicBool,
    runner: &F,
    sender: &mpsc::Sender<PrecompileEvent>,
) where
    F: Fn(&PrecompileTarget) -> Result<bool, String>,
{
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        let task = {
            let Ok(mut guard) = queue.lock() else {
                return;
            };
            guard.pop_front()
        };
        let Some(task) = task else {
            return;
        };
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        let _ = sender.send(PrecompileEvent::Started {
            label: task.label.clone(),
        });
        let (compiled, result) = match runner(&task.target) {
            Ok(compiled) => (compiled, Ok(())),
            Err(error) => (false, Err(error)),
        };
        let _ = sender.send(PrecompileEvent::Finished {
            label: task.label,
            compiled,
            result,
            fatal_on_error: task.fatal_on_error,
        });
    }
}

fn precompile_worker_count(task_count: usize) -> usize {
    if task_count <= 1 {
        return task_count.max(1);
    }
    let available = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    let budget = available.saturating_sub(2).clamp(1, MAX_PRECOMPILE_WORKERS);
    task_count.min(budget).max(1)
}

fn short_display_name(name: &str) -> String {
    name.rsplit(['/', ':']).next().unwrap_or(name).to_string()
}

#[derive(Default)]
struct PrecompileCollector {
    tasks: Vec<PrecompileTask>,
    index_by_target: HashMap<PrecompileTarget, usize>,
}

impl PrecompileCollector {
    fn push_task(&mut self, target: PrecompileTarget, label: String, fatal_on_error: bool) {
        if let Some(&idx) = self.index_by_target.get(&target) {
            if fatal_on_error {
                self.tasks[idx].fatal_on_error = true;
            }
            return;
        }
        let idx = self.tasks.len();
        self.index_by_target.insert(target.clone(), idx);
        self.tasks.push(PrecompileTask {
            target,
            label,
            fatal_on_error,
        });
    }

    fn push_effect(&mut self, raw_name: &str, saved_table: Option<&str>) {
        let name = raw_name.trim();
        if name.is_empty() {
            return;
        }
        if let Some(builtin_name) = crate::effects::builtin_effect_name_from_project_name(name) {
            if crate::effects::dgen_builtin::contains(builtin_name) {
                self.push_task(
                    PrecompileTarget::DgenBuiltinEffect(builtin_name.to_string()),
                    builtin_name.to_string(),
                    true,
                );
                if builtin_name == crate::effects::filter_table::NAME {
                    if let Some(table_ref) = saved_table {
                        let (_, engine) = crate::effects::filter_table::split_engine_ref(table_ref);
                        if engine != TableEngine::default() {
                            self.push_task(
                                PrecompileTarget::FilterTableEngine(engine),
                                crate::effects::filter_table::NAME.to_string(),
                                true,
                            );
                        }
                    }
                }
            }
        } else {
            self.push_task(
                PrecompileTarget::SavedEffect(name.to_string()),
                short_display_name(name),
                true,
            );
        }
    }
}

/// Collect every deduplicated DGenLisp DSP unit that loading `project` may
/// compile: custom track instruments, rack-slot custom instruments, track /
/// rack-slot / bus custom & DGenLisp-builtin effects (including non-default
/// Filter Table engines), and DGenLisp sequencer devices.
pub(super) fn collect_project_precompile_tasks(project: &ProjectFile) -> Vec<PrecompileTask> {
    let mut collector = PrecompileCollector::default();

    let current_pattern_idx = project
        .current_pattern
        .min(project.patterns.len().saturating_sub(1));

    // 1. Track instruments and rack-slot instruments + rack-slot effects.
    for (track_idx, track) in project.tracks.iter().enumerate() {
        match &track.kind {
            ProjectTrackKind::Custom { instrument_name } => {
                collector.push_task(
                    PrecompileTarget::SavedInstrument(instrument_name.clone()),
                    short_display_name(instrument_name),
                    true,
                );
            }
            ProjectTrackKind::Rack { slots, .. } => {
                for slot in slots {
                    if matches!(slot.instrument_type, ProjectInstrumentType::Custom) {
                        if let Some(instrument_name) = slot.instrument_name.as_deref() {
                            collector.push_task(
                                PrecompileTarget::SavedInstrument(instrument_name.to_string()),
                                short_display_name(instrument_name),
                                true,
                            );
                        }
                    }
                }
                let rack_pattern = project
                    .patterns
                    .get(current_pattern_idx)
                    .and_then(|pattern| pattern.rack_tracks.get(track_idx))
                    .and_then(Option::as_ref)
                    .or_else(|| {
                        project.patterns.iter().find_map(|pattern| {
                            pattern
                                .rack_tracks
                                .get(track_idx)
                                .and_then(Option::as_ref)
                        })
                    });
                if let Some(rack) = rack_pattern {
                    for slot in &rack.slots {
                        for (effect_slot, name) in slot.custom_effects.iter().enumerate() {
                            let Some(name) = name.as_deref() else {
                                continue;
                            };
                            let saved_table = slot
                                .effect_slots
                                .get(effect_slot)
                                .and_then(|s| s.table.as_deref());
                            collector.push_effect(name, saved_table);
                        }
                    }
                }
            }
            ProjectTrackKind::Empty
            | ProjectTrackKind::Sampler { .. }
            | ProjectTrackKind::Modulator
            | ProjectTrackKind::Audio => {}
        }
    }

    // 2. Track custom and DGenLisp-builtin effects.
    for (track_idx, track_effects) in project.custom_effects.iter().enumerate() {
        for (offset, name) in track_effects.iter().enumerate() {
            let Some(name) = name.as_deref() else {
                continue;
            };
            let saved_table = project.patterns.iter().find_map(|pattern| {
                pattern
                    .effect_slots
                    .get(track_idx)
                    .and_then(|slots| slots.get(offset))
                    .and_then(|slot| slot.table.as_deref())
            });
            collector.push_effect(name, saved_table);
        }
    }

    // 3. Bus custom and DGenLisp-builtin effects.
    for bus in &project.buses {
        for (slot_idx, name) in bus.custom_effects.iter().enumerate() {
            let Some(name) = name.as_deref() else {
                continue;
            };
            let saved_table = bus
                .effect_slots
                .get(slot_idx)
                .and_then(|slot| slot.table.as_deref());
            collector.push_effect(name, saved_table);
        }
    }

    // 4. DGenLisp sequencer devices (best-effort, matching runtime sync).
    for pattern in &project.patterns {
        for track_slots in &pattern.sequencer_slots {
            for slot in track_slots {
                match &slot.kind {
                    SequencerDeviceKind::DGen { name } => {
                        collector.push_task(
                            PrecompileTarget::SavedInstrument(name.clone()),
                            short_display_name(name),
                            false,
                        );
                    }
                }
            }
        }
    }

    collector.tasks
}

fn warm_target(
    cache: &DylibCacheManager,
    target: &PrecompileTarget,
    sample_rate: u32,
) -> Result<bool, String> {
    match target {
        PrecompileTarget::SavedInstrument(name) => {
            // Missing source files are deferred to the normal track-load path
            // so callers receive the exact existing missing-instrument error.
            let Ok(source) = crate::lisp_host::load_instrument_source(name) else {
                return Ok(false);
            };
            let asset_base = crate::lisp_host::instrument_source_path(name)
                .ok()
                .and_then(|path| path.parent().map(Path::to_path_buf));
            cache.warm(
                DGenCompileKind::Instrument,
                DGenSourceOrigin::Custom,
                &source,
                sample_rate,
                asset_base.as_deref(),
            )
        }
        PrecompileTarget::SavedEffect(name) => {
            let source_path = crate::lisp_host::effect_source_path(name);
            let Ok(source) = std::fs::read_to_string(&source_path) else {
                return Ok(false);
            };
            cache.warm(
                DGenCompileKind::Effect,
                DGenSourceOrigin::Custom,
                &source,
                sample_rate,
                source_path.parent(),
            )
        }
        PrecompileTarget::DgenBuiltinEffect(name) => {
            let Some(builtin) = crate::effects::dgen_builtin::find(name) else {
                return Ok(false);
            };
            cache.warm(
                DGenCompileKind::Effect,
                builtin.origin,
                builtin.source,
                sample_rate,
                None,
            )
        }
        PrecompileTarget::FilterTableEngine(engine) => {
            let source = crate::effects::filter_table::dsp_source_for(*engine);
            cache.warm(
                DGenCompileKind::Effect,
                DGenSourceOrigin::BuiltinFilterTable,
                source,
                sample_rate,
                None,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{
        ProjectEffectSlot, ProjectRackRouting, ProjectRackSlotPattern, ProjectRackTrackPattern,
        ProjectRackTrackSlot, ProjectSequencerSlot, ProjectTrack,
    };
    use crate::sequencer::TrackId;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    fn minimal_project() -> ProjectFile {
        serde_json::from_value(serde_json::json!({
            "version": crate::project::project_file_version(),
            "name": "precompile-test",
            "bpm": 120,
            "current_pattern": 0,
            "reverb": { "size": 0.2, "brightness": 0.5, "replace": 0.0 },
            "tracks": [],
            "patterns": [{
                "track_bits": [],
                "step_data": [],
                "track_params": [],
                "effect_slots": [],
                "instrument_slots": [],
                "instrument_base_note_offsets": [],
                "track_sound_states": [],
                "chord_snapshots": [],
                "timebase_plock_snapshots": [],
                "instrument_types": [],
                "sample_paths": [],
                "sample_names": []
            }]
        }))
        .expect("minimal project json")
    }

    fn empty_effect_slot(table: Option<&str>) -> ProjectEffectSlot {
        let mut slot = ProjectEffectSlot::from(&crate::effects::EffectSlotSnapshot::new_empty());
        slot.table = table.map(str::to_string);
        slot
    }

    #[test]
    fn collect_project_precompile_tasks_deduplicates_all_dsp_sources() {
        let mut project = minimal_project();

        // Two custom tracks using the same instrument (deduplicated to 1).
        project.tracks.push(ProjectTrack {
            id: TrackId(1),
            name: Some("Lead 1".to_string()),
            name_user_authored: false,
            color: None,
            collapsed: false,
            kind: ProjectTrackKind::Custom {
                instrument_name: "factory:Synths/Digi Drift".to_string(),
            },
        });
        project.tracks.push(ProjectTrack {
            id: TrackId(2),
            name: Some("Lead 2".to_string()),
            name_user_authored: false,
            color: None,
            collapsed: false,
            kind: ProjectTrackKind::Custom {
                instrument_name: "factory:Synths/Digi Drift".to_string(),
            },
        });

        // Rack track with a custom instrument slot + sampler slot + rack effects
        // (native builtin ignored, custom + causal Filter Table collected).
        project.tracks.push(ProjectTrack {
            id: TrackId(3),
            name: Some("Layer Rack".to_string()),
            name_user_authored: false,
            color: None,
            collapsed: false,
            kind: ProjectTrackKind::Rack {
                routing: ProjectRackRouting::default(),
                slots: vec![
                    ProjectRackTrackSlot {
                        instrument_type: ProjectInstrumentType::Custom,
                        instrument_name: Some("core/triton".to_string()),
                        sample_path: None,
                        sample_name: None,
                    },
                    ProjectRackTrackSlot {
                        instrument_type: ProjectInstrumentType::Sampler,
                        instrument_name: None,
                        sample_path: None,
                        sample_name: None,
                    },
                ],
            },
        });

        let filter_table_project_name =
            crate::effects::builtin_effect_project_name(crate::effects::filter_table::NAME)
                .expect("filter table project name");
        let native_filter_project_name =
            crate::effects::builtin_effect_project_name("Filter").expect("native filter name");
        let conv_reverb_project_name =
            crate::effects::builtin_effect_project_name(crate::effects::conv_reverb::NAME)
                .expect("conv reverb project name");

        let causal_table_ref = crate::effects::filter_table::compose_engine_ref(
            crate::effects::filter_table::DEFAULT_TABLE_REF,
            TableEngine::Causal,
        );

        project.patterns[0].rack_tracks = vec![
            None,
            None,
            Some(ProjectRackTrackPattern {
                routing: ProjectRackRouting::default(),
                slots: vec![ProjectRackSlotPattern {
                    id: 1,
                    instrument_type: ProjectInstrumentType::Custom,
                    instrument_run_mode: Default::default(),
                    sample_path: None,
                    sample_name: None,
                    instrument_base_note_offset: 0.0,
                    choke_group: None,
                    gain: 1.0,
                    pan: 0.0,
                    mute: false,
                    solo: false,
                    enabled: true,
                    max_polyphony: 8,
                    param_plocks: Vec::new(),
                    instrument_slot: empty_effect_slot(None),
                    effect_slots: vec![
                        empty_effect_slot(None),
                        empty_effect_slot(Some(&causal_table_ref)),
                        empty_effect_slot(None),
                    ],
                    custom_effects: vec![
                        Some(native_filter_project_name.clone()),
                        Some(filter_table_project_name.clone()),
                        Some("lexilush".to_string()),
                    ],
                    track_sound_state: Default::default(),
                }],
                macros: Vec::new(),
            }),
        ];

        // Track custom effects: native Filter (ignored), Convolution Reverb (dgen builtin), custom effect.
        project.custom_effects = vec![
            vec![
                Some(native_filter_project_name),
                Some(conv_reverb_project_name),
                Some("lexilush".to_string()),
            ],
            vec![],
            vec![],
        ];
        project.patterns[0].effect_slots = vec![
            vec![
                empty_effect_slot(None),
                empty_effect_slot(None),
                empty_effect_slot(None),
            ],
            vec![],
            vec![],
        ];

        // Bus custom effect.
        project.buses[0].custom_effects = vec![Some("tape-sat".to_string())];
        project.buses[0].effect_slots = vec![empty_effect_slot(None)];

        // Sequencer devices: one unique (non-fatal) and one overlapping with track 1 (remains fatal).
        project.patterns[0].sequencer_slots = vec![vec![
            ProjectSequencerSlot {
                kind: SequencerDeviceKind::DGen {
                    name: "factory:Sequencers/Turing Shift".to_string(),
                },
                mode: Default::default(),
                quantize: Default::default(),
                reset_mode: Default::default(),
                enabled: true,
                output_routes: Vec::new(),
                params: empty_effect_slot(None),
            },
            ProjectSequencerSlot {
                kind: SequencerDeviceKind::DGen {
                    name: "factory:Synths/Digi Drift".to_string(),
                },
                mode: Default::default(),
                quantize: Default::default(),
                reset_mode: Default::default(),
                enabled: true,
                output_routes: Vec::new(),
                params: empty_effect_slot(None),
            },
        ]];

        let tasks = collect_project_precompile_tasks(&project);
        let targets: Vec<(&PrecompileTarget, bool)> = tasks
            .iter()
            .map(|task| (&task.target, task.fatal_on_error))
            .collect();

        assert_eq!(
            targets,
            vec![
                (
                    &PrecompileTarget::SavedInstrument("factory:Synths/Digi Drift".to_string()),
                    true
                ),
                (
                    &PrecompileTarget::SavedInstrument("core/triton".to_string()),
                    true
                ),
                (
                    &PrecompileTarget::DgenBuiltinEffect(
                        crate::effects::filter_table::NAME.to_string()
                    ),
                    true
                ),
                (
                    &PrecompileTarget::FilterTableEngine(TableEngine::Causal),
                    true
                ),
                (
                    &PrecompileTarget::SavedEffect("lexilush".to_string()),
                    true
                ),
                (
                    &PrecompileTarget::DgenBuiltinEffect(
                        crate::effects::conv_reverb::NAME.to_string()
                    ),
                    true
                ),
                (
                    &PrecompileTarget::SavedEffect("tape-sat".to_string()),
                    true
                ),
                (
                    &PrecompileTarget::SavedInstrument(
                        "factory:Sequencers/Turing Shift".to_string()
                    ),
                    false
                ),
            ]
        );
    }

    #[test]
    fn precompile_job_runs_concurrently_and_polls_without_blocking() {
        let tasks = vec![
            PrecompileTask {
                target: PrecompileTarget::SavedInstrument("a".to_string()),
                label: "a".to_string(),
                fatal_on_error: true,
            },
            PrecompileTask {
                target: PrecompileTarget::SavedInstrument("b".to_string()),
                label: "b".to_string(),
                fatal_on_error: true,
            },
        ];

        // A 2-party barrier proves both tasks execute concurrently on separate
        // workers (serial execution would deadlock). On 1-core machines where
        // worker budget is 1, skip the barrier assertion.
        let use_barrier = precompile_worker_count(2) >= 2;
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(AtomicBool::new(false));
        let release_worker = Arc::clone(&release);

        let mut job = ProjectPrecompileJob::start_with_runner(tasks, move |_| {
            if use_barrier {
                barrier.wait();
            }
            while !release_worker.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(true)
        });

        // Non-blocking poll must return promptly while workers are busy.
        let started = Instant::now();
        assert_eq!(job.poll_nonblocking(), PrecompilePoll::Pending);
        assert!(
            started.elapsed() < Duration::from_millis(100),
            "poll_nonblocking should not block"
        );

        // Let workers finish and verify completion + compiled count.
        release.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match job.poll_nonblocking() {
                PrecompilePoll::Pending => {
                    assert!(Instant::now() < deadline, "precompile timed out");
                    std::thread::sleep(Duration::from_millis(2));
                }
                PrecompilePoll::Done => break,
                PrecompilePoll::Failed(err) => panic!("unexpected failure: {err}"),
            }
        }
        assert_eq!(job.completed(), 2);
        assert_eq!(job.compiled_count(), 2);
        assert!(job.active_label().is_none());
    }

    #[test]
    fn precompile_job_distinguishes_fatal_and_non_fatal_errors() {
        let non_fatal_tasks = vec![
            PrecompileTask {
                target: PrecompileTarget::SavedInstrument("bad-seq".to_string()),
                label: "bad-seq".to_string(),
                fatal_on_error: false,
            },
            PrecompileTask {
                target: PrecompileTarget::SavedInstrument("good".to_string()),
                label: "good".to_string(),
                fatal_on_error: true,
            },
        ];
        let mut job = ProjectPrecompileJob::start_with_runner(non_fatal_tasks, |target| match target
        {
            PrecompileTarget::SavedInstrument(name) if name == "bad-seq" => {
                Err("syntax error".to_string())
            }
            _ => Ok(true),
        });
        job.wait_all().expect("non-fatal error should not abort job");
        assert_eq!(job.completed(), 2);
        assert_eq!(job.compiled_count(), 1);

        let ran = Arc::new(AtomicUsize::new(0));
        let ran_worker = Arc::clone(&ran);
        let fatal_tasks = vec![PrecompileTask {
            target: PrecompileTarget::SavedInstrument("broken".to_string()),
            label: "broken".to_string(),
            fatal_on_error: true,
        }];
        let mut fatal_job = ProjectPrecompileJob::start_with_runner(fatal_tasks, move |_| {
            ran_worker.fetch_add(1, Ordering::Relaxed);
            Err("compile failed".to_string())
        });
        let err = fatal_job
            .wait_all()
            .expect_err("fatal compile error must fail job");
        assert!(err.contains("broken"), "{err}");
        assert!(err.contains("compile failed"), "{err}");
        assert_eq!(ran.load(Ordering::Relaxed), 1);
    }
}
