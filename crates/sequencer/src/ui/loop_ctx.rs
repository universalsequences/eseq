use super::*;

/// Hold isolated deadline misses on screen independently of CPU smoothing.
/// Only the UI owns the clock/deadline; the audio thread publishes a counter.
#[derive(Default)]
pub(crate) struct CpuOverloadIndicator {
    seen_misses: u64,
    hold_until: Option<Instant>,
    displayed: bool,
}

impl CpuOverloadIndicator {
    /// Note the audio thread's deadline-miss count: a new miss shows the
    /// warning for two seconds (`engine.overloaded` reads [`Self::displayed`]).
    pub(crate) fn update(&mut self, misses: u64, now: Instant) {
        if misses != self.seen_misses {
            self.seen_misses = misses;
            self.hold_until = Some(now + Duration::from_secs(2));
        }
        self.displayed = self.hold_until.is_some_and(|deadline| now < deadline);
    }

    /// Whether the warning shows (as of the last [`Self::update`]).
    pub(crate) fn displayed(&self) -> bool {
        self.displayed
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PackageViewSession {
    pub(crate) root: PathBuf,
    pub(crate) current_dir: PathBuf,
    pub(crate) query: String,
    pub(crate) selected: usize,
    pub(crate) previous_buffer: String,
}

/// Inline editor/transient view sessions plus the Lisp authoring-transaction
/// checkpoints, bundled out of the event loop.
#[cfg_attr(test, derive(Default))]
pub(crate) struct EditSessionState {
    pub(crate) midi_commands: Option<sequencer::midi_input::service::CommandSender>,
    pub(crate) editor_buffer_name: Option<String>,
    pub(crate) editor_mode: Option<String>,
    pub(crate) instrument_edit_session: Option<InstrumentEditSession>,
    pub(crate) pending_instrument_preview: Option<PendingInstrumentPreview>,
    pub(crate) pending_instrument_cancel_restore: Option<PendingInstrumentCancelRestore>,
    pub(crate) pending_saved_instrument_load: Option<PendingSavedInstrumentLoad>,
    /// A `.kit` file load whose DGenLisp instruments/effects are compiling
    /// concurrently off-thread (`host_commands::drum_rack_v2`).
    pub(crate) pending_kit_load: Option<super::host_commands::PendingKitLoad>,
    /// A project import the Projects tab asked for, run a loop turn later
    /// so its loading toast draws first (`project_import_ui`).
    pub(crate) pending_project_import: Option<crate::project_import_ui::PendingImport>,
    pub(crate) pending_key_lock_auditions: Vec<PendingKeyLockAudition>,
    pub(crate) effect_edit_session: Option<EffectEditSession>,
    pub(crate) pending_effect_preview: Option<PendingEffectPreview>,
    /// The C the compiler generated for an editor's last good preview (it
    /// sits beside the dylib), for the "Show Generated C" pane: the edited
    /// patch's path, then the C file's.
    pub(crate) editor_generated_c: Option<(std::path::PathBuf, std::path::PathBuf)>,
    pub(crate) pending_effect_cancel_restore: Option<PendingEffectCancelRestore>,
    pub(crate) package_view_session: Option<PackageViewSession>,
    /// Draft tracks driven by program script buffers (docs/program-generators-spec.md).
    pub(crate) drafts: Vec<super::host_commands::drafts::Draft>,
    pub(crate) pending_draft_compiles: Vec<super::host_commands::drafts::PendingDraftCompile>,
    /// The shape lab's background solves (content/ui/modal/shape-lab.lisp).
    pub(crate) shape_solves: super::host_commands::shape_lab::ShapeSolves,
    /// Script evaluations waiting on modal solids solving in the background.
    pub(crate) script_solves: super::host_commands::script_solves::ScriptSolves,
    pub(crate) pending_agentic_bubbles: HashMap<String, PendingAgenticBubble>,
    /// In-flight Jev ghost-cable requests (eseq-c049), one worker thread each.
    pub(crate) pending_jev_suggestions: Vec<PendingJevSuggestion>,
    /// Jev requests waiting out the debounce, at most one per patcher widget.
    pub(crate) queued_jev_suggestions: Vec<QueuedJevSuggestion>,
    pub(crate) pending_learn_job: Option<PendingLearnJob>,
    pub(crate) learn_param_preview: Option<LearnParamPreview>,
    pub(crate) explorer: crate::explorer::ExplorerSessionState,
    /// Set once the user chose Don't Save in the quit prompt, so the next
    /// quit request exits even though the project is still dirty.
    pub(crate) quit_confirmed: bool,
    pub(crate) pending_lisp_history_transactions: HashMap<
        u64,
        (
            String,
            sequencer::app::history::UndoManager<sequencer::app::history::EditPatch>,
            usize,
        ),
    >,
}

/// The meter caches a kind field observed at a display poll
/// (`HostKinds::wants_*`). A newly observed one samples immediately, even
/// when the ordinary meter cadence is not due yet.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct MeterDemand {
    /// `master.peak-l` / `-r`.
    pub(crate) master: bool,
    /// A track's `peak`.
    pub(crate) tracks: bool,
    /// A bus's `peak`.
    pub(crate) buses: bool,
    /// A modulator track instrument's `modulator-phase` / `-level`.
    pub(crate) modulators: bool,
    /// A track's or bus's mod port level.
    pub(crate) mod_levels: bool,
}

impl MeterDemand {
    pub(crate) fn of(host_kinds: &super::host_kinds::HostKinds) -> Self {
        Self {
            master: host_kinds.wants_master_peaks(),
            tracks: host_kinds.wants_peaks(),
            buses: host_kinds.wants_bus_peaks(),
            modulators: host_kinds.wants_modulator_meters(),
            mod_levels: host_kinds.wants_mod_levels(),
        }
    }
}

/// Meter/CPU/modulator polling caches: values read from the audio graph at a
/// throttled rate and reused between polls.
pub(crate) struct MeterCache {
    pub(crate) cached_peak_l_level: f64,
    pub(crate) cached_peak_r_level: f64,
    pub(crate) cached_track_peak_levels: Vec<StereoLevel>,
    pub(crate) cached_bus_peak_levels: Vec<StereoLevel>,
    pub(crate) cached_modulator_phases: Vec<f64>,
    pub(crate) cached_modulator_levels: Vec<f64>,
    /// Mod-port light levels (track IN/OUT and bus IN peaks), meter rate.
    pub(crate) cached_mod_port_levels: ModPortLevels,
    /// Effective (post-modulation) param values for the modulated-value
    /// display — every effect plus the selected track's instrument — polled at
    /// meter rate off the modulator nodes (eseq-dtx.13, eseq-hpc, eseq-6mva).
    pub(crate) cached_mod_display_values: ModDisplayValues,
    /// Modulator nodes this poller currently holds on the audiograph
    /// watchlist. Only modulated effects and instruments appear here, and
    /// only while the sample is observed (`HostKinds::wants_mod_display`).
    pub(crate) watched_display_modulators: HashSet<i32>,
    /// `fx_epoch` the effective values were last sampled at. A change forces
    /// an off-cadence poll so a newly built panel is seeded with its base
    /// values instead of flashing an unpublished 0.0 field.
    pub(crate) mod_display_poll_fx_epoch: usize,
    /// Track the instrument half was last sampled for. A change forces an
    /// off-cadence poll so switching tracks never leaves the previous
    /// instrument's modulation on the panel.
    pub(crate) mod_display_poll_track: Option<usize>,
    pub(crate) cached_cpu_load_bits: u32,
    pub(crate) last_meter_poll_at: Instant,
    pub(crate) last_cpu_ui_poll_at: Instant,
    pub(crate) last_voice_count_log_at: Instant,
}

/// When the last backend input event arrived. A newtype only so
/// `FrameDiffState` can keep its test-only `Default` (`Instant` has none).
#[derive(Clone, Copy, Debug)]
pub(crate) struct LastInputAt(pub(crate) Instant);

impl Default for LastInputAt {
    fn default() -> Self {
        Self(Instant::now())
    }
}

/// Previous-frame values the reactive tick diffs against to decide which
/// reactives to republish.
#[cfg_attr(test, derive(Default))]
pub(crate) struct FrameDiffState {
    pub(crate) prev_meter_demand: MeterDemand,
    pub(crate) prev_editor_macro_action: (String, String),
    /// Hash of the macro-action query's inputs (edit-session path/source/
    /// validity plus the patcher's open macro view); the origin lookup only
    /// reruns when this changes.
    pub(crate) prev_editor_macro_action_fingerprint: u64,
    /// Hash of the active edit-session source; the macro sidebar values
    /// (`editor.patch-macros` / `editor.library-macros`) republish on change.
    pub(crate) prev_editor_macro_sidebar_fingerprint: u64,
    /// Macro view open in the patcher ("" = root), presented as
    /// `editor.open-macro` for the sidebar's selected row.
    pub(crate) prev_editor_open_macro: String,
    /// The selected file-backed tensor's `@file` reference, presented as
    /// `editor.selected-asset` for the sidebar's asset inspector.
    pub(crate) prev_editor_selected_asset: Option<String>,
    pub(crate) prev_editor_selected_nodes: Vec<(String, String)>,
    pub(crate) prev_editor_selected_shapes: (Vec<String>, Vec<String>),
    pub(crate) prev_playing: bool,
    pub(crate) prev_bpm: u32,
    pub(crate) prev_playhead: u32,
    pub(crate) prev_pattern_epoch: u64,
    /// Diffed against `App::song_row_mirror_epoch` so mirrored song-row
    /// transitions (which never bump the real pattern epoch) still trigger
    /// the full pattern-switch resync.
    pub(crate) prev_song_row_mirror_epoch: u64,
    /// (instance revision, kind registry version) at the last instance sync.
    pub(crate) prev_instance_key: (u64, u64, u64, u64),
    pub(crate) prev_current_track: usize,
    pub(crate) cpu_overload: CpuOverloadIndicator,
    /// Whether the recording-take undo transaction is open. Mirrors
    /// (recording armed && transport playing) via
    /// `App::sync_recording_history_boundary`; force it false whenever
    /// recording is forced off outside that seam.
    pub(crate) recording_history_open: bool,
    pub(crate) prev_groups: Vec<sequencer::project::ProjectTrackGroup>,
    /// Drum-rack pad lights (eseq-4b5.16): the instant each rack member last
    /// triggered, which is what the light decays from.
    pub(crate) rack_pad_triggered_at: Vec<Option<Instant>>,
    /// The flags of the last tick, published or not (`pad.triggered` reads
    /// them through `KindsMeters`).
    pub(crate) rack_pad_triggers: Vec<bool>,
    pub(crate) prev_track_playheads: Vec<u32>,
    pub(crate) prev_track_button_states: Vec<(bool, bool)>,
    /// Scheduler → UI channel mirror generation last offered to a render
    /// frame. A change requests a frame so inline bindings are polled.
    pub(crate) prev_process_channel_values_version: u64,
    pub(crate) prev_variant_tint:
        Option<(eseqlisp::backend::Color, [eseqlisp::backend::Color; eseqlisp::theme::TRACK_PALETTE_SLOTS])>,
    pub(crate) prev_ui_epoch: usize,
    pub(crate) prev_sound_binding_epoch: usize,
    /// What the command palette's search entries (Add Instrument / Add
    /// Effect choices) were last read from: the content library epoch and
    /// preset index generation, and the project's engines.
    pub(crate) palette_search_library: (u64, u64),
    pub(crate) palette_search_engines: Vec<String>,
    /// The last backend event (key, pointer, scroll): the palette's search
    /// walk is warmed only once input has been quiet for a moment.
    pub(crate) last_input_at: LastInputAt,
    /// Arming/clearing a delete target republishes only the delete-target
    /// read surfaces (version reactive + mixer/rack binding fields) off this
    /// counter — it deliberately does NOT ride `ui_epoch`.
    pub(crate) prev_delete_target_version: usize,
    /// Tracks a multi-track (rack-wide) step selection last highlighted, so
    /// dropping that delete target un-highlights the non-current ones.
    pub(crate) prev_multi_track_selection: Vec<usize>,
    /// Identity of the CLIP-derived piano-roll surfaces (clip panel, window
    /// overlay, clip kind): `(selected (track, clip id), clip source kind,
    /// committed-song revision)`. They are keyed off the clip SELECTION,
    /// which can move while the resolved write focus stays put, so the focus
    /// spec alone is not enough to decide whether they need republishing.
    pub(crate) prev_active_buffer_name: String,
    pub(crate) prev_agent_generation_watermark: u64,
    /// The agent pane conversation generation last presented.
    pub(crate) prev_agent_pane_generation: u64,
    /// Last published `DRAG_PREVIEW` generation (`drag_preview::publish`).
    pub(crate) prev_drag_preview_generation: u64,
    pub(crate) prev_sampler_analysis_key: Option<(usize, i32, u32, u32, usize)>,
    pub(crate) prev_sampler_analysis_generation: u64,
    /// Sound-palette reactive diff state (takes spec §17.6/§18.3).
    pub(crate) sound_palette: SoundPaletteFrameState,
    pub(crate) watched_sampler_voice_track: Option<usize>,
    pub(crate) watched_sampler_voice_ids: Vec<i32>,
    /// The host kinds of `eseq.kinds` (kind-bindings spec §13 stage 4).
    pub(crate) host_kinds: super::host_kinds::HostKinds,
}

/// In-flight pointer-gesture state that host commands need to observe or
/// reset (e.g. committing a rack drag's scheduler snapshot once at gesture
/// end).
#[cfg_attr(test, derive(Default))]
pub(crate) struct GestureState {
    pub(crate) rack_control_snapshot_dirty: bool,
    pub(crate) piano_roll_history_gesture: Option<ActivePianoRollHistoryGesture>,
    pub(crate) preview_plock_variant: Option<(usize, String)>,
    /// App-side scroll momentum (Wayland has none); host commands toggle it,
    /// the event loop drives it.
    pub(crate) scroll_inertia: crate::scroll_inertia::ScrollInertia,
    /// A mouse button is held (mirrors the event loop's pointer state), so
    /// a script edit may belong to a drag whose release ends its gesture.
    pub(crate) pointer_down: bool,
    /// The history gesture a script param edit (`param.base`'s `:set`)
    /// opened while the pointer was down; later script edits join it,
    /// while any other active gesture is a user's and is left alone.
    pub(crate) script_param_gesture: Option<sequencer::app::history::GestureId>,
    /// The arrangement targets a script drag has set in that gesture
    /// (`App::arr_script_drag`): every frame rebuilds from the gesture's
    /// start with all of them.
    pub(crate) script_arrangement_drag: Option<(
        sequencer::app::history::GestureId,
        sequencer::app::arr_edit::ArrangementDragTargets,
    )>,
    /// The notes a script drag moves, tied to the drag's gesture id
    /// (`App::active_note_drag`): every frame rebuilds from where the drag
    /// started with all of them.
    pub(crate) script_note_drag: Option<(
        sequencer::app::history::GestureId,
        super::host_commands::notes::NoteDragTargets,
    )>,
}

/// Shared handles threaded between the event loop, lisp natives, and the
/// audio engine. All fields are cheaply clonable mirrors of the handles that
/// `init_runtime` captures.
pub(crate) struct SharedHandles {
    pub(crate) state: Arc<SequencerState>,
    pub(crate) lg_raw: *mut sequencer::audiograph::LiveGraph,
    pub(crate) current_track: Arc<AtomicUsize>,
    pub(crate) selected_tracks: Arc<Mutex<HashSet<usize>>>,
    pub(crate) selected_steps: Arc<Mutex<HashSet<usize>>>,
    pub(crate) selected_neural_neurons: sequencer::lisp_host::SharedSelectedNeuralNeurons,
    pub(crate) piano_roll_selection: Arc<Mutex<HashSet<u64>>>,
    pub(crate) piano_roll_move_state: Arc<Mutex<Option<PianoRollMoveState>>>,
    pub(crate) piano_roll_focus: SharedPianoRollFocus,
    pub(crate) step_clipboard:
        Arc<Mutex<Option<(usize, Vec<(usize, sequencer::sequencer::StepSnapshot)>)>>>,
    pub(crate) ui_epoch: Arc<AtomicUsize>,
    /// Structural fx invalidation: the tick's fx branch fully republishes the
    /// effects/instrument-panel reactives (dirty marks, *fx* re-eval). Bump
    /// this for edits that change panel STRUCTURE (Boolean/Enum params drive
    /// conditional layout, add/remove effect, ...).
    pub(crate) fx_epoch: Arc<AtomicUsize>,
    pub(crate) ui_invalidations: Arc<UiInvalidationQueue>,
    pub(crate) active_delete_target: Arc<Mutex<Option<ActiveDeleteTarget>>>,
    pub(crate) active_delete_target_version: Arc<AtomicUsize>,
    pub(crate) auto_follow_override_until: Arc<Mutex<Option<Instant>>>,
    pub(crate) track_pan_ids: Arc<Mutex<Vec<i32>>>,
    pub(crate) track_collapsed: Arc<Mutex<Vec<bool>>>,
    pub(crate) bus_state: Arc<Mutex<Vec<app::BusChannelState>>>,
    pub(crate) bus_node_ids: Arc<Mutex<Vec<app::BusNodeIds>>>,
    pub(crate) track_groups: Arc<Mutex<Vec<sequencer::project::ProjectTrackGroup>>>,
    pub(crate) record_armed: Arc<Mutex<Vec<bool>>>,
    /// Group id of the drum rack whose pads the live keyboard plays, if any
    /// (docs/drum-rack-v2-spec.md). Mutually exclusive with arming that rack's
    /// member tracks; unrelated tracks may stay armed alongside it.
    pub(crate) armed_rack: Arc<Mutex<Option<u64>>>,
    pub(crate) recording: Arc<AtomicBool>,
    pub(crate) master_recording: Arc<AtomicBool>,
    pub(crate) held_notes: Arc<Mutex<Vec<HeldKeyboardNote>>>,
    /// Rolled-hit record batches (docs/rolling-core-spec.md 6): filled from
    /// the scheduler feedback in the reactive tick, flushed on note release.
    pub(crate) roll_record: Arc<Mutex<RollRecordBuffer>>,
    /// Live step-param printing latch (bead eseq-jc9): *step* buffer param
    /// touches while playing+recording arm it; the reactive tick prints the
    /// values the scheduler played on each latched step (heard log).
    pub(crate) step_print: Arc<Mutex<StepPrintState>>,
    pub(crate) keyboard_octave: Arc<std::sync::atomic::AtomicI32>,
    pub(crate) sample_browser: Rc<RefCell<DebouncedSampleBrowser>>,
    pub(crate) keyboard_tx: std::sync::mpsc::Sender<sequencer::sequencer::LiveInputEvent>,
    pub(crate) accumulator_names: Arc<Mutex<Vec<String>>>,
    pub(crate) piano_roll_clipboard: PianoRollClipboard,
    /// Arrangement region clipboard (region spec 5.1). Lives beside the
    /// piano-roll clipboard for the same reason: copy/paste are host commands
    /// applied where the loop context is in scope, not `App` state.
    pub(crate) arrangement_clipboard: app::song_region::ArrangementClipboardHandle,
}

/// Disarm an active `MixerTracks` multi-track delete target without disturbing
/// any other delete target kind.
pub(crate) fn disarm_mixer_tracks_delete_target(
    active_delete_target: &Mutex<Option<ActiveDeleteTarget>>,
    active_delete_target_version: &AtomicUsize,
) {
    let mut guard = active_delete_target.lock().unwrap();
    if matches!(guard.as_ref(), Some(ActiveDeleteTarget::MixerTracks { .. })) {
        guard.take();
        active_delete_target_version.fetch_add(1, Ordering::Relaxed);
    }
}

impl SharedHandles {
    /// Make `track` the current track and the sole member of `selected_tracks`,
    /// disarming any multi-track `MixerTracks` delete target so single-track
    /// navigation never leaves stale tracks highlighted in `in-selection`.
    pub(crate) fn select_single_track(&self, track: usize, track_count: usize) {
        self.current_track.store(track, Ordering::Relaxed);
        {
            let mut set = self.selected_tracks.lock().unwrap();
            set.clear();
            if track < track_count {
                set.insert(track);
            }
        }
        disarm_mixer_tracks_delete_target(
            &self.active_delete_target,
            &self.active_delete_target_version,
        );
    }

    /// Drop any out-of-range track indices from `selected_tracks` without
    /// disturbing an otherwise valid selection, keeping an armed `MixerTracks`
    /// delete target in sync.
    pub(crate) fn prune_selected_tracks(&self, track_count: usize) {
        let surviving: Vec<usize> = {
            let mut set = self.selected_tracks.lock().unwrap();
            let before = set.len();
            set.retain(|&track| track < track_count);
            if set.len() == before {
                return;
            }
            let mut tracks: Vec<usize> = set.iter().copied().collect();
            tracks.sort_unstable();
            tracks
        };
        let mut guard = self.active_delete_target.lock().unwrap();
        if matches!(guard.as_ref(), Some(ActiveDeleteTarget::MixerTracks { .. })) {
            let next = (surviving.len() >= 2)
                .then_some(ActiveDeleteTarget::MixerTracks { tracks: surviving });
            if *guard != next {
                *guard = next;
                self.active_delete_target_version.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Update `current_track` and `selected_tracks` after applying an edit or
    /// addition to `applied_track`. When `preserve_track_selection` is false
    /// (or the current track is out of range), selects only `applied_track`;
    /// otherwise keeps the existing selection and prunes out-of-range indices.
    pub(crate) fn apply_track_selection(
        &self,
        applied_track: usize,
        preserve_track_selection: bool,
        track_count: usize,
    ) -> usize {
        let selected = host_commands::selection_after_track_apply(
            applied_track,
            preserve_track_selection,
            &self.current_track,
            track_count,
        );
        let keeping_current =
            preserve_track_selection && self.current_track.load(Ordering::Relaxed) < track_count;
        if keeping_current {
            self.prune_selected_tracks(track_count);
        } else {
            self.select_single_track(selected, track_count);
        }
        selected
    }
}

/// Borrowed bundle of the event loop's grouped state, passed to the
/// host-command dispatcher so extracted handlers keep mutating the same
/// per-loop values `fn main` owns.
pub(crate) struct LoopCtx<'a> {
    pub(crate) sessions: &'a mut EditSessionState,
    pub(crate) meters: &'a mut MeterCache,
    pub(crate) frame: &'a mut FrameDiffState,
    pub(crate) gesture: &'a mut GestureState,
    pub(crate) track_names: &'a mut Vec<String>,
    pub(crate) shared: &'a SharedHandles,
}

#[cfg(test)]
mod cpu_overload_tests {
    use super::*;

    /// Whether the warning shows after noting `misses` at `at`.
    fn shown(indicator: &mut CpuOverloadIndicator, misses: u64, at: Instant) -> bool {
        indicator.update(misses, at);
        indicator.displayed()
    }

    #[test]
    fn isolated_miss_is_held_and_later_misses_extend_the_hold() {
        let mut indicator = CpuOverloadIndicator::default();
        let now = Instant::now();
        assert!(!shown(&mut indicator, 0, now));
        assert!(shown(&mut indicator, 1, now));
        assert!(shown(&mut indicator, 1, now + Duration::from_millis(1999)));
        assert!(shown(&mut indicator, 2, now + Duration::from_millis(1999)));
        assert!(shown(&mut indicator, 2, now + Duration::from_secs(2)));
        assert!(!shown(&mut indicator, 2, now + Duration::from_millis(3999)));
        assert!(!shown(&mut indicator, 2, now + Duration::from_secs(5)));
    }

    #[test]
    fn delayed_poll_observes_accumulated_misses_and_counter_wrap() {
        let mut indicator = CpuOverloadIndicator::default();
        let now = Instant::now();
        assert!(shown(&mut indicator, u64::MAX, now));
        assert!(!shown(
            &mut indicator,
            u64::MAX,
            now + Duration::from_secs(2)
        ));
        assert!(shown(&mut indicator, 0, now + Duration::from_secs(3)));
        assert!(!shown(&mut indicator, 0, now + Duration::from_secs(5)));
    }
}
