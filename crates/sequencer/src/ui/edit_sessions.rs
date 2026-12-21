use super::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FxDeleteChain {
    Audio,
    Midi,
    Bus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ActiveDeleteTarget {
    MixerTrack {
        track: usize,
    },
    MixerTracks {
        tracks: Vec<usize>,
    },
    MixerGroup {
        group_id: u64,
    },
    TrackPattern {
        track: usize,
        pattern_id: PatternId,
    },
    /// Several mixer clips (Shift/Cmd-click), across tracks: Backspace
    /// deletes every one as one undo step. Always two or more, sorted.
    TrackPatterns {
        cells: Vec<(usize, PatternId)>,
    },
    /// A step selection that spans several tracks (rack-wide / multi-track
    /// Cmd+A). `selected_steps` still holds the step indexes; this names the
    /// tracks they apply to, so Backspace clears every one of them at once.
    TrackSteps {
        tracks: Vec<usize>,
    },
    ModRoute {
        source: usize,
        /// The source's mod output, from 0.
        output: usize,
        destination: sequencer::sequencer::ModDestination,
        input: usize,
    },
    FxEffect {
        chain: FxDeleteChain,
        bus: Option<usize>,
        slot: usize,
    },
    RackEffect {
        track: usize,
        rack_slot: usize,
        effect_slot: usize,
    },
    RackSlot {
        track: usize,
        slot: usize,
    },
    SequencerDevice {
        track: usize,
        slot: usize,
    },
}

/// Which editing surface a dsp edit session uses
/// (docs/patch-vs-code-editor-spec.md §3.2): the patch editor for
/// patch-authored content and new drafts, a plain DGenLisp text buffer for
/// everything else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EditorSurface {
    Patch,
    Code,
}

pub(super) fn editor_surface_for_existing(
    path: &Path,
    source: &str,
    intent: eseqlisp::widget_render::patcher::PatcherIntent,
) -> EditorSurface {
    if eseqlisp::widget_render::patcher::source_opens_in_patch_editor(path, source, intent) {
        EditorSurface::Patch
    } else {
        EditorSurface::Code
    }
}

/// Whether the patch editor's Save may write an existing session's files in
/// place. Factory and package content is read-only: it is forked instead.
/// A dev run's factory tree is the checkout's `content/`, which is how
/// factory instruments get authored, so there Save may write it, but only on
/// the explicit "Save to Factory" action (never the default Save / Cmd+S).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SaveAccess {
    Writable,
    /// Factory content in a dev run: writable, on request.
    DevFactory,
    ReadOnly,
}

impl SaveAccess {
    pub(super) fn of(path: &Path) -> Self {
        let paths = sequencer::app_paths::app_paths();
        let dev = matches!(paths, sequencer::app_paths::AppPaths::Dev { .. });
        Self::classify(path, &paths.factory_root(), &paths.packages_dir(), dev)
    }

    fn classify(path: &Path, factory_root: &Path, packages_dir: &Path, dev: bool) -> Self {
        // Through symlinks (macOS's /var is /private/var), also for a file
        // not written yet: resolve its folder instead.
        let canonical = |p: &Path| {
            p.canonicalize()
                .ok()
                .or_else(|| {
                    let parent = p.parent()?.canonicalize().ok()?;
                    Some(parent.join(p.file_name()?))
                })
                .unwrap_or_else(|| p.to_path_buf())
        };
        let path = canonical(path);
        if path.starts_with(canonical(packages_dir)) {
            SaveAccess::ReadOnly
        } else if path.starts_with(canonical(factory_root)) {
            if dev { SaveAccess::DevFactory } else { SaveAccess::ReadOnly }
        } else {
            SaveAccess::Writable
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            SaveAccess::Writable => "writable",
            SaveAccess::DevFactory => "dev-factory",
            SaveAccess::ReadOnly => "read-only",
        }
    }
}

/// The in-place save backstop behind the toolbar: `Err` names why `path`
/// must be forked instead. `to_factory` is the explicit dev "Save to
/// Factory" action.
pub(super) fn check_in_place_save(name: &str, path: &Path, to_factory: bool) -> Result<(), String> {
    match (SaveAccess::of(path), to_factory) {
        (SaveAccess::Writable, _) | (SaveAccess::DevFactory, true) => Ok(()),
        (SaveAccess::DevFactory, false) | (SaveAccess::ReadOnly, _) => Err(format!(
            "{} is read-only: Fork it to keep your changes",
            display_instrument_name(name)
        )),
    }
}

pub(super) fn editor_surface_label(surface: EditorSurface) -> &'static str {
    match surface {
        EditorSurface::Patch => "patch",
        EditorSurface::Code => "code",
    }
}

/// What an in-editor Fork (`fork-editor-session`) has to be able to undo.
///
/// Forking mid-edit converts an `EditExisting` session into a `CreateDraft`
/// one *on the live track*, so the usual "cancel a draft = delete the draft
/// track / effect slot" is wrong: the track is real and was playing the
/// original before the fork. Cancel restores that original instead.
#[derive(Debug, Clone)]
pub(super) struct ForkRestore {
    /// The source the editor was opened over, used as the compile asset base.
    pub(super) origin_path: PathBuf,
    pub(super) persisted_source: String,
}

/// What the Patch → Code switch left behind for switching back. The switch is
/// a view change that writes nothing; this is what lets the patch come back
/// exactly as it was instead of being re-projected from the generated code.
#[derive(Debug, Clone)]
pub(super) struct EjectedPatch {
    /// The generated source the code buffer was opened with.
    pub(super) source: String,
    /// The patch editor's layout JSON (graph payload included) at the switch;
    /// `None` when the patch had none or it did not describe `source`.
    pub(super) layout: Option<String>,
}

/// The layout a Patch → Code switch hands to [`EjectedPatch`]: the patcher's
/// latest, or the saved sidecar when nothing was edited since opening.
pub(super) fn layout_for_eject(
    last_valid_layout: Option<&str>,
    visible_revision_valid: bool,
    path: &Path,
) -> Option<String> {
    if !visible_revision_valid {
        // The patcher's model is ahead of `last_valid_source`; its payload
        // would not describe the code the buffer opens with.
        return None;
    }
    last_valid_layout.map(str::to_string).or_else(|| read_layout_sidecar(path))
}

/// Code-surface Save: the sidecar must agree with the code saved next to it.
/// Untouched generated code keeps the patch it came from (authored layout);
/// anything else demotes the item to code, keeping layout for re-promotion.
pub(super) fn sync_sidecar_for_code_save(
    target: &Path,
    source: &str,
    ejected: Option<&EjectedPatch>,
) -> Result<(), String> {
    if let Some(layout) = ejected
        .filter(|ejected| ejected.source == source)
        .and_then(|ejected| ejected.layout.as_deref())
    {
        return super::agent_finalize::write_patcher_layout_sidecar(target, layout)
            .map_err(|error| error.to_string());
    }
    eseqlisp::widget_render::patcher::demote_authored_sidecar(target)
}

/// The layout a Code → Patch switch rebuilds from, and whether `source` is
/// still exactly the code the patch generated (its payload is then the model).
/// Without a prior Patch → Code switch, the saved sidecar supplies positions.
pub(super) fn layout_for_promote(
    ejected: Option<&EjectedPatch>,
    source: &str,
    path: &Path,
) -> (Option<String>, bool) {
    match ejected {
        Some(ejected) => (ejected.layout.clone(), ejected.source == source),
        None => (read_layout_sidecar(path), false),
    }
}

fn read_layout_sidecar(path: &Path) -> Option<String> {
    std::fs::read_to_string(super::agent_finalize::patcher_layout_sidecar_path_for_dsp(path)).ok()
}

#[derive(Debug, Clone)]
pub(super) enum InstrumentEditMode {
    EditExisting {
        persisted_source: String,
    },
    CreateDraft {
        temp_dir: PathBuf,
        draft_track: usize,
        original_track: usize,
    },
}

#[derive(Debug, Clone)]
pub(super) struct InstrumentEditSession {
    pub(super) name: String,
    pub(super) path: PathBuf,
    pub(super) buffer_name: String,
    pub(super) engine_id: usize,
    pub(super) track: usize,
    pub(super) last_valid_source: String,
    pub(super) last_valid_layout: Option<String>,
    pub(super) visible_revision_valid: bool,
    pub(super) preview_generation: u64,
    pub(super) run_mode: CustomInstrumentRunMode,
    pub(super) surface: EditorSurface,
    /// Set while the Code surface shows a patch switched away from.
    pub(super) ejected_patch: Option<EjectedPatch>,
    pub(super) mode: InstrumentEditMode,
    /// `Some` only for drafts produced by forking a live edit session.
    pub(super) fork_restore: Option<ForkRestore>,
    /// Sample selected by the patch-learning browser. This belongs to the
    /// editor session rather than the browser's global UI state so switching
    /// buffers cannot silently retarget a training run.
    pub(super) learn_target_path: Option<PathBuf>,
    /// Database-backed display title captured with `learn_target_path`.
    /// Sample paths use content hashes, so deriving UI text from the filename
    /// would expose an implementation detail instead of the sample's name.
    pub(super) learn_target_name: Option<String>,
    /// The run mode on disk; a toolbar change differs until Save writes it.
    pub(super) persisted_run_mode: CustomInstrumentRunMode,
    /// Where Save writes when it is not `path`: a draft saved from the
    /// toolbar keeps its patcher on the draft dir (`path`) and carries on as
    /// an `EditExisting` session over its new home here
    /// (docs/patcher-workspace-spec.md §4).
    pub(super) save_path: Option<PathBuf>,
    /// That draft's dir, deleted when the editor closes.
    pub(super) saved_draft_dir: Option<PathBuf>,
    /// The release this session's Saves amend (spec §5.2); `None` until the
    /// first Save of a versioned instrument cuts one.
    /// `Some(0)`: a new instrument's unversioned files, saved this session.
    pub(super) working_release: Option<u32>,
    /// The project was saved since `working_release` was cut, so a project
    /// file may pin it: the next Save cuts another.
    pub(super) project_saved_since_release: bool,
    /// Unsaved custom `ui.lisp` authored live in this session (via Agent Pane
    /// `edit_ui`). Persisted beside `dsp.lisp` on Save, discarded on Cancel.
    pub(super) staged_ui_source: Option<String>,
    /// When `Some((track, seq_slot))`, this edit session targets a track's
    /// pre-instrument Sequencer Device slot rather than the track's main
    /// instrument engine (keeping the track's instrument/rack live underneath).
    pub(super) sequencer_target: Option<(usize, usize)>,
}

impl InstrumentEditSession {
    pub(super) fn begin_edit_existing(
        name: String,
        path: PathBuf,
        buffer_name: String,
        engine_id: usize,
        track: usize,
        persisted_source: String,
        run_mode: CustomInstrumentRunMode,
        surface: EditorSurface,
    ) -> Self {
        Self {
            name,
            path,
            buffer_name,
            engine_id,
            track,
            last_valid_source: persisted_source.clone(),
            last_valid_layout: None,
            visible_revision_valid: true,
            preview_generation: 0,
            run_mode,
            surface,
            mode: InstrumentEditMode::EditExisting { persisted_source },
            fork_restore: None,
            ejected_patch: None,
            learn_target_path: None,
            learn_target_name: None,
            persisted_run_mode: run_mode,
            save_path: None,
            saved_draft_dir: None,
            working_release: None,
            project_saved_since_release: false,
            staged_ui_source: None,
            sequencer_target: None,
        }
    }

    pub(super) fn begin_create_draft(
        name: String,
        path: PathBuf,
        buffer_name: String,
        engine_id: usize,
        source: String,
        temp_dir: PathBuf,
        draft_track: usize,
        original_track: usize,
        surface: EditorSurface,
    ) -> Self {
        let run_mode = CustomInstrumentRunMode::Instrument;
        Self {
            name,
            path,
            buffer_name,
            engine_id,
            track: draft_track,
            last_valid_source: source,
            last_valid_layout: None,
            visible_revision_valid: true,
            preview_generation: 0,
            run_mode,
            surface,
            mode: InstrumentEditMode::CreateDraft {
                temp_dir,
                draft_track,
                original_track,
            },
            fork_restore: None,
            ejected_patch: None,
            learn_target_path: None,
            learn_target_name: None,
            persisted_run_mode: run_mode,
            save_path: None,
            saved_draft_dir: None,
            working_release: None,
            project_saved_since_release: false,
            staged_ui_source: None,
            sequencer_target: None,
        }
    }
}

impl InstrumentEditSession {
    /// Where Save writes the source.
    pub(super) fn save_target(&self) -> &Path {
        self.save_path.as_deref().unwrap_or(&self.path)
    }

    /// Unsaved changes, for the toolbar. A draft always has them; otherwise
    /// the evaluated patch, its run mode, or a staged custom UI differs from
    /// what was saved. Moving boxes alone does not count (the layout is
    /// written on Save).
    pub(super) fn is_dirty(&self) -> bool {
        match &self.mode {
            InstrumentEditMode::CreateDraft { .. } => true,
            InstrumentEditMode::EditExisting { persisted_source } => {
                self.last_valid_source != *persisted_source
                    || self.run_mode != self.persisted_run_mode
                    || self.staged_ui_source.is_some()
            }
        }
    }
}

impl EffectEditSession {
    /// Where Save writes the source.
    pub(super) fn save_target(&self) -> &Path {
        self.save_path.as_deref().unwrap_or(&self.path)
    }

    /// Like [`InstrumentEditSession::is_dirty`].
    pub(super) fn is_dirty(&self) -> bool {
        match &self.mode {
            EffectEditMode::CreateDraft { .. } => true,
            EffectEditMode::EditExisting { persisted_source } => {
                self.last_valid_source != *persisted_source
                    || self.staged_ui_source.is_some()
            }
        }
    }
}

pub(super) struct PendingInstrumentPreview {
    pub(super) generation: u64,
    /// Layout changes made after this revision was submitted win on completion.
    pub(super) layout: Option<String>,
    pub(super) receiver: std::sync::mpsc::Receiver<PreviewCompileOutcome>,
}

pub(super) struct PendingInstrumentCancelRestore {
    pub(super) session: InstrumentEditSession,
    pub(super) persisted_source: String,
    /// Draft dir of a `fork-editor-session` draft being cancelled, deleted
    /// only once the restore compile lands.
    ///
    /// Cancelling a forked draft used to rewrite `session.path` back to the
    /// original and delete the draft dir up front. When the restore compile
    /// then failed, the session pushed back into the editor still said
    /// `CreateDraft { temp_dir }` for a directory that no longer existed while
    /// its path pointed at the original patch, so a retry had nowhere to write.
    /// The session is now left untouched and this is applied on success only.
    pub(super) fork_draft_dir: Option<PathBuf>,
    pub(super) receiver: std::sync::mpsc::Receiver<Result<sequencer::lisp_host::CompileResult, String>>,
}

pub(super) struct PendingSavedInstrumentLoad {
    pub(super) name: String,
    pub(super) source: String,
    pub(super) run_mode: CustomInstrumentRunMode,
    pub(super) target: SavedInstrumentLoadTarget,
    /// Preset dropped along with the instrument, applied after the load.
    pub(super) preset: Option<String>,
    pub(super) receiver: std::sync::mpsc::Receiver<Result<sequencer::lisp_host::CompileResult, String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SavedInstrumentLoadTarget {
    AddTrack {
        group_id: Option<u64>,
        /// Set when the drop landed on an empty drum-rack pad: the new track
        /// becomes that pad's member (docs/drum-rack-v2-spec.md, "Track
        /// budget" — lazy pads).
        pad_note: Option<i32>,
    },
    SwapTrack {
        track_id: TrackId,
        preserve_track_selection: bool,
    },
}

pub(super) enum SavedInstrumentLoadApply {
    Added { track: usize, group_id: Option<u64>, pad_note: Option<i32> },
    Swapped {
        track: usize,
        summary: InstrumentSlotResetSummary,
        preserve_track_selection: bool,
    },
}

pub(super) fn capture_instrument_swap_target(
    app: &app::App,
    track: usize,
    preserve_track_selection: bool,
) -> Result<SavedInstrumentLoadTarget, String> {
    match app.graph.track_instrument_types.get(track) {
        Some(InstrumentType::Custom) => {
            if app
                .graph
                .track_engine_ids
                .get(track)
                .and_then(|engine_id| *engine_id)
                .is_none()
            {
                return Err(format!("Custom track {} has no engine binding", track + 1));
            }
        }
        Some(InstrumentType::Empty | InstrumentType::Sampler | InstrumentType::Rack) => {}
        Some(other) => {
            return Err(format!(
                "Track {} has instrument type {other:?}, which cannot be replaced",
                track + 1
            ));
        }
        None => return Err(format!("Track {} does not exist", track + 1)),
    }
    let track_id = app
        .track_registry
        .id_at(track)
        .ok_or_else(|| format!("Track {} has no stable identity", track + 1))?;
    Ok(SavedInstrumentLoadTarget::SwapTrack {
        track_id,
        preserve_track_selection,
    })
}

pub(super) fn resolve_instrument_swap_target(
    app: &app::App,
    track_id: TrackId,
) -> Result<usize, String> {
    app.track_registry
        .index_of(track_id)
        .ok_or_else(|| "The instrument swap target was removed while loading".to_string())
}

pub(super) fn try_apply_cached_saved_instrument(
    app: &mut app::App,
    target: SavedInstrumentLoadTarget,
    name: &str,
    source: &str,
    run_mode: CustomInstrumentRunMode,
) -> Option<Result<SavedInstrumentLoadApply, String>> {
    match target {
        SavedInstrumentLoadTarget::AddTrack { group_id, pad_note } => app
            .try_add_cached_saved_instrument_track_sync(name, source, run_mode)
            .map(|result| {
                result.map(|track| SavedInstrumentLoadApply::Added { track, group_id, pad_note })
            }),
        SavedInstrumentLoadTarget::SwapTrack {
            track_id,
            preserve_track_selection,
        } => {
            let track = match resolve_instrument_swap_target(app, track_id) {
                Ok(track) => track,
                Err(error) => return Some(Err(error)),
            };
            app.try_swap_track_to_cached_saved_instrument_sync(track, name, source, run_mode)
                .map(|result| result.map(|summary| SavedInstrumentLoadApply::Swapped {
                    track,
                    summary,
                    preserve_track_selection,
                }))
        }
    }
}

pub(super) fn apply_compiled_saved_instrument(
    app: &mut app::App,
    target: SavedInstrumentLoadTarget,
    name: &str,
    source: &str,
    run_mode: CustomInstrumentRunMode,
    result: sequencer::lisp_host::CompileResult,
) -> Result<SavedInstrumentLoadApply, String> {
    match target {
        SavedInstrumentLoadTarget::AddTrack { group_id, pad_note } => app
            .add_compiled_saved_instrument_track_sync(name, source, run_mode, result)
            .map(|track| SavedInstrumentLoadApply::Added { track, group_id, pad_note }),
        SavedInstrumentLoadTarget::SwapTrack {
            track_id,
            preserve_track_selection,
        } => {
            let track = resolve_instrument_swap_target(app, track_id)?;
            app.swap_track_to_compiled_saved_instrument_sync(track, name, source, run_mode, result)
                .map(|summary| SavedInstrumentLoadApply::Swapped {
                    track,
                    summary,
                    preserve_track_selection,
                })
        }
    }
}

pub(super) struct PendingKeyLockAudition {
    pub(super) track: usize,
    pub(super) transpose: f32,
    pub(super) release_at: Instant,
}

pub(super) const KEY_LOCK_AUDITION_DURATION: Duration = Duration::from_millis(220);
/// A held audition (`audition-track-note`) normally ends on its release; this
/// only bounds one whose release never arrives.
pub(super) const HELD_AUDITION_SAFETY_RELEASE: Duration = Duration::from_secs(8);

pub(super) fn send_keyboard_note_off(
    keyboard_tx: &std::sync::mpsc::Sender<sequencer::sequencer::LiveInputEvent>,
    track: usize,
    transpose: f32,
) {
    let _ = keyboard_tx.send(sequencer::sequencer::LiveInputEvent::Note(KeyboardTrigger {
        generation: 0,
                source: None,
        track,
        transpose,
        velocity: 0.0,
        note_off: true,
        variant: 0,
    }));
}

pub(super) fn release_due_key_lock_auditions(
    pending: &mut Vec<PendingKeyLockAudition>,
    keyboard_tx: &std::sync::mpsc::Sender<sequencer::sequencer::LiveInputEvent>,
    now: Instant,
) {
    let mut idx = 0;
    while idx < pending.len() {
        if pending[idx].release_at <= now {
            let audition = pending.swap_remove(idx);
            send_keyboard_note_off(keyboard_tx, audition.track, audition.transpose);
        } else {
            idx += 1;
        }
    }
}

pub(super) fn release_matching_key_lock_auditions(
    pending: &mut Vec<PendingKeyLockAudition>,
    keyboard_tx: &std::sync::mpsc::Sender<sequencer::sequencer::LiveInputEvent>,
    track: usize,
    transpose: f32,
) {
    let mut idx = 0;
    while idx < pending.len() {
        let audition = &pending[idx];
        if audition.track == track && (audition.transpose - transpose).abs() < 0.01 {
            let audition = pending.swap_remove(idx);
            send_keyboard_note_off(keyboard_tx, audition.track, audition.transpose);
        } else {
            idx += 1;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum EffectEditTarget {
    Track { track: usize, slot: usize },
    Bus { bus: usize, slot: usize },
}

#[derive(Debug, Clone)]
pub(super) enum EffectEditMode {
    EditExisting { persisted_source: String },
    CreateDraft { temp_dir: PathBuf },
}

#[derive(Debug, Clone)]
pub(super) struct EffectEditSession {
    pub(super) name: String,
    pub(super) path: PathBuf,
    pub(super) buffer_name: String,
    pub(super) target: EffectEditTarget,
    pub(super) last_valid_source: String,
    pub(super) last_valid_layout: Option<String>,
    pub(super) visible_revision_valid: bool,
    pub(super) preview_generation: u64,
    pub(super) surface: EditorSurface,
    /// Set while the Code surface shows a patch switched away from.
    pub(super) ejected_patch: Option<EjectedPatch>,
    pub(super) mode: EffectEditMode,
    /// `Some` only for drafts produced by forking a live edit session.
    pub(super) fork_restore: Option<ForkRestore>,
    /// Like the instrument session's: where Save writes once a draft was
    /// saved from the toolbar, and that draft's dir, deleted on close.
    pub(super) save_path: Option<PathBuf>,
    pub(super) saved_draft_dir: Option<PathBuf>,
    /// Unsaved custom `ui.lisp` authored live in this session (via Agent Pane
    /// `edit_ui`). Persisted beside `dsp.lisp` on Save, discarded on Cancel.
    pub(super) staged_ui_source: Option<String>,
}

impl EffectEditSession {
    pub(super) fn begin_edit_existing(
        name: String,
        path: PathBuf,
        buffer_name: String,
        target: EffectEditTarget,
        persisted_source: String,
        surface: EditorSurface,
    ) -> Self {
        Self {
            name,
            path,
            buffer_name,
            target,
            last_valid_source: persisted_source.clone(),
            last_valid_layout: None,
            visible_revision_valid: true,
            preview_generation: 0,
            surface,
            mode: EffectEditMode::EditExisting { persisted_source },
            fork_restore: None,
            ejected_patch: None,
            save_path: None,
            saved_draft_dir: None,
            staged_ui_source: None,
        }
    }

    pub(super) fn begin_create_draft(
        name: String,
        path: PathBuf,
        buffer_name: String,
        target: EffectEditTarget,
        source: String,
        temp_dir: PathBuf,
        surface: EditorSurface,
    ) -> Self {
        Self {
            name,
            path,
            buffer_name,
            target,
            last_valid_source: source,
            last_valid_layout: None,
            visible_revision_valid: true,
            preview_generation: 0,
            surface,
            mode: EffectEditMode::CreateDraft { temp_dir },
            fork_restore: None,
            ejected_patch: None,
            save_path: None,
            saved_draft_dir: None,
            staged_ui_source: None,
        }
    }
}

pub(super) struct PendingEffectPreview {
    pub(super) generation: u64,
    /// Layout changes made after this revision was submitted win on completion.
    pub(super) layout: Option<String>,
    pub(super) receiver: std::sync::mpsc::Receiver<PreviewCompileOutcome>,
}

pub(super) enum PreviewSource {
    Source { source: String, compile_source: String, layout: Option<String> },
    Patch(eseqlisp::widget_render::patcher::PatcherPreviewRequest),
}

pub(super) struct CompiledPreview {
    pub(super) source: String,
    pub(super) layout: Option<String>,
    pub(super) result: sequencer::lisp_host::CompileResult,
}

/// What the preview worker sends back: the compile result plus, for a patcher
/// revision, the compiler's binding shapes for the patch editor
/// (docs/patcher-tensor-cables-spec.md §4).
pub(super) struct PreviewCompileOutcome {
    pub(super) result: Result<CompiledPreview, String>,
    /// `None` when the revision is not a patcher emission or the compiler
    /// reported nothing (it never ran, crashed, or predates shape reports);
    /// the patcher then keeps showing the previous result.
    pub(super) shapes: Option<PreviewCompileShapes>,
}

pub(super) struct PreviewCompileShapes {
    pub(super) bindings: eseqlisp::widget_render::patcher::PatcherEmissionBindings,
    pub(super) shapes: sequencer::lisp_host::DGenBindingShapes,
    pub(super) failed: Option<eseqlisp::widget_render::patcher::FailedForm>,
}

impl PreviewCompileShapes {
    /// Hand the result to the patcher editing `path` (UI thread).
    pub(super) fn publish(self, path: &Path) {
        eseqlisp::widget_render::patcher::set_compile_shapes_for_path(
            path, &self.bindings, self.shapes, self.failed,
        );
    }
}

/// Publish a completed preview's shapes for the session's patcher.
pub(super) fn publish_preview_shapes(shapes: Option<PreviewCompileShapes>, path: &Path) {
    if let Some(shapes) = shapes {
        shapes.publish(path);
    }
}

pub(super) fn preview_source_from_payload(
    editor: &Editor,
    payload: &Value,
    path: &Path,
) -> Result<PreviewSource, String> {
    if extract_string_from_payload(payload, "status").as_deref() == Some("changed") {
        if extract_string_from_payload(payload, "path").as_deref() != path.to_str() {
            return Err("Patch preview belongs to a different editor session".to_string());
        }
        return editor.capture_patcher_preview_request(path).map(PreviewSource::Patch);
    }
    let source = extract_string_from_payload(payload, "source")
        .ok_or_else(|| "Patch preview did not include emitted source".to_string())?;
    let compile_source = extract_string_from_payload(payload, "compile-source")
        .unwrap_or_else(|| source.clone());
    Ok(PreviewSource::Source {
        source, compile_source, layout: extract_string_from_payload(payload, "layout"),
    })
}

/// Source regeneration, layout serialization, library materialization and
/// native compilation all run in the same worker. Only immutable snapshots
/// cross into it; the UI still owns generation checks and engine installation.
pub(super) fn spawn_preview_compile(
    input: PreviewSource,
    sample_rate: u32,
    asset_base: Option<PathBuf>,
    intent: eseqlisp::widget_render::patcher::PatcherIntent,
) -> std::sync::mpsc::Receiver<PreviewCompileOutcome> {
    let (tx, rx) = std::sync::mpsc::channel();
    let worker_tx = tx.clone();
    let spawn = std::thread::Builder::new()
        .name("patch-preview".to_string())
        .stack_size(sequencer::REQUIRED_THREAD_STACK_SIZE)
        .spawn(move || {
            let mut bindings = None;
            let mut compile_source_for_report = None;
            let result = (|| {
                let (source, compile_source, layout) = match input {
                    PreviewSource::Source { source, compile_source, layout } =>
                        (source, compile_source, layout),
                    PreviewSource::Patch(request) => {
                        let prepared = request.prepare()?;
                        bindings = Some(prepared.bindings);
                        (prepared.source, prepared.compile_source, Some(prepared.layout))
                    }
                };
                use eseqlisp::widget_render::patcher::PatcherIntent;
                use sequencer::lisp_host::{DGenCompileKind, DGenSourceOrigin};
                let (kind, compiled) = match intent {
                    PatcherIntent::Instrument => (
                        DGenCompileKind::Instrument,
                        sequencer::lisp_host::compile_and_load_instrument_with_origin(
                            &compile_source, sample_rate, asset_base.as_deref(),
                            DGenSourceOrigin::Draft,
                        ),
                    ),
                    PatcherIntent::Effect => (
                        DGenCompileKind::Effect,
                        sequencer::lisp_host::compile_and_load_with_origin(
                            &compile_source, sample_rate, asset_base.as_deref(),
                            DGenSourceOrigin::Draft,
                        ),
                    ),
                };
                if compiled.is_err() {
                    compile_source_for_report = Some((kind, compile_source));
                }
                let result = compiled?;
                Ok(CompiledPreview { source, layout, result })
            })();
            let shapes = bindings.and_then(|bindings| match &result {
                Ok(compiled) => Some(PreviewCompileShapes {
                    bindings,
                    shapes: compiled.result.manifest.binding_shapes.clone(),
                    failed: None,
                }),
                Err(_) => {
                    let (kind, compile_source) = compile_source_for_report?;
                    let report = sequencer::lisp_host::dgen_compile_failure_report(
                        kind, &compile_source, sample_rate,
                    )?;
                    Some(PreviewCompileShapes {
                        bindings,
                        shapes: report.binding_shapes,
                        failed: report.failed_form,
                    })
                }
            });
            let _ = worker_tx.send(PreviewCompileOutcome { result, shapes });
        });
    if let Err(error) = spawn {
        let _ = tx.send(PreviewCompileOutcome {
            result: Err(format!("Failed to start patch preview worker: {error}")),
            shapes: None,
        });
    }
    rx
}

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn deferred_instrument_and_effect_previews_compile_from_visible_editor_snapshots() {
        use eseqlisp::widget_render::patcher::PatcherIntent;
        let dir = tempfile::tempdir().unwrap();
        for (label, intent) in [
            ("instrument", PatcherIntent::Instrument),
            ("effect", PatcherIntent::Effect),
        ] {
            let path = dir.path().join(format!("{label}.lisp"));
            std::fs::write(&path, "(def signal (* (in 1) 0.5))\n(out signal 1)").unwrap();
            let mut editor = Editor::new(Runtime::new(), eseqlisp::editor::EditorConfig::default());
            editor.set_layout_viewport(80, 30);
            let escaped = escape_lisp_string(&path.to_string_lossy());
            editor.runtime_mut().eval_str(&format!(
                "(effect-buffer \"*preview*\" (patcher :intent :{label} \
                 :deferred-preview true :width :fill :height :fill :path \"{escaped}\"))",
            )).unwrap();
            editor.refresh_runtime_side_effects();
            let id = editor.buffers.iter().find(|buffer| buffer.name == "*preview*").unwrap().id;
            editor.set_active_buffer(id);
            editor.update_tile_rects(80, 30);
            editor.sync_layout_to_active_leaf();
            let payload = editor.runtime_mut().eval_str(&format!(
                "(dict :status :changed :path \"{escaped}\")",
            )).unwrap().unwrap();
            let input = preview_source_from_payload(&editor, &payload, &path).unwrap();
            assert!(matches!(input, PreviewSource::Patch(_)));
            let receiver = spawn_preview_compile(input, 44_100, Some(dir.path().to_path_buf()), intent);
            // The VM remains exclusively owned and usable by the UI while the
            // worker prepares and compiles its independent revision.
            editor.runtime_mut().eval_str("(def still-responsive 42)").unwrap();
            let outcome = receiver.recv_timeout(Duration::from_secs(30)).unwrap();
            assert!(outcome.shapes.is_some(), "a patcher revision reports its compile shapes");
            let compiled = outcome.result.unwrap();
            assert!(compiled.source.contains("0.5"));
            assert!(compiled.layout.is_some());
            assert_eq!(compiled.result.manifest.n_outputs, 1);
            assert_eq!(std::fs::read_to_string(&path).unwrap(),
                "(def signal (* (in 1) 0.5))\n(out signal 1)", "preview must not save the source");
            assert!(preview_source_from_payload(&editor, &payload, &dir.path().join("another.lisp")).is_err());
        }
    }

    /// A failing patch preview locates its error at the node (opt-in: needs a
    /// shape-reporting compiler in `ESEQ_DGENLISP_TOOL`).
    #[test]
    fn failed_patch_preview_marks_the_failed_node_with_the_shape_reporting_compiler() {
        use eseqlisp::widget_render::patcher::{self, PatcherIntent};
        if !std::env::var_os("ESEQ_DGENLISP_TOOL").is_some_and(|tool| Path::new(&tool).exists()) {
            eprintln!("skipping: ESEQ_DGENLISP_TOOL not set");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("effect.lisp");
        std::fs::write(
            &path,
            "(def lanes (iota 8))\n(def ph (phasor (* lanes 110)))\n\
             (def bad (reshape ph 4))\n(out (sum bad) 1)\n(out (in 1) 2)",
        )
        .unwrap();
        let mut editor = Editor::new(Runtime::new(), eseqlisp::editor::EditorConfig::default());
        editor.set_layout_viewport(80, 30);
        let escaped = escape_lisp_string(&path.to_string_lossy());
        editor.runtime_mut().eval_str(&format!(
            "(effect-buffer \"*preview*\" (patcher :intent :effect \
             :deferred-preview true :width :fill :height :fill :path \"{escaped}\"))",
        )).unwrap();
        editor.refresh_runtime_side_effects();
        let id = editor.buffers.iter().find(|buffer| buffer.name == "*preview*").unwrap().id;
        editor.set_active_buffer(id);
        editor.update_tile_rects(80, 30);
        editor.sync_layout_to_active_leaf();
        let payload = editor.runtime_mut().eval_str(&format!(
            "(dict :status :changed :path \"{escaped}\")",
        )).unwrap().unwrap();
        let input = preview_source_from_payload(&editor, &payload, &path).unwrap();
        let outcome = spawn_preview_compile(input, 44_100, None, PatcherIntent::Effect)
            .recv_timeout(Duration::from_secs(60))
            .unwrap();
        assert!(outcome.result.is_err(), "reshape without @shape must fail");
        publish_preview_shapes(outcome.shapes, &path);
        let failed = patcher::failed_compile_node(&path, None).expect("failed node located");
        assert_eq!(failed.node_id, "bad");
        assert_eq!(
            patcher::node_output_shape(&path, "ph").map(|shape| shape.shape),
            Some(vec![8]),
            "shapes before the error survive"
        );
        assert_eq!(patcher::node_output_shape(&path, "bad"), None);
    }
}

/// Host-authored source changes use the same worker and generation discipline
/// as interactive patch edits and the code editor's explicit Eval command.
pub(super) fn queue_instrument_preview_compile(
    session: &mut InstrumentEditSession,
    pending: &mut Option<PendingInstrumentPreview>,
    source: String,
    sample_rate: u32,
) {
    session.preview_generation = session.preview_generation.wrapping_add(1);
    session.visible_revision_valid = false;
    *pending = Some(PendingInstrumentPreview {
        generation: session.preview_generation,
        layout: None,
        receiver: spawn_preview_compile(
            PreviewSource::Source { compile_source: source.clone(), source, layout: None },
            sample_rate, session.path.parent().map(Path::to_path_buf),
            eseqlisp::widget_render::patcher::PatcherIntent::Instrument,
        ),
    });
}

pub(super) fn queue_effect_preview_compile(
    session: &mut EffectEditSession,
    pending: &mut Option<PendingEffectPreview>,
    source: String,
    sample_rate: u32,
) {
    session.preview_generation = session.preview_generation.wrapping_add(1);
    session.visible_revision_valid = false;
    *pending = Some(PendingEffectPreview {
        generation: session.preview_generation,
        layout: None,
        receiver: spawn_preview_compile(
            PreviewSource::Source { compile_source: source.clone(), source, layout: None },
            sample_rate, session.path.parent().map(Path::to_path_buf),
            eseqlisp::widget_render::patcher::PatcherIntent::Effect,
        ),
    });
}

pub(super) fn editor_macro_action_strings(
    action: Option<&eseqlisp::widget_render::patcher::ActiveMacroLibraryAction>,
) -> (String, String) {
    let Some(action) = action else {
        return (String::new(), String::new());
    };
    let action_name = match action.kind {
        eseqlisp::widget_render::patcher::MacroLibraryActionKind::SaveToLibrary => {
            "save-to-library"
        }
        eseqlisp::widget_render::patcher::MacroLibraryActionKind::Fork => "fork",
    };
    (action.macro_name.clone(), action_name.to_string())
}

/// Everything the macro-action query reads: which session is open, its last
/// valid source (and whether that revision is usable), and the macro view the
/// patcher has open. Diffing this gates the *query*; diffing the resulting
/// strings only gated the publish, so the lookup ran on every reactive tick.
pub(super) fn editor_macro_action_fingerprint(sessions: &EditSessionState) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    let instrument = sessions.instrument_edit_session.as_ref().map(|session| {
        (
            session.path.as_path(),
            session.last_valid_source.as_str(),
            session.visible_revision_valid,
        )
    });
    let effect = sessions.effect_edit_session.as_ref().map(|session| {
        (
            session.path.as_path(),
            session.last_valid_source.as_str(),
            session.visible_revision_valid,
        )
    });
    for session in [instrument, effect] {
        session.hash(&mut hasher);
        session
            .map(|(path, _, _)| eseqlisp::widget_render::patcher::active_macro_view_for_path(path))
            .hash(&mut hasher);
    }
    hasher.finish()
}

pub(super) fn active_instrument_editor_macro_action(
    session: &InstrumentEditSession,
) -> Option<eseqlisp::widget_render::patcher::ActiveMacroLibraryAction> {
    if !session.visible_revision_valid {
        return None;
    }
    match eseqlisp::widget_render::patcher::active_macro_library_action_for_path(
        &session.path,
        &session.last_valid_source,
        eseqlisp::widget_render::patcher::PatcherIntent::Instrument,
    ) {
        Ok(action) => action,
        Err(error) => {
            eprintln!(
                "[editor macro-library-action query failed] path={} intent=instrument error={error}",
                session.path.display()
            );
            None
        }
    }
}

pub(super) fn active_effect_editor_macro_action(
    session: &EffectEditSession,
) -> Option<eseqlisp::widget_render::patcher::ActiveMacroLibraryAction> {
    if !session.visible_revision_valid {
        return None;
    }
    match eseqlisp::widget_render::patcher::active_macro_library_action_for_path(
        &session.path,
        &session.last_valid_source,
        eseqlisp::widget_render::patcher::PatcherIntent::Effect,
    ) {
        Ok(action) => action,
        Err(error) => {
            eprintln!(
                "[editor macro-library-action query failed] path={} intent=effect error={error}",
                session.path.display()
            );
            None
        }
    }
}

pub(super) fn apply_active_instrument_editor_macro_action(
    session: &mut InstrumentEditSession,
) -> Result<Option<eseqlisp::widget_render::patcher::MacroLibraryActionResult>, String> {
    if !session.visible_revision_valid {
        return Err("Cannot save macro: the current patch has errors".to_string());
    }
    if active_instrument_editor_macro_action(session).is_none() {
        return Ok(None);
    }
    let result = eseqlisp::widget_render::patcher::apply_active_macro_library_action_for_path(
        &session.path,
        &session.last_valid_source,
        session.last_valid_layout.as_deref(),
        eseqlisp::widget_render::patcher::PatcherIntent::Instrument,
    )?;
    std::fs::write(&session.path, &result.source)
        .map_err(|error| format!("Failed to save patch source after macro action: {error}"))?;
    write_patcher_layout_sidecar(&session.path, &result.layout)
        .map_err(|error| format!("Failed to save patch layout after macro action: {error}"))?;
    session.last_valid_source = result.source.clone();
    session.last_valid_layout = Some(result.layout.clone());
    eseqlisp::widget_render::patcher::reload_patcher_macro_view_for_path(
        &session.path,
        result.macro_name.clone(),
    );
    Ok(Some(result))
}

pub(super) fn apply_active_effect_editor_macro_action(
    session: &mut EffectEditSession,
) -> Result<Option<eseqlisp::widget_render::patcher::MacroLibraryActionResult>, String> {
    if !session.visible_revision_valid {
        return Err("Cannot save macro: the current patch has errors".to_string());
    }
    if active_effect_editor_macro_action(session).is_none() {
        return Ok(None);
    }
    let result = eseqlisp::widget_render::patcher::apply_active_macro_library_action_for_path(
        &session.path,
        &session.last_valid_source,
        session.last_valid_layout.as_deref(),
        eseqlisp::widget_render::patcher::PatcherIntent::Effect,
    )?;
    std::fs::write(&session.path, &result.source)
        .map_err(|error| format!("Failed to save patch source after macro action: {error}"))?;
    write_patcher_layout_sidecar(&session.path, &result.layout)
        .map_err(|error| format!("Failed to save patch layout after macro action: {error}"))?;
    session.last_valid_source = result.source.clone();
    session.last_valid_layout = Some(result.layout.clone());
    eseqlisp::widget_render::patcher::reload_patcher_macro_view_for_path(
        &session.path,
        result.macro_name.clone(),
    );
    Ok(Some(result))
}

pub(super) fn macro_library_action_status(
    result: &eseqlisp::widget_render::patcher::MacroLibraryActionResult,
) -> String {
    match result.kind {
        eseqlisp::widget_render::patcher::MacroLibraryActionKind::SaveToLibrary => {
            format!("Saved macro '{}' to library", result.macro_name)
        }
        eseqlisp::widget_render::patcher::MacroLibraryActionKind::Fork => {
            format!("Forked macro '{}' into current patch", result.macro_name)
        }
    }
}

pub(super) fn flush_staged_instrument_library_macro_edits(
    session: &InstrumentEditSession,
) -> Result<Vec<String>, String> {
    eseqlisp::widget_render::patcher::flush_staged_library_macro_edits_for_path(
        &session.path,
        &session.last_valid_source,
        session.last_valid_layout.as_deref(),
        eseqlisp::widget_render::patcher::PatcherIntent::Instrument,
    )
}

pub(super) fn flush_staged_effect_library_macro_edits(
    session: &EffectEditSession,
) -> Result<Vec<String>, String> {
    eseqlisp::widget_render::patcher::flush_staged_library_macro_edits_for_path(
        &session.path,
        &session.last_valid_source,
        session.last_valid_layout.as_deref(),
        eseqlisp::widget_render::patcher::PatcherIntent::Effect,
    )
}

pub(super) fn staged_library_macro_flush_status(macros: &[String]) -> Option<String> {
    if macros.is_empty() {
        None
    } else {
        Some(format!("Saved library macro edits: {}", macros.join(", ")))
    }
}

pub(super) struct PendingEffectCancelRestore {
    pub(super) session: EffectEditSession,
    /// Draft dir of a `fork-editor-session` draft being cancelled — see
    /// [`PendingInstrumentCancelRestore::fork_draft_dir`].
    pub(super) fork_draft_dir: Option<PathBuf>,
    pub(super) receiver: std::sync::mpsc::Receiver<Result<sequencer::lisp_host::CompileResult, String>>,
}

/// One Jev suggestion request in flight for a patcher widget. The fingerprint
/// lets the widget drop an answer whose selection or patch has moved on.
pub(super) struct PendingJevSuggestion {
    pub(super) key: u64,
    pub(super) fingerprint: u64,
    pub(super) receiver: std::sync::mpsc::Receiver<Result<serde_json::Value, String>>,
}

/// How long a patcher's Jev request must stay the newest one before it is
/// sent. Clicking through nodes queues one per node; only the node the
/// selection settles on costs a System One call.
pub(super) const JEV_REQUEST_DEBOUNCE: Duration = Duration::from_millis(350);

/// A Jev request the render pass queued, held until it survives the debounce.
pub(super) struct QueuedJevSuggestion {
    pub(super) queued_at: Instant,
    pub(super) request: eseqlisp::widget_render::patcher::JevSuggestionRequest,
}

/// Queue fresh requests, one per widget key (a newer one replaces an older one
/// still waiting), and return the ones that have held for the debounce and are
/// still what their widget is waiting on. Requests the widget stopped wanting
/// (selection moved on or cleared) are dropped unsent.
pub(super) fn take_due_jev_requests(
    queued: &mut Vec<QueuedJevSuggestion>,
    fresh: Vec<eseqlisp::widget_render::patcher::JevSuggestionRequest>,
    now: Instant,
    wanted: impl Fn(u64, u64) -> bool,
) -> Vec<eseqlisp::widget_render::patcher::JevSuggestionRequest> {
    for request in fresh {
        queued.retain(|entry| entry.request.key != request.key);
        queued.push(QueuedJevSuggestion {
            queued_at: now,
            request,
        });
    }
    let mut due = Vec::new();
    let mut index = 0;
    while index < queued.len() {
        let entry = &queued[index];
        if !wanted(entry.request.key, entry.request.fingerprint) {
            queued.remove(index);
        } else if now.saturating_duration_since(entry.queued_at) >= JEV_REQUEST_DEBOUNCE {
            due.push(queued.remove(index).request);
        } else {
            index += 1;
        }
    }
    due
}

pub(super) struct PendingAgenticBubble {
    pub(super) path: PathBuf,
    pub(super) intent: eseqlisp::widget_render::patcher::PatcherIntent,
    pub(super) bubble_id: String,
    pub(super) generation: u64,
    pub(super) receiver: std::sync::mpsc::Receiver<
        Result<sequencer::agent::agentic_bubble::AgenticBubbleOutput, String>,
    >,
}

/// Sidebar facts scanned from a patch source: top-level
/// `(defmacro name (params...) body...)` forms (with the head symbols each
/// body calls, for nesting), `(use-defmacro name)` library imports, head
/// symbols called directly in the root patch body, and `(param ...)`
/// declarations in the root patch body.
pub(super) struct PatchMacroScan {
    /// (name, params, called head symbols in definition order, deduped)
    pub(super) locals: Vec<(String, Vec<String>, Vec<String>)>,
    pub(super) imports: Vec<String>,
    pub(super) root_calls: Vec<String>,
    pub(super) params: Vec<crate::presented::EditorParam>,
}

fn collect_call_head_symbols(expr: &Expression, seen: &mut Vec<String>) {
    let Expression::List(items) = expr else {
        return;
    };
    if let Some(Expression::Symbol(head)) = items.first() {
        if !seen.contains(head) {
            seen.push(head.clone());
        }
    }
    for item in items {
        collect_call_head_symbols(item, seen);
    }
}

fn format_param_attr_value(expr: &Expression) -> Option<String> {
    match expr {
        Expression::Number(n) => {
            if n.is_finite() && n.fract() == 0.0 && n.abs() < 1e9 {
                Some(format!("{}", *n as i64))
            } else {
                Some(format!("{n}"))
            }
        }
        Expression::Symbol(s) | Expression::String(s) | Expression::Keyword(s) => Some(s.clone()),
        _ => None,
    }
}

fn format_param_detail(param: &crate::presented::EditorParam) -> String {
    let range = match (param.min.is_empty(), param.max.is_empty()) {
        (false, false) => format!("{}..{}", param.min, param.max),
        _ if !param.default.is_empty() => param.default.clone(),
        _ => String::new(),
    };
    if !range.is_empty() {
        if param.unit.is_empty() {
            range
        } else {
            format!("{range} {}", param.unit)
        }
    } else if !param.unit.is_empty() {
        param.unit.clone()
    } else if !param.role.is_empty() && param.role != param.name {
        param.role.clone()
    } else {
        String::new()
    }
}

fn parse_param_form(
    items: &[Expression],
    macro_name: &str,
) -> Option<crate::presented::EditorParam> {
    let [Expression::Symbol(head), Expression::Symbol(name), rest @ ..] = items else {
        return None;
    };
    if head != "param" {
        return None;
    }
    let mut param = crate::presented::EditorParam {
        name: name.clone(),
        macro_name: macro_name.to_string(),
        ..Default::default()
    };
    let mut i = 0;
    while i < rest.len() {
        if let Expression::Symbol(attr) = &rest[i] {
            if attr.starts_with('@') {
                if let Some(val_expr) = rest.get(i + 1) {
                    if !matches!(val_expr, Expression::Symbol(next) if next.starts_with('@')) {
                        if let Some(val) = format_param_attr_value(val_expr) {
                            match attr.as_str() {
                                "@group" => param.group = val,
                                "@default" => param.default = val,
                                "@min" => param.min = val,
                                "@max" => param.max = val,
                                "@unit" => param.unit = val,
                                "@env" => param.env = val,
                                "@role" => param.role = val,
                                "@mod" => param.modulatable = val == "true" || val == "1",
                                _ => {}
                            }
                        }
                        i += 2;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    param.detail = format_param_detail(&param);
    Some(param)
}

fn collect_params_in_expr(
    expr: &Expression,
    macro_name: &str,
    seen: &mut Vec<String>,
    out: &mut Vec<crate::presented::EditorParam>,
) {
    let Expression::List(items) = expr else {
        return;
    };
    if let Some(param) = parse_param_form(items, macro_name) {
        if !seen.contains(&param.name) {
            seen.push(param.name.clone());
            out.push(param);
        }
        return;
    }
    for item in items {
        collect_params_in_expr(item, macro_name, seen, out);
    }
}

pub(super) fn scan_patch_macro_source(source: &str) -> PatchMacroScan {
    let mut scan = PatchMacroScan {
        locals: Vec::new(),
        imports: Vec::new(),
        root_calls: Vec::new(),
        params: Vec::new(),
    };
    let Ok(tokens) = Parser::new(source.to_string()).parse() else {
        return scan;
    };
    let Ok(exprs) = ASTParser::new(tokens).parse() else {
        return scan;
    };
    let mut seen_params = Vec::new();
    for expr in &exprs {
        let Expression::List(items) = expr else {
            continue;
        };
        match items.as_slice() {
            [
                Expression::Symbol(head),
                Expression::Symbol(name),
                Expression::List(params),
                body @ ..,
            ] if head == "defmacro" => {
                let params = params
                    .iter()
                    .filter_map(|param| match param {
                        Expression::Symbol(param) => Some(param.clone()),
                        _ => None,
                    })
                    .collect();
                let mut calls = Vec::new();
                for expr in body {
                    collect_call_head_symbols(expr, &mut calls);
                    collect_params_in_expr(expr, name, &mut seen_params, &mut scan.params);
                }
                calls.retain(|call| call != name);
                scan.locals.push((name.clone(), params, calls));
            }
            [Expression::Symbol(head), Expression::Symbol(name)] if head == "use-defmacro" => {
                scan.imports.push(name.clone());
            }
            _ => {
                collect_call_head_symbols(expr, &mut scan.root_calls);
                collect_params_in_expr(expr, "", &mut seen_params, &mut scan.params);
            }
        }
    }
    scan
}

/// The patch's own defmacros (name, params, calls), for the macro sidebar.
pub(super) fn patch_macro_sidebar(
    entries: Vec<(String, Vec<String>, Vec<String>)>,
    root_calls: &[String],
) -> Vec<crate::presented::EditorMacro> {
    (entries.into_iter())
        .map(|(name, params, calls)| crate::presented::EditorMacro {
            used_at_root: root_calls.contains(&name),
            name,
            params,
            calls,
            ..Default::default()
        })
        .collect()
}

/// The saved defmacro library, each marked used when the patch imports it
/// and `used_at_root` when called directly from the root patch body.
pub(super) fn library_macro_sidebar(
    entries: Vec<eseqlisp::widget_render::patcher::MacroLibrarySidebarEntry>,
    used: &[String],
    root_calls: &[String],
) -> Vec<crate::presented::EditorMacro> {
    (entries.into_iter())
        .map(|entry| crate::presented::EditorMacro {
            used: used.contains(&entry.name),
            used_at_root: root_calls.contains(&entry.name),
            name: entry.name,
            params: entry.params,
            calls: entry.imports,
            outputs: entry.outputs,
            summary: entry.summary.unwrap_or_default(),
            tags: entry.tags,
        })
        .collect()
}

/// The file-backed tensor assets the patch can use.
pub(super) fn asset_sidebar(
    entries: Vec<eseqlisp::widget_render::patcher::PatcherAssetSidebarEntry>,
) -> Vec<crate::presented::EditorAsset> {
    (entries.into_iter())
        .map(|entry| crate::presented::EditorAsset {
            reference: entry.reference,
            tier: entry.tier.to_string(),
            source_path: entry.source_path.to_string_lossy().into_owned(),
        })
        .collect()
}

pub(super) fn extract_macro_name_from_defmacro(source: &str) -> Option<String> {
    let tokens = Parser::new(source.to_string()).parse().ok()?;
    let exprs = ASTParser::new(tokens).parse().ok()?;
    let Expression::List(items) = exprs.first()? else {
        return None;
    };
    match items.as_slice() {
        [Expression::Symbol(head), Expression::Symbol(name), ..] if head == "defmacro" => {
            Some(name.clone())
        }
        _ => None,
    }
}

pub(super) fn instrument_patcher_buffer_source(buffer_name: &str, path: &Path) -> String {
    let buffer_name = escape_lisp_string(buffer_name);
    let path = escape_lisp_string(&path.to_string_lossy());
    format!(
        // The `M-x eseq.choose-model/choose-model` picker is mounted in the patcher's own
        // buffer rather than a sibling tile: a modal only receives pointer
        // input through the *active* tile's layout, and the patch editor's
        // canvas is the active tile. Closed, it has zero layout footprint.
        "(effect-buffer \"{buffer_name}\"\n  (v-stack :width :fill :height :fill\n    (eseq.choose-model/panel)\n    (eseq.patcher/context-menu-panel)\n    (patcher\n      :intent :instrument\n      :deferred-preview true\n      :width :fill\n      :height :fill\n      :flex 1\n      :path \"{path}\"\n      :agent-model (eseq.choose-model/current-label)\n      :on-focus-key (lambda (key text) (eseq.patcher/handle-focus-key key text))\n      :on-right-click (lambda (event) (eseq.patcher/open-context-menu event))\n      :on-change (lambda (event)\n        (if (= (get event :status) :agentic-choose-model)\n          (eseq.choose-model/open)\n          (host-command \"preview-instrument-patch\" event))))))\n"
    )
}

pub(super) fn instrument_code_buffer_name(name: &str) -> String {
    format!("*instrument-code:{name}*")
}

pub(super) fn effect_code_buffer_name(name: &str) -> String {
    format!("*effect-code:{name}*")
}

pub(super) fn effect_patcher_buffer_source(buffer_name: &str, path: &Path) -> String {
    let buffer_name = escape_lisp_string(buffer_name);
    let path = escape_lisp_string(&path.to_string_lossy());
    format!(
        // Mounted alongside the patcher for the same reason as the
        // instrument variant above.
        "(effect-buffer \"{buffer_name}\"\n  (v-stack :width :fill :height :fill\n    (eseq.choose-model/panel)\n    (eseq.patcher/context-menu-panel)\n    (patcher\n      :intent :effect\n      :deferred-preview true\n      :width :fill\n      :height :fill\n      :path \"{path}\"\n      :agent-model (eseq.choose-model/current-label)\n      :on-focus-key (lambda (key text) (eseq.patcher/handle-focus-key key text))\n      :on-right-click (lambda (event) (eseq.patcher/open-context-menu event))\n      :on-change (lambda (event)\n        (if (= (get event :status) :agentic-choose-model)\n          (eseq.choose-model/open)\n          (host-command \"preview-effect-patch\" event))))))\n"
    )
}

pub(super) const NEW_INSTRUMENT_DRAFT_NAME: &str = "new-instrument-draft/";
pub(super) const NEW_SEQUENCER_DRAFT_NAME: &str = "Sequencers/new-sequencer-draft/";
pub(super) const NEW_EFFECT_DRAFT_NAME: &str = "new-effect-draft/";

pub(super) const NEW_SEQUENCER_STARTER_DSP: &str = r#";; Pre-instrument Sequencer Device starter (docs/sequencer-devices-spec.md)
(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))

(param rate       @default 8.0 @min 0.5  @max 64.0 @unit hz @mod true @mod-mode additive)
(param pitch_step @default 2.0 @min -12  @max 12   @unit st @mod true @mod-mode additive)
(param decay      @default 0.35 @min 0.02 @max 2.0 @unit s  @mod true @mod-mode additive)

(make-history prev_ramp)
(make-history burst_env)
(make-history hit_count)

(def trig_on (gt trigger 0.5))
(def ramp (phasor (mod rate) trigger))
(def prev_r (read-history prev_ramp))
(def _wr (write-history prev_ramp ramp))

(def env_coef (exp (/ -6.907755 (* (max (mod decay) 0.005) (max samplerate 1.0)))))
(def env_next (gswitch trig_on 1.0 (* (read-history burst_env) env_coef)))
(def _we (write-history burst_env env_next))

(def wrapped (* (lt (- ramp prev_r) -0.5) (gt env_next 0.05)))
(def pulse (min (+ trig_on wrapped) 1.0))

(def hits_next (gswitch trig_on 0.0 (+ (read-history hit_count) wrapped)))
(def _wh (write-history hit_count hits_next))

(def note_st (* hits_next (mod pitch_step)))
(def vel_out (clip (* velocity (+ 0.25 (* 0.75 env_next))) 0.1 1.0))

(out pulse    1 @modulator 1 @name trig @role trigger)
(out note_st  2 @modulator 2 @name note @role note)
(out vel_out  3 @modulator 3 @name vel  @role velocity)
(out env_next 4 @modulator 4 @name env  @role mod)
"#;

pub(super) const NEW_INSTRUMENT_STARTER_DSP: &str = r#"(def gate (in 1 @name gate))
(def pitch (in 2 @name pitch))
(def velocity (in 3 @name velocity))
(def trigger (in 4 @name trigger))
(def clock (in 5 @name clock))
(def mod1 (in 6 @name mod1 @modulator 1))
(def mod2 (in 7 @name mod2 @modulator 2))
(def mod3 (in 8 @name mod3 @modulator 3))
(def mod4 (in 9 @name mod4 @modulator 4))

(param attack @group amp @env amp-env @role attack @default 5 @min 0 @max 1000 @unit ms)
(param decay @group amp @env amp-env @role decay @default 120 @min 1 @max 2000 @unit ms)
(param sustain @group amp @env amp-env @role sustain @default 0.8 @min 0 @max 1)
(param release @group amp @env amp-env @role release @default 180 @min 1 @max 5000 @unit ms)
(param gain @default 0.5 @min 0 @max 1 @mod true @mod-mode additive)

(def env (adsr gate trigger attack decay sustain release))
(def phase (phasor pitch))
(out (* phase env velocity (mod gain)) 1 @name audio)
"#;

pub(super) fn create_new_instrument_draft_dir() -> Result<PathBuf, String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("System clock is before UNIX epoch: {error}"))?
        .as_nanos();
    let dir = std::env::temp_dir()
        .join("eseq-instrument-drafts")
        .join(format!("draft-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to create draft instrument directory: {error}"))?;
    Ok(dir)
}

pub(super) fn create_new_effect_draft_dir() -> Result<PathBuf, String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("System clock is before UNIX epoch: {error}"))?
        .as_nanos();
    let dir = std::env::temp_dir()
        .join("eseq-effect-drafts")
        .join(format!("draft-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("Failed to create draft effect directory: {error}"))?;
    Ok(dir)
}

pub(super) fn instrument_run_mode_label(run_mode: CustomInstrumentRunMode) -> &'static str {
    match run_mode {
        CustomInstrumentRunMode::Instrument => "instrument",
        CustomInstrumentRunMode::FreePatch => "free_patch",
    }
}

/// A run mode by its label, case-insensitively.
pub(super) fn instrument_run_mode_from_label(label: &str) -> Option<CustomInstrumentRunMode> {
    CustomInstrumentRunMode::parse(&label.to_ascii_lowercase())
}

pub(super) fn show_instrument_patcher_layout_source(buffer_name: &str) -> String {
    let buffer_name = escape_lisp_string(buffer_name);
    format!("(eseq.seq-layout/apply-instrument-patcher-layout \"{buffer_name}\")")
}

pub(super) fn show_instrument_patcher_source_layout_source(
    patcher_buffer_name: &str,
    source_buffer_name: &str,
) -> String {
    let patcher_buffer_name = escape_lisp_string(patcher_buffer_name);
    let source_buffer_name = escape_lisp_string(source_buffer_name);
    format!(
        "(eseq.seq-layout/apply-instrument-patcher-source-layout \"{patcher_buffer_name}\" \"{source_buffer_name}\")"
    )
}

pub(super) fn restore_instrument_patcher_layout_source() -> &'static str {
    "(eseq.seq-panels/seq-restore-instrument-patcher-layout)"
}

pub(super) fn reset_instrument_patcher_state(path: &Path) {
    eseqlisp::widget_render::patcher::reset_patcher_state_for_path(
        path,
        eseqlisp::widget_render::patcher::PatcherIntent::Instrument,
    );
}

pub(super) fn reset_effect_patcher_state(path: &Path) {
    eseqlisp::widget_render::patcher::reset_patcher_state_for_path(
        path,
        eseqlisp::widget_render::patcher::PatcherIntent::Effect,
    );
}

/// After a Save wrote `saved_path`: when that is the file the patcher edits
/// (`patcher_path`), the saved source already holds every pending patcher
/// edit, so the patcher starts a fresh edit epoch on it. A save elsewhere (a
/// draft's home) leaves the patcher's file, and so its edits, as they were.
pub(super) fn rebase_patcher_after_save(patcher_path: &Path, saved_path: &Path) {
    if patcher_path == saved_path {
        eseqlisp::widget_render::patcher::rebase_patcher_state_on_saved_source_for_path(
            patcher_path,
        );
    }
}

pub(super) fn escape_lisp_string(value: &str) -> String {
    value
        .chars()
        .flat_map(|ch| match ch {
            '\\' => "\\\\".chars().collect::<Vec<_>>(),
            '"' => "\\\"".chars().collect::<Vec<_>>(),
            _ => vec![ch],
        })
        .collect()
}

pub(super) fn script_source_buffer_name(path: &Path) -> String {
    let key = path.to_string_lossy().replace('\\', "/").replace('/', ":");
    format!("*script:{key}*")
}

pub(super) fn open_script_source_buffer(editor: &mut Editor, path: &Path) -> Result<String, String> {
    if let Some(existing) = editor.buffers.iter().find(|buffer| {
        buffer
            .path
            .as_ref()
            .is_some_and(|existing| existing == path)
    }) {
        return Ok(existing.name.clone());
    }

    let internal_name = script_source_buffer_name(path);
    if let Some(existing) = editor
        .buffers
        .iter()
        .find(|buffer| buffer.name == internal_name)
    {
        if existing
            .path
            .as_ref()
            .is_some_and(|existing| existing == path)
        {
            return Ok(existing.name.clone());
        }
        editor.remove_buffer_by_name(&internal_name);
    }

    editor
        .create_file_buffer(path, BufferMode::ESeqLisp)
        .map_err(|error| {
            format!(
                "Failed to open script source '{}': {error:?}",
                path.display()
            )
        })?;
    let idx = editor
        .buffers
        .iter()
        .rposition(|buffer| {
            buffer
                .path
                .as_ref()
                .is_some_and(|existing| existing == path)
        })
        .ok_or_else(|| {
            format!(
                "Opened script source '{}' but no buffer was created",
                path.display()
            )
        })?;
    editor.buffers[idx].name = internal_name.clone();
    Ok(internal_name)
}

pub(super) fn register_script_source_tab(
    editor: &mut Editor,
    path: &Path,
    label: &str,
    source_path_for_project: &str,
) -> Result<String, String> {
    let buffer_name = open_script_source_buffer(editor, path)?;
    let label = escape_lisp_string(label);
    let buffer = escape_lisp_string(&buffer_name);
    let source_path = escape_lisp_string(source_path_for_project);
    let form = format!(
        "(eseq.seq-step-tabs/seq-register-script-step-sequencer-tab \"{label}\" \"{buffer}\" \"\" \"{source_path}\")"
    );
    editor
        .runtime_mut()
        .eval_str(&form)
        .map_err(|error| format!("Failed to register script source tab: {error:?}"))?;
    editor.refresh_runtime_side_effects();
    Ok(buffer_name)
}

pub(super) fn preserve_sample_browser_context_for_loaded_sample(editor: &mut Editor, path: &str) {
    let path = escape_lisp_string(path);
    if let Err(error) = editor
        .runtime_mut()
        .eval_str(&format!("(eseq.browser/mark-auditioned! \"{path}\")"))
    {
        eprintln!("sample browser: failed to mark browser-initiated sample load: {error:?}");
    }
}

pub(super) fn refresh_sample_browser_buffer(editor: &mut Editor) -> Result<(), String> {
    editor
        .runtime_mut()
        .eval_str("(eseq.browser/refresh-buffer)")
        .map_err(|error| format!("{error:?}"))?;
    editor.refresh_runtime_side_effects();
    editor.refresh_visible_layouts_for_buffer_named("*samples*");
    editor.mark_needs_redraw();
    Ok(())
}

impl ActiveDeleteTarget {
    pub(super) fn buffer_name(&self) -> &'static str {
        match self {
            ActiveDeleteTarget::MixerTrack { .. }
            | ActiveDeleteTarget::MixerTracks { .. }
            | ActiveDeleteTarget::MixerGroup { .. }
            | ActiveDeleteTarget::TrackPattern { .. }
            | ActiveDeleteTarget::TrackPatterns { .. }
            | ActiveDeleteTarget::ModRoute { .. } => "*mixer*",
            ActiveDeleteTarget::TrackSteps { .. } => "*sequencer*",
            ActiveDeleteTarget::FxEffect { .. }
            | ActiveDeleteTarget::RackEffect { .. }
            | ActiveDeleteTarget::RackSlot { .. }
            | ActiveDeleteTarget::SequencerDevice { .. } => "*fx*",
        }
    }
}

pub(super) fn should_clear_active_delete_target_for_buffer(
    target: Option<&ActiveDeleteTarget>,
    active_buffer_name: &str,
) -> bool {
    target.is_some_and(|target| target.buffer_name() != active_buffer_name)
}

pub(super) fn pull_shared_bus_state(
    app: &mut app::App,
    bus_state: &Arc<Mutex<Vec<app::BusChannelState>>>,
) -> bool {
    let latest = bus_state.lock().unwrap();
    if app.buses.len() != latest.len() {
        app.buses = latest.clone();
        return true;
    }

    let changed = app
        .buses
        .iter()
        .zip(latest.iter())
        .any(|(bus, latest_bus)| {
            bus.volume != latest_bus.volume
                || bus.mute != latest_bus.mute
                || bus.solo != latest_bus.solo
        });
    if !changed {
        return false;
    }

    for (bus, latest_bus) in app.buses.iter_mut().zip(latest.iter()) {
        bus.volume = latest_bus.volume;
        bus.mute = latest_bus.mute;
        bus.solo = latest_bus.solo;
    }
    true
}

/// Buffers registered as main-panel step tabs (`eseq.seq-step-tabs`): the
/// factory `*sequencer*` plus every custom sequencer view a script or
/// package registered. Read from the Lisp registry so a new view needs no
/// host edit to count as "the sequencer".
pub(super) fn registered_sequencer_view_buffers(editor: &Editor) -> Vec<String> {
    let mut names = vec!["*sequencer*".to_string()];
    // Read the authoritative registration data, not its presentation accessor.
    // Invoking Lisp also processes dirty effects and flushes widget trees; a
    // layout refresh's lookup must be a read-only operation.
    if let Some(Value::List(tabs)) = editor
        .runtime()
        .state_value("eseq.seq-step-tabs/seq-registered-step-tabs")
    {
        for tab in tabs {
            let tab = tab.borrow();
            let Value::List(fields) = &*tab else {
                continue;
            };
            let Some(buffer) = fields.get(1) else {
                continue;
            };
            let buffer = buffer.borrow();
            let Value::String(buffer) = &*buffer else {
                continue;
            };
            if !names.iter().any(|name| name == buffer) {
                names.push(buffer.clone());
            }
        }
    }
    names
}

pub(super) fn editor_has_visible_buffer(editor: &Editor, name: &str) -> bool {
    editor.tile_root.leaf_ids().into_iter().any(|tile_id| {
        editor
            .tile_root
            .find_leaf(tile_id)
            .and_then(|leaf| editor.buffers.get(leaf.buffer_idx))
            .is_some_and(|buffer| buffer.name == name && buffer.view_mode != ViewMode::TextOnly)
    })
}

/// `*patch-mixer*` (the reduced strip in the patch editor) renders the same
/// meter/strip bindings as `*mixer*`, so anything gated on mixer visibility
/// must treat either buffer as "the mixer is on screen".
pub(super) fn editor_has_visible_mixer_buffer(editor: &Editor) -> bool {
    editor_has_visible_buffer(editor, "*mixer*")
        || editor_has_visible_buffer(editor, "*patch-mixer*")
}

pub(super) fn refresh_visible_mixer_layouts(editor: &mut Editor) {
    editor.refresh_visible_layouts_for_buffer_named("*mixer*");
    editor.refresh_visible_layouts_for_buffer_named("*patch-mixer*");
}

pub(super) fn reconciled_track_index(
    stored_track: usize,
    cursor_track: usize,
    track_count: usize,
) -> Option<usize> {
    if track_count == 0 {
        return None;
    }
    if stored_track < track_count {
        Some(stored_track)
    } else if cursor_track < track_count {
        Some(cursor_track)
    } else {
        Some(track_count - 1)
    }
}

pub(super) fn current_track_for_app(app: &mut app::App, current_track: &Arc<AtomicUsize>) -> Option<usize> {
    let track = reconciled_track_index(
        current_track.load(Ordering::Relaxed),
        app.ui.cursor_track,
        app.tracks.len(),
    )?;
    if current_track.load(Ordering::Relaxed) != track {
        current_track.store(track, Ordering::Relaxed);
    }
    app.ui.cursor_track = track;
    Some(track)
}

/// Stable key of a track's row in the `*sequencer*` grid. Must match the
/// `(str "sequencer-track-" t.tid)` subtree keys in content/ui/sequencer.lisp,
/// where `tid` is the track registry id (host_kinds/tracks.rs), not the pan
/// node id the rows were keyed by before the kinds port.
pub(super) fn sequencer_track_row_key(app: &app::App, track: usize) -> Option<String> {
    let track_id = app.track_registry.id_at(track)?;
    Some(format!("sequencer-track-{}", track_id.0))
}

pub(super) fn reveal_sequencer_current_track(editor: &mut Editor, app: &app::App, track: usize) {
    let Some(key) = sequencer_track_row_key(app, track) else {
        return;
    };
    if !editor.visible_buffer_layout_contains_stable_key("*sequencer*", &key) {
        editor.refresh_visible_layouts_for_buffer_named("*sequencer*");
    }
    editor.ensure_widget_stable_key_visible_in_buffer_named("*sequencer*", &key, 1.0);
}

pub(super) fn key_should_reveal_sequencer_track(key: &crossterm::event::KeyEvent) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};

    matches!(
        (key.code, key.modifiers),
        (KeyCode::Up, KeyModifiers::NONE)
            | (KeyCode::Down, KeyModifiers::NONE)
    )
}

pub(super) fn track_button_state_snapshot(state: &Arc<SequencerState>) -> Vec<(bool, bool)> {
    (0..state.active_track_count())
        .map(|track| {
            let params = &state.pattern.track_params[track];
            (params.is_muted(), params.is_solo())
        })
        .collect()
}

pub(super) fn param_unit(param: &sequencer::effects::ParamDescriptor) -> Option<String> {
    match &param.kind {
        ParamKind::Continuous { unit } => unit.clone(),
        _ => None,
    }
}

pub(super) fn param_enum_labels(param: &sequencer::effects::ParamDescriptor) -> Vec<String> {
    match &param.kind {
        ParamKind::Enum { labels } => labels.clone(),
        _ => Vec::new(),
    }
}

pub(super) fn param_scaling(param: &sequencer::effects::ParamDescriptor) -> String {
    match param.scaling {
        ParamScaling::Linear => "linear".to_string(),
        ParamScaling::Exponential => "exponential".to_string(),
    }
}

pub(super) fn metal_agent_session_context(
    app: &app::App,
    current_track: &Arc<AtomicUsize>,
    active_delete_target: &Arc<Mutex<Option<ActiveDeleteTarget>>>,
) -> AgentSessionContext {
    let track = current_track_for_snapshot(app, current_track);
    let current_track_name = track.and_then(|track| app.tracks.get(track).cloned());
    let current_instrument_name = track.and_then(|track| {
        if app.graph.track_instrument_types.get(track)
            != Some(&sequencer::sequencer::InstrumentType::Custom)
        {
            return None;
        }
        current_custom_instrument_name(app, track)
    });
    let current_instrument_source = current_instrument_name
        .as_deref()
        .and_then(|name| sequencer::lisp_host::load_instrument_source(name).ok());
    let current_instrument_preset_schema =
        metal_agent_instrument_preset_schema(app, track, current_instrument_name.as_deref());

    let current_effect_slot = active_delete_target
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|target| match target {
            ActiveDeleteTarget::FxEffect {
                chain: FxDeleteChain::Audio,
                slot,
                ..
            } if *slot >= sequencer::effects::BUILTIN_SLOT_COUNT => Some(*slot),
            _ => None,
        });
    let current_effect_name = track.and_then(|track| {
        current_effect_slot.and_then(|slot| {
            app.graph
                .effect_descriptors
                .get(track)
                .and_then(|descs| descs.get(slot))
                .map(|desc| desc.name.clone())
        })
    });
    let current_effect_source = current_effect_name
        .as_deref()
        .and_then(|name| sequencer::lisp_host::load_effect_source(name).ok());
    let current_effect_ui_source = current_effect_name
        .as_deref()
        .and_then(|name| sequencer::lisp_host::load_effect_ui_source(name).ok());

    AgentSessionContext {
        has_tracks: !app.tracks.is_empty(),
        current_track_name,
        current_track_index: track,
        can_apply_effect_to_current_track: app.next_free_custom_slot().is_some(),
        current_effect_name,
        current_effect_source: current_effect_source.clone(),
        current_effect_ui_source,
        current_effect_slot,
        can_update_current_effect: current_effect_source.is_some(),
        current_instrument_name,
        current_instrument_source: current_instrument_source.clone(),
        can_update_current_instrument: current_instrument_source.is_some(),
        current_instrument_preset_schema,
    }
}

pub(super) fn current_track_for_snapshot(app: &app::App, current_track: &Arc<AtomicUsize>) -> Option<usize> {
    if app.tracks.is_empty() {
        return None;
    }
    let stored = current_track.load(Ordering::Relaxed);
    if stored < app.tracks.len() {
        Some(stored)
    } else {
        Some(app.tracks.len() - 1)
    }
}

pub(super) fn metal_agent_instrument_preset_schema(
    app: &app::App,
    track: Option<usize>,
    instrument_name: Option<&str>,
) -> Option<AgentInstrumentPresetSchema> {
    let track = track?;
    let instrument_name = instrument_name?;
    let desc = app.graph.instrument_descriptors.get(track)?;
    let slot = app.state.pattern.instrument_slots.get(track)?;
    let existing_presets =
        sequencer::lisp_host::load_instrument_preset_names(instrument_name).unwrap_or_default();

    let mut params = Vec::new();
    for (idx, param) in desc.params.iter().enumerate() {
        let group = if param.node_param_idx >= sequencer::instruments::voice_modulator::MOD_PARAM_BASE {
            "source"
        } else if param.name.starts_with("mod ") {
            "mod"
        } else {
            "synth"
        };
        params.push(AgentInstrumentParamSchema {
            name: param.name.clone(),
            group: group.to_string(),
            min: param.min,
            max: param.max,
            default: param.default,
            current_value: Some(slot.defaults.get(idx)),
            unit: param_unit(param),
            enum_labels: param_enum_labels(param),
            scaling: param_scaling(param),
        });
    }

    Some(AgentInstrumentPresetSchema {
        instrument_name: instrument_name.to_string(),
        source_file: sequencer::lisp_host::instrument_source_path(instrument_name)
            .ok()
            .map(|path| path.display().to_string()),
        base_note_offset: f32::from_bits(
            app.state.pattern.instrument_base_note_offsets[track].load(Ordering::Relaxed),
        ),
        existing_presets,
        params,
    })
}

#[cfg(test)]
mod jev_debounce_tests {
    use super::*;
    use eseqlisp::widget_render::patcher::JevSuggestionRequest;

    fn request(key: u64, fingerprint: u64) -> JevSuggestionRequest {
        JevSuggestionRequest {
            key,
            fingerprint,
            body: serde_json::Value::Null,
        }
    }

    #[test]
    fn jev_requests_debounce_to_the_newest_per_widget() {
        let mut queued = Vec::new();
        let start = Instant::now();
        // Clicking through three nodes inside the debounce window.
        let due = take_due_jev_requests(
            &mut queued,
            vec![request(1, 10), request(1, 11)],
            start,
            |_, _| true,
        );
        assert!(due.is_empty());
        let due = take_due_jev_requests(&mut queued, vec![request(1, 12)], start, |_, _| true);
        assert!(due.is_empty());
        assert_eq!(queued.len(), 1, "older requests for the widget are replaced");
        // Nothing is sent before the selection has held for the debounce.
        let early = start + JEV_REQUEST_DEBOUNCE / 2;
        assert!(take_due_jev_requests(&mut queued, Vec::new(), early, |_, _| true).is_empty());
        let settled = start + JEV_REQUEST_DEBOUNCE;
        let due = take_due_jev_requests(&mut queued, Vec::new(), settled, |_, _| true);
        assert_eq!(
            due.iter().map(|request| request.fingerprint).collect::<Vec<_>>(),
            vec![12]
        );
        assert!(queued.is_empty());
    }

    #[test]
    fn jev_requests_the_widget_stopped_wanting_are_dropped_unsent() {
        let mut queued = Vec::new();
        let start = Instant::now();
        take_due_jev_requests(&mut queued, vec![request(1, 10)], start, |_, _| true);
        let due = take_due_jev_requests(
            &mut queued,
            Vec::new(),
            start + JEV_REQUEST_DEBOUNCE,
            |_, _| false,
        );
        assert!(due.is_empty());
        assert!(queued.is_empty());
    }
}

/// A compiled shape as the inspector spells it, `kind|dims|lanes`
/// (`signal-tensor|[8]|8 lanes`), as words: `signal-tensor [8], 8 lanes`.
fn readable_shape(shape: &str) -> String {
    let mut parts = shape.split('|').map(str::trim).filter(|part| !part.is_empty());
    let head: Vec<&str> = parts.by_ref().take(2).collect();
    let lanes: Vec<&str> = parts.collect();
    match lanes.as_slice() {
        [] => head.join(" "),
        _ => format!("{}, {}", head.join(" "), lanes.join(", ")),
    }
}

/// The open instrument or effect editor as the agent pane's context names
/// it: its buffer, what that shows and how it stands, and the guide for it.
pub(crate) fn agent_pane_view(sessions: &EditSessionState) -> Option<crate::agent_pane::HostView> {
    let shown = crate::presented::presented(|p| p.editor.get().clone());
    let (kind, name, path, surface, valid, dirty, has_staged_ui, playing, guide, session_buffer) =
        if let Some(session) = &sessions.instrument_edit_session {
            let run = match session.run_mode {
                CustomInstrumentRunMode::Instrument => "played by its notes",
                CustomInstrumentRunMode::FreePatch => "running free",
            };
            let playing = format!("on track {}, {run}", session.track + 1);
            let draft = matches!(session.mode, InstrumentEditMode::CreateDraft { .. });
            let kind = if draft { "new instrument" } else { "instrument" };
            (kind, &session.name, &session.path, session.surface, session.visible_revision_valid,
                session.is_dirty(), session.staged_ui_source.is_some(), playing, "instrument", &session.buffer_name)
        } else {
            let session = sessions.effect_edit_session.as_ref()?;
            let playing = match session.target {
                EffectEditTarget::Track { track, slot } => format!("in slot {} of track {}", slot + 1, track + 1),
                EffectEditTarget::Bus { bus, slot } => format!("in slot {} of bus {}", slot + 1, bus + 1),
            };
            let draft = matches!(session.mode, EffectEditMode::CreateDraft { .. });
            let kind = if draft { "new effect" } else { "effect" };
            (kind, &session.name, &session.path, session.surface, session.visible_revision_valid,
                session.is_dirty(), session.staged_ui_source.is_some(), playing, "effect", &session.buffer_name)
        };
    let what = match surface {
        EditorSurface::Code => "the DGenLisp code",
        EditorSurface::Patch => "the patch (boxes and cables over the same DGenLisp)",
    };
    let mut about = vec![format!("{what} of {kind} {name} ({}), {playing}", path.display())];
    about.push(if !shown.error.is_empty() {
        format!("the last compile failed, so what plays is the last good one: {}", sequencer::agent::harness::clip(&shown.error, 600))
    } else if valid {
        "compiled: what plays is what is on screen".to_string()
    } else {
        "edited since its last good compile, which is what plays".to_string()
    });
    if dirty {
        about.push("not saved".to_string());
    }
    if has_staged_ui {
        about.push("custom UI (`ui.lisp`) staged in memory (unsaved)".to_string());
    }
    let selected: Vec<String> = shown
        .selected_node_ids
        .iter()
        .zip(&shown.selected_node_texts)
        .zip(shown.selected_node_shapes.iter().map(Some).chain(std::iter::repeat(None)))
        .take(12)
        .map(|((id, text), shape)| match shape.map(|shape| readable_shape(shape)).filter(|shape| !shape.is_empty()) {
            Some(shape) => format!("box {id} `{text}` ({shape})"),
            None => format!("box {id} `{text}`"),
        })
        .collect();
    if !selected.is_empty() {
        about.push(format!("selected: {}", selected.join("; ")));
    }
    if let [shape, from, to] = shown.selected_cable.as_slice() {
        about.push(format!("selected cable: {from} -> {to} ({})", readable_shape(shape)));
    }
    if surface == EditorSurface::Patch {
        about.push(
            "the patcher buffer draws boxes and has no text: use `read_patch` to read the live patch \
             as DGenLisp (unsaved edits and unwired boxes included) and `edit_patch` to splice, \
             rewire, or add/edit defmacro subpatches directly on the Patch surface"
                .to_string(),
        );
    }
    let guide = if surface == EditorSurface::Patch { "patcher" } else { guide };
    // The presented buffer follows a Code/Patch switch.
    let buffer = if shown.buffer.is_empty() { session_buffer.clone() } else { shown.buffer.clone() };
    Some(crate::agent_pane::HostView { buffer, about, guide: guide.to_string() })
}

#[cfg(test)]
mod agent_pane_view_tests {
    use super::*;

    #[test]
    fn the_open_instrument_editor_says_what_it_shows_where_it_plays_and_how_it_compiled() {
        let mut sessions = EditSessionState::default();
        assert!(agent_pane_view(&sessions).is_none());
        let mut session = InstrumentEditSession::begin_edit_existing(
            "user:pluck".to_string(),
            PathBuf::from("/tmp/pluck/dsp.lisp"),
            instrument_code_buffer_name("user:pluck"),
            0,
            2,
            "(out (in 1) 1)".to_string(),
            CustomInstrumentRunMode::Instrument,
            EditorSurface::Code,
        );
        session.visible_revision_valid = false;
        sessions.instrument_edit_session = Some(session);
        crate::presented::present_editor(&mut eseqlisp::Runtime::new(), |e| {
            e.buffer = String::new();
            e.error = "unknown symbol `rnd`".to_string();
        });
        let view = agent_pane_view(&sessions).unwrap();
        crate::presented::present_editor(&mut eseqlisp::Runtime::new(), |e| e.error.clear());
        assert_eq!(view.buffer, "*instrument-code:user:pluck*");
        assert_eq!(view.guide, "instrument");
        assert_eq!(
            view.about,
            [
                "the DGenLisp code of instrument user:pluck (/tmp/pluck/dsp.lisp), on track 3, played by its notes",
                "the last compile failed, so what plays is the last good one: unknown symbol `rnd`",
            ]
        );

        // On the Patch surface: the patcher guide, the selection with its
        // shape in words, and where the code is.
        sessions.instrument_edit_session.as_mut().unwrap().surface = EditorSurface::Patch;
        sessions.instrument_edit_session.as_mut().unwrap().visible_revision_valid = true;
        crate::presented::present_editor(&mut eseqlisp::Runtime::new(), |e| {
            e.selected_node_ids = vec!["lfo".into()];
            e.selected_node_texts = vec!["phasor rate".into()];
            e.selected_node_shapes = vec!["signal-tensor|[8]|8 lanes".into()];
            e.selected_cable = vec!["signal|scalar|".into(), "phasor · outlet 1".into(), "* · inlet 2".into()];
        });
        let view = agent_pane_view(&sessions).unwrap();
        crate::presented::present_editor(&mut eseqlisp::Runtime::new(), |e| *e = Default::default());
        assert_eq!(view.guide, "patcher");
        assert!(view.about.contains(&"selected: box lfo `phasor rate` (signal-tensor [8], 8 lanes)".to_string()), "{:?}", view.about);
        assert!(view.about.contains(&"selected cable: phasor · outlet 1 -> * · inlet 2 (signal scalar)".to_string()), "{:?}", view.about);
        assert!(view.about.iter().any(|fact| fact.contains("read_patch") && fact.contains("edit_patch")), "{:?}", view.about);
    }
}

#[cfg(test)]
mod save_access_tests {
    use super::SaveAccess;

    #[test]
    fn factory_and_package_files_are_read_only_and_factory_is_writable_in_dev() {
        let root = tempfile::tempdir().expect("tempdir");
        let factory = root.path().join("content");
        let packages = root.path().join("eseq.d/packages");
        let user = root.path().join("user/instruments/mine");
        for dir in [factory.join("instruments/Synths/Mnemosyne"), packages.join("a.b/instruments"), user.clone()] {
            std::fs::create_dir_all(&dir).expect("mkdir");
        }
        let factory_dsp = factory.join("instruments/Synths/Mnemosyne/dsp.lisp");
        let package_dsp = packages.join("a.b/instruments/dsp.lisp");
        let user_dsp = user.join("dsp.lisp");
        let classify = |path: &std::path::Path, dev| SaveAccess::classify(path, &factory, &packages, dev);

        assert_eq!(classify(&factory_dsp, false), SaveAccess::ReadOnly);
        assert_eq!(classify(&factory_dsp, true), SaveAccess::DevFactory);
        assert_eq!(classify(&package_dsp, false), SaveAccess::ReadOnly);
        assert_eq!(classify(&package_dsp, true), SaveAccess::ReadOnly, "installed packages stay read-only in dev");
        assert_eq!(classify(&user_dsp, false), SaveAccess::Writable);
        assert_eq!(classify(&user_dsp, true), SaveAccess::Writable);
    }
}
