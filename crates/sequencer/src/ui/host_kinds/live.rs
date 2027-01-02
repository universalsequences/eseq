//! What the reader hook and the tick share: the handles to live sequencer
//! state, the live-field values ([`live_value`]) and the reader hook.

use super::*;
use sequencer::sequencer::BusId;

/// What the reader hook and the tick share.
#[derive(Default)]
pub(crate) struct KindsShared {
    /// Live-field computations per field, for tests and profiling: an
    /// unobserved field never counts.
    pub(crate) computed: HashMap<FieldKey, u64>,
    /// Runs of the model half of the sync (gated by `ModelRevision`).
    pub(crate) model_syncs: u64,
    /// Engine audio sample rate copied on model sync, used to convert
    /// per-device latency samples to milliseconds.
    pub(super) sample_rate: u32,
    /// The last meter levels of each track position (`t.peak-l`/`-r`, and
    /// `t.peak`, the louder of the two; the tick
    /// copies the meter cache, pruned to the track count).
    peaks: Vec<StereoLevel>,
    /// A modulator instrument's envelope phase and level by track position
    /// (`device.modulator-phase`, `-level`), copied like `peaks`.
    pub(super) modulator_phases: Vec<f64>,
    pub(super) modulator_levels: Vec<f64>,
    /// Bus meter levels by bus position (`b.peak-l`/`-r`, `b.peak`), the master pair
    /// (`master.peak-l`/`-r`) and the audio load (`engine.cpu-load`), copied
    /// by the tick like `peaks`.
    bus_peaks: Vec<StereoLevel>,
    master_peaks: (f64, f64),
    cpu_load: f64,
    /// Who another track's (or a bus's) solo silences, as of the last
    /// sync (`t.audible`; the tick copies it from the `App`).
    solo: Option<app::SoloAudibility>,
    /// Fields a schema mismatch keeps the host from pushing.
    pub(super) skip: HashSet<FieldKey>,
    /// What each device instance's params read, as of the last model sync
    /// (descriptors and where the values live; see [`DeviceSource`]).
    pub(super) devices: HashMap<InstanceId, Rc<DeviceSource>>,
    /// Moved whenever `devices` gains, replaces or loses an entry (what a
    /// device resolved by its effect node reads: `table-editor.device`).
    pub(super) devices_generation: u64,
    /// The devices whose params are registered (`d.params` read or
    /// observed once); their `params` is then a model field.
    pub(super) param_devices: HashSet<InstanceId>,
    /// The step p-lock render per track position, with the [`PlockKey`] it
    /// was computed under ([`track_plock_render`]).
    pub(super) plock_renders: Vec<Option<(PlockKey, Rc<[StepPlockRender]>)>>,
    /// Whole-track p-lock render scans, and param instances the tick asked
    /// for their observed fields, for tests.
    pub(crate) plock_scans: u64,
    pub(crate) param_queries: u64,
    /// Tracks whose settings, and tunings whose scale, were pushed (they
    /// changed), for tests.
    pub(crate) settings_pushes: u64,
    pub(crate) tuning_pushes: u64,
    /// The macro engine's override layer, copied by the tick when it
    /// changes (`param.value` shows an engaged macro's value).
    pub(super) macro_overrides: HashMap<sequencer::macro_engine::MacroParamKey, f32>,
    /// The parameters automated anywhere in the arrangement.
    pub(super) automated: HashSet<sequencer::macro_engine::MacroParamKey>,
    /// Effect chain slots per track position (the length of its
    /// `app.graph.effect_descriptors` row), for `step.plocked`.
    pub(super) effect_slots: Vec<usize>,
    /// The mod port levels (`t.mod-in-1`, `t.mod-out-level`, `b.mod-in-1`,
    /// …), copied by the tick from its meter cache when they change.
    mod_ports: ModPortLevels,
    /// Whether the audio-overload warning shows (`engine.overloaded`).
    overloaded: bool,
    /// The bus ids by bus position, as of the last model sync (the mod
    /// port levels are by bus id).
    pub(super) bus_ids: Vec<u64>,
    /// Each route instance's connection (track positions), as of the last
    /// model sync (`route.selected`).
    pub(super) routes: HashMap<InstanceId, sequencer::sequencer::ModConnection>,
    /// The arrangement capture's record head, copied by the tick (the
    /// `song.position` fallback while capturing over an empty song).
    pub(super) capture_head: Option<f64>,
    /// The group ids by group position, as of the last model sync
    /// (`group.armed`).
    pub(super) group_gids: Vec<u64>,
    /// Each pad instance's member track position, as of the last rack sync,
    /// and the trigger lights by track position, copied by the tick
    /// (`pad.triggered`, `track.triggered`).
    pub(super) pad_tracks: HashMap<InstanceId, (usize, u32)>,
    pad_triggers: Vec<bool>,
    /// The tick's modulation display sample, copied when it changes while
    /// a modulation field is observed (`param.mod-offset`,
    /// `device.mod-phases`; a cold read otherwise sees the last copy).
    pub(super) mod_display: ModDisplayValues,
    /// Moved whenever param instances are replaced (the macro syncs'
    /// targets resolve to params; a fresh registration resolves no target
    /// anew: the macro sync registers the params it targets).
    pub(crate) params_generation: u64,
    /// Per track position, under its [`PlockKey`] ([`plock_cached`]): the
    /// instrument's key locks, the instrument params and the sends (by bus
    /// id) a process writes, the step and key-lock variant registries
    /// (`panel`, `variants`), the buses some step locks a send to.
    pub(super) key_locks: PlockCache<(usize, Option<usize>), InstrumentKeyLocks>,
    pub(super) process_bound: PlockCache<usize, HashSet<usize>>,
    pub(super) process_bound_sends: PlockCache<usize, HashSet<u64>>,
    pub(super) variants: PlockCache<(usize, VariantScope), VariantSnapshot>,
    pub(super) send_locks: PlockCache<usize, HashSet<BusId>>,
    /// Per (track position, rack slot): `device.strip-locks`, under the
    /// track's [`PlockKey`] and step count.
    pub(super) strip_locks: PlockCache<(usize, usize), Value>,
    /// The table asset list (`device.table-options`, built from the asset
    /// stems) and the key it was listed under; how many listings that took
    /// and how many times an observer was pushed it, for tests.
    pub(super) table_options: Option<(TableOptionsKey, Value)>,
    pub(super) ir_options: Option<(TableOptionsKey, Value)>,
    pub(crate) table_listings: u64,
    pub(crate) table_option_pushes: u64,
    /// The scheduler's last send writes (`send.process-value`), copied
    /// when their version moves.
    process_sends: Option<(u64, Rc<ProcessSends>)>,
    /// What the live fields share within one tick ([`TickMemo`]); `None`
    /// between ticks, where a read computes afresh.
    pub(super) tick: Option<TickMemo>,
    /// Per track position: the variant key its first selected step plays,
    /// under the [`PlockKey`] and the step it was read at (`variant.current`).
    pub(super) variant_current: HashMap<usize, (PlockKey, Option<usize>, Option<VariantKey>)>,
    /// The owners (track or instrument device instances) that registered
    /// variant instances, with the [`PlockKey`] they were last pruned at
    /// (`HostKinds::prune_variants`).
    pub(super) variant_owners: HashMap<InstanceId, Option<PlockKey>>,
    /// Registry reads behind those caches, selected-step variant reads
    /// (`variant.current`), and sampler voice refreshes (`device.playhead`),
    /// for tests.
    pub(crate) panel_scans: u64,
    pub(crate) variant_current_scans: u64,
    pub(crate) sampler_refreshes: u64,
    /// The process lanes' registered tracks, runtime ids, classes and
    /// caches (`lanes`).
    pub(crate) lanes: LaneShared,
    /// The piano roll's notes: their source, ids and instances (`piano_roll`).
    pub(crate) notes: NoteShared,
    /// The piano roll's focus steps (`focus_steps`).
    pub(crate) focus_steps: FocusStepShared,
    /// The graphs' sources and registered parts (`graphs`).
    pub(crate) graphs: GraphShared,
    /// Each generator mark instance's slot, (sequencer id, mark key), as of
    /// the last generator sync (`generators`; exact, where `gid` is an f64).
    pub(super) generator_marks: HashMap<InstanceId, (u64, String)>,
}

type VariantKey = sequencer::plock_variants::PlockVariantKey;
type ProcessSends = HashMap<(usize, u64), sequencer::process::ProcessEffectiveSend>;

/// Per-tick snapshots ([`KindsShared::tick`]), each taken on first use.
#[derive(Default)]
pub(super) struct TickMemo {
    /// `selection.tracks` (`track.in-selection`).
    selected_tracks: Option<HashSet<usize>>,
    /// Per track position, the step its p-locks show (`send.display`,
    /// `locked`, `process-value`).
    display_steps: HashMap<usize, Option<usize>>,
    /// The longest pattern's length, the grid `track.playhead-row` lights.
    grid_rows: Option<usize>,
    /// Active trigless lock-hold values at `audio_rendered_sample`, snapshotted
    /// at most once per UI tick when any parallel p-lock sequencer holds locks.
    live_locks: Option<HashMap<sequencer::sequencer::LiveLockTarget, f32>>,
}

/// Active trigless lock-hold value for `target` on `track` during playback,
/// unless the user has manually selected a step on `track` for step-p-lock
/// editing. Cached once per tick in `TickMemo` (zero mutex locks when no lock
/// holds are active).
pub(super) fn live_lock_value(
    sources: &KindsHandles,
    shared: &RefCell<KindsShared>,
    track: usize,
    target: sequencer::sequencer::LiveLockTarget,
) -> Option<f32> {
    if !sources.state.is_playing() || !sources.state.has_live_lock_holds() {
        return None;
    }
    if sources.current_track.load(Ordering::Relaxed) == track
        && selected_plock_step(&sources.selected_steps).is_some()
    {
        return None;
    }
    let sample = sources.state.audio_rendered_sample();
    if let Some(tick) = shared.borrow_mut().tick.as_mut() {
        let map = tick
            .live_locks
            .get_or_insert_with(|| sources.state.active_live_lock_values_at(sample));
        return map.get(&target).copied();
    }
    sources.state.live_lock_value_at(target, sample)
}

/// A per-track cache under its [`PlockKey`] and the descriptor it read
/// against (0 when none does).
pub(super) type PlockCache<K, V> = HashMap<K, (PlockKey, usize, Rc<V>)>;

/// `cache(shared)`'s entry at `at` when it was read under `key` and `desc`,
/// else `read()`, cached (counting a panel scan).
pub(super) fn plock_cached<K: Eq + std::hash::Hash, V>(
    shared: &RefCell<KindsShared>,
    cache: fn(&mut KindsShared) -> &mut PlockCache<K, V>,
    at: K,
    (key, desc): (PlockKey, usize),
    read: impl FnOnce() -> V,
) -> Rc<V> {
    if let Some((cached, read_at, value)) = cache(&mut shared.borrow_mut()).get(&at) {
        if *cached == key && *read_at == desc {
            return value.clone();
        }
    }
    let value = Rc::new(read());
    let mut shared = shared.borrow_mut();
    shared.panel_scans += 1;
    cache(&mut shared).insert(at, (key, desc, value.clone()));
    value
}

impl KindsShared {
    pub(super) fn count(&mut self, key: FieldKey) {
        *self.computed.entry(key).or_default() += 1;
    }

    /// Copy the tick's meter cache (pruned to the track and bus counts) and
    /// the solo state.
    /// The modulation sample only while a modulation field is observed
    /// (`mod_display`): an unobserved tick neither compares nor copies it.
    pub(super) fn copy_meters(
        &mut self,
        app: &app::App,
        meters: &KindsMeters<'_>,
        mod_display: bool,
    ) {
        copy_prefix(&mut self.peaks, meters.tracks, app.tracks.len());
        copy_prefix(
            &mut self.modulator_phases,
            meters.modulator_phases,
            app.tracks.len(),
        );
        copy_prefix(
            &mut self.modulator_levels,
            meters.modulator_levels,
            app.tracks.len(),
        );
        copy_prefix(&mut self.bus_peaks, meters.buses, app.buses.len());
        self.master_peaks = meters.master;
        self.cpu_load = meters.cpu_load;
        self.solo = Some(app.solo_audibility());
        if &self.mod_ports != meters.mod_ports {
            self.mod_ports.clone_from(meters.mod_ports);
        }
        self.overloaded = meters.overloaded;
        let triggers = &meters.pad_triggers[..app.tracks.len().min(meters.pad_triggers.len())];
        if self.pad_triggers.as_slice() != triggers {
            self.pad_triggers.clear();
            self.pad_triggers.extend_from_slice(triggers);
        }
        let overrides = app.macro_engine.overrides();
        if &self.macro_overrides != overrides {
            self.macro_overrides.clone_from(overrides);
        }
        self.automated = app.automated_params();
        if mod_display && &self.mod_display != meters.mod_display {
            self.mod_display.clone_from(meters.mod_display);
        }
    }
}

/// Make `cache` the first `len` of `levels` (fewer when it is shorter),
/// copying only when they differ.
fn copy_prefix<T: Copy + PartialEq>(cache: &mut Vec<T>, levels: &[T], len: usize) {
    let levels = &levels[..len.min(levels.len())];
    if cache.as_slice() != levels {
        cache.clear();
        cache.extend_from_slice(levels);
    }
}

/// What host kinds read outside the `App`: the shared live state and the UI
/// epochs. The event loop's [`SharedHandles`] holds all of it
/// ([`KindsHandles::of`]); headless capture, which has no `SharedHandles`,
/// builds one from its own handles. The reader hook keeps the first one it
/// is installed with.
#[derive(Clone)]
pub(crate) struct KindsHandles {
    pub(crate) state: Arc<SequencerState>,
    pub(crate) current_track: Arc<AtomicUsize>,
    pub(crate) selected_steps: Arc<Mutex<HashSet<usize>>>,
    pub(crate) active_delete_target: Arc<Mutex<Option<ActiveDeleteTarget>>>,
    pub(crate) active_delete_target_version: Arc<AtomicUsize>,
    pub(crate) record_armed: Arc<Mutex<Vec<bool>>>,
    pub(crate) recording: Arc<AtomicBool>,
    pub(crate) master_recording: Arc<AtomicBool>,
    pub(crate) selected_tracks: Arc<Mutex<HashSet<usize>>>,
    pub(crate) track_collapsed: Arc<Mutex<Vec<bool>>>,
    pub(crate) ui_epoch: Arc<AtomicUsize>,
    pub(crate) fx_epoch: Arc<AtomicUsize>,
    /// Its per-track p-lock revisions say a p-lock may have moved (the step
    /// p-lock render, `has-locks`: [`KindsHandles::plock_key`]).
    pub(crate) ui_invalidations: Arc<UiInvalidationQueue>,
    pub(crate) step_print: Arc<Mutex<StepPrintState>>,
    /// While a deadline in it lies ahead, the view does not follow the
    /// playhead (`selection.auto-follow`).
    pub(crate) auto_follow_override_until: Arc<Mutex<Option<Instant>>>,
    /// The drum rack the live keyboard plays as pads, by group id
    /// (`group.armed`).
    pub(crate) armed_rack: Arc<Mutex<Option<u64>>>,
    /// The `App`'s buses as the natives see them (bus effect params).
    pub(crate) bus_state: Arc<Mutex<Vec<app::BusChannelState>>>,
    /// The neural neurons selected for step editing: a selected neuron's
    /// output override shows in `param.value` (as the legacy fields).
    pub(crate) selected_neural_neurons: sequencer::lisp_host::SharedSelectedNeuralNeurons,
    /// The piano roll's selected notes, by item id (`note.selected`).
    pub(crate) piano_roll_selection: Arc<Mutex<HashSet<u64>>>,
}

impl KindsHandles {
    pub(crate) fn of(shared: &SharedHandles) -> Self {
        Self {
            state: shared.state.clone(),
            current_track: shared.current_track.clone(),
            selected_steps: shared.selected_steps.clone(),
            active_delete_target: shared.active_delete_target.clone(),
            active_delete_target_version: shared.active_delete_target_version.clone(),
            record_armed: shared.record_armed.clone(),
            recording: shared.recording.clone(),
            master_recording: shared.master_recording.clone(),
            selected_tracks: shared.selected_tracks.clone(),
            track_collapsed: shared.track_collapsed.clone(),
            ui_epoch: shared.ui_epoch.clone(),
            fx_epoch: shared.fx_epoch.clone(),
            ui_invalidations: shared.ui_invalidations.clone(),
            step_print: shared.step_print.clone(),
            auto_follow_override_until: shared.auto_follow_override_until.clone(),
            armed_rack: shared.armed_rack.clone(),
            bus_state: shared.bus_state.clone(),
            selected_neural_neurons: shared.selected_neural_neurons.clone(),
            piano_roll_selection: shared.piano_roll_selection.clone(),
        }
    }

    /// Handles to an empty one-track sequencer, for tests that run a sync
    /// with no host (the presented views read none of them).
    #[cfg(test)]
    pub(crate) fn detached() -> Self {
        Self {
            state: Arc::new(SequencerState::new(1, Vec::new())),
            current_track: Default::default(),
            selected_steps: Default::default(),
            active_delete_target: Default::default(),
            active_delete_target_version: Default::default(),
            record_armed: Default::default(),
            recording: Default::default(),
            master_recording: Default::default(),
            selected_tracks: Default::default(),
            track_collapsed: Default::default(),
            ui_epoch: Default::default(),
            fx_epoch: Default::default(),
            ui_invalidations: Arc::new(UiInvalidationQueue::new()),
            step_print: Default::default(),
            auto_follow_override_until: Default::default(),
            armed_rack: Default::default(),
            bus_state: Default::default(),
            selected_neural_neurons: Default::default(),
            piano_roll_selection: Default::default(),
        }
    }

    pub(super) fn track_exists(&self, track: usize) -> bool {
        track < self.state.active_track_count()
    }

    pub(super) fn num_steps(&self, track: usize) -> usize {
        self.state.pattern.track_params[track]
            .get_num_steps()
            .min(MAX_STEPS)
    }

    /// Step `step` lies outside the live pattern's loop (clip-edit-target
    /// spec §5.2): it keeps its notes and does not play.
    pub(super) fn outside_loop(&self, track: usize, step: usize) -> bool {
        let (start, end) = self.loop_window(track);
        step < start || step >= end
    }

    /// The live pattern's loop `[start, end)` inside its length.
    pub(super) fn loop_window(&self, track: usize) -> (usize, usize) {
        let params = &self.state.pattern.track_params[track];
        sequencer::sequencer::effective_loop_window(
            params.get_loop_start(),
            params.get_loop_end(),
            self.num_steps(track),
        )
    }

    /// A step's parameter (`held` has none: see [`track_held_steps`]).
    pub(super) fn step_param(&self, track: usize, step: usize, param: StepParam) -> f64 {
        self.state.pattern.step_data[track].get(step, param) as f64
    }

    /// Whether a print may hold: the transport plays and records.
    fn print_gate(&self) -> bool {
        self.state.transport.playing.load(Ordering::Relaxed)
            && self.recording.load(Ordering::Relaxed)
    }

    /// The value the print latch writes for `target` on `track` while it
    /// prints (`param.printing`): the held control shows it, not the value
    /// it snaps back to between the steps the latch passes.
    pub(super) fn print_latch(&self, track: usize, target: PrintTarget) -> Option<f32> {
        if !self.print_gate() {
            return None;
        }
        self.step_print.lock().unwrap().latched(track, target)
    }

    /// The step whose fields show the print latch's step params while it
    /// prints on `track`: the step the step panel edits
    /// (`selection.edit-step`, whose pickers the latch is held from).
    pub(super) fn print_step<S: KindStore>(&self, store: &S, track: usize) -> Option<usize> {
        if !self.print_gate()
            || self.current_track.load(Ordering::Relaxed) != track
            || !self.step_print.lock().unwrap().armed_on(track)
        {
            return None;
        }
        let cursor = fx_step_cursor_value(store.global(FX_STEP_CURSOR_GLOBAL));
        let selected = selected_plock_step(&self.selected_steps);
        Some(fx_step_cursor(self.num_steps(track), cursor, selected).1)
    }

    /// A step's parameter as its field shows it: the print latch's value on
    /// `print_step` ([`Self::print_step`]), else the step's own.
    pub(super) fn shown_step_param(
        &self,
        track: usize,
        step: usize,
        param: StepParam,
        print_step: Option<usize>,
    ) -> f64 {
        let latched = (print_step == Some(step))
            .then(|| self.print_latch(track, PrintTarget::Step(param)))
            .flatten();
        latched.map_or_else(|| self.step_param(track, step, param), f64::from)
    }

    /// The step whose p-locks `track`'s controls show: on the current track
    /// the selected step, else the playing one; none on other tracks (like
    /// the legacy `track-N-bus-M-send`).
    pub(super) fn plock_display_step(&self, track: usize) -> Option<usize> {
        (self.current_track.load(Ordering::Relaxed) == track)
            .then(|| {
                displayed_plock_step(
                    &self.state,
                    track,
                    selected_plock_step(&self.selected_steps),
                )
            })
            .flatten()
    }

    pub(super) fn playing_step(&self, track: usize) -> Option<usize> {
        self.state
            .transport
            .playing
            .load(Ordering::Relaxed)
            .then(|| track_active_playhead_step(&self.state, track))
    }

    /// The longest pattern's length (at least 1): the height of a grid
    /// where a shorter track repeats down its column (a tracker's).
    fn grid_rows(&self) -> usize {
        (0..self.state.active_track_count())
            .map(|track| self.num_steps(track).max(1))
            .max()
            .unwrap_or(1)
    }

    /// The row `track`'s playhead lights on a grid `rows` tall
    /// ([`Self::grid_rows`]): the transport's step modulo the grid height
    /// when that copy is the one playing (its row modulo the track's length
    /// is the track's own step), else the track's own step (another
    /// timebase, an off-grid launch). None while stopped.
    fn playhead_row(&self, track: usize, rows: usize) -> Option<usize> {
        let step = self.playing_step(track)?;
        let row = self.state.transport.playhead.load(Ordering::Relaxed) as usize % rows;
        Some(match row % self.num_steps(track).max(1) == step {
            true => row,
            false => step,
        })
    }

    /// Whether the step selection applies to `track`: the current track,
    /// or one of a rack-wide selection's tracks while its delete target is
    /// armed (like the legacy step-selection publish).
    fn selection_covers(&self, track: usize) -> bool {
        self.current_track.load(Ordering::Relaxed) == track
            || matches!(
                &*self.active_delete_target.lock().unwrap(),
                Some(ActiveDeleteTarget::TrackSteps { tracks }) if tracks.contains(&track)
            )
    }
}

/// Whether `track` is the current track or one of `selection.tracks` (the
/// selection set read once per tick).
fn in_selection(sources: &KindsHandles, shared: &RefCell<KindsShared>, track: usize) -> bool {
    if sources.current_track.load(Ordering::Relaxed) == track {
        return true;
    }
    let read = || sources.selected_tracks.lock().unwrap().clone();
    match shared.borrow_mut().tick.as_mut() {
        Some(tick) => tick
            .selected_tracks
            .get_or_insert_with(read)
            .contains(&track),
        None => sources.selected_tracks.lock().unwrap().contains(&track),
    }
}

/// [`KindsHandles::grid_rows`], once per tick (every observing track's
/// `playhead-row` shares it).
fn grid_rows(sources: &KindsHandles, shared: &RefCell<KindsShared>) -> usize {
    let memo = shared
        .borrow()
        .tick
        .as_ref()
        .and_then(|tick| tick.grid_rows);
    if let Some(rows) = memo {
        return rows;
    }
    let rows = sources.grid_rows();
    if let Some(tick) = shared.borrow_mut().tick.as_mut() {
        tick.grid_rows = Some(rows);
    }
    rows
}

/// [`KindsHandles::plock_display_step`], once per track per tick.
pub(super) fn display_step(
    sources: &KindsHandles,
    shared: &RefCell<KindsShared>,
    track: usize,
) -> Option<usize> {
    let memo = shared
        .borrow()
        .tick
        .as_ref()
        .map(|tick| tick.display_steps.get(&track).copied());
    if let Some(Some(step)) = memo {
        return step;
    }
    let step = sources.plock_display_step(track);
    if let Some(tick) = shared.borrow_mut().tick.as_mut() {
        tick.display_steps.insert(track, step);
    }
    step
}

/// `step.timebase`: the timebase step `step` of `track` plays at, its
/// timebase p-lock's when it has one, else the track's own.
pub(super) fn step_timebase_label(state: &SequencerState, track: usize, step: usize) -> &'static str {
    (state.pattern.timebase_plocks.get(track))
        .and_then(|locks| locks.get(step))
        .unwrap_or_else(|| state.pattern.track_params[track].get_timebase())
        .label()
}

/// `track.setting-locks`: the settings (timebase, swing, swing resolution)
/// a p-lock of `track` supplies at the displayed `step`, as `{:name
/// :value}` rows (what the legacy `tp-timebase`, `tp-swing` and
/// `tp-swing-resolution` showed in place of the track's own values).
fn track_setting_locks(state: &SequencerState, track: usize, step: Option<usize>) -> Value {
    let pattern = &state.pattern;
    let row = |name: &str, value| {
        crate::values::map_value([("name", Value::String(name.to_string())), ("value", value)])
    };
    let Some(step) = step else {
        return list_value([]);
    };
    let timebase = (pattern.timebase_plocks.get(track))
        .and_then(|locks| locks.get(step))
        .map(|timebase| row("timebase", Value::String(timebase.label().to_string())));
    let swing = (pattern.swing_plocks.get(track))
        .and_then(|locks| locks.get(step))
        .map(|swing| row("swing", number(f64::from(swing))));
    let resolution = (pattern.swing_resolution_plocks.get(track))
        .and_then(|locks| locks.get(step))
        .map(|resolution| {
            row(
                "swing-resolution",
                Value::String(resolution.label().to_string()),
            )
        });
    list_value([timebase, swing, resolution].into_iter().flatten())
}

/// The buses some step of `track` locks a send to, cached per track under
/// its [`PlockKey`] and step count (`send.has-locks`).
fn send_locks(
    sources: &KindsHandles,
    shared: &RefCell<KindsShared>,
    track: usize,
) -> Rc<HashSet<BusId>> {
    let num_steps = sources.num_steps(track);
    plock_cached(
        shared,
        |shared| &mut shared.send_locks,
        track,
        (sources.plock_key(track), num_steps),
        || sources.state.pattern.track_send_plocks[track].locked_destinations(num_steps),
    )
}

/// The scheduler's last send writes, copied when their version moves.
fn process_sends(sources: &KindsHandles, shared: &RefCell<KindsShared>) -> Rc<ProcessSends> {
    let version = sources.state.process_effective_params_version();
    if let Some((seen, sends)) = &shared.borrow().process_sends {
        if *seen == version {
            return sends.clone();
        }
    }
    let sends = Rc::new(sources.state.process_effective_sends());
    shared.borrow_mut().process_sends = Some((version, sends.clone()));
    sends
}

/// A live field's current value (see [`Feed::Live`]); `None` for anything
/// else, and for a field a schema mismatch skips. Counts the computation.
pub(super) fn live_value<S: KindStore>(
    store: &mut S,
    sources: &KindsHandles,
    shared: &RefCell<KindsShared>,
    id: InstanceId,
    field: &str,
) -> Option<Value> {
    let kind = store.kind_of(id)?;
    let key = *LIVE_KEYS
        .iter()
        .find(|(live_kind, live_field)| *live_kind == kind && *live_field == field)?;
    if shared.borrow().skip.contains(&key) {
        return None;
    }
    let value = match key.0 {
        TRACK => {
            let track = *store.key_of(id)?.first()? as usize;
            if !sources.track_exists(track) {
                return None;
            }
            let params = &sources.state.pattern.track_params[track];
            match key {
                // Where automation has it, as a fader follows it in the mixer.
                f::TRACK_VOLUME => {
                    let key = sequencer::macro_engine::MacroParamKey::TrackVolume { track };
                    let automated = shared.borrow().macro_overrides.get(&key).copied();
                    number(automated.unwrap_or_else(|| params.get_volume()))
                }
                f::TRACK_MUTED => Value::Bool(params.is_muted()),
                // Effective mute, like the legacy `track-muted-effective`.
                f::TRACK_AUDIBLE => Value::Bool(
                    !params.is_muted()
                        && !shared
                            .borrow()
                            .solo
                            .as_ref()
                            .is_some_and(|solo| solo.track_is_muted(params)),
                ),
                f::TRACK_ARMED => Value::Bool(
                    sources
                        .record_armed
                        .lock()
                        .unwrap()
                        .get(track)
                        .copied()
                        .unwrap_or(false),
                ),
                f::TRACK_SELECTED => {
                    Value::Bool(sources.current_track.load(Ordering::Relaxed) == track)
                }
                // The selection highlight, like the legacy `track-selected-N`.
                f::TRACK_IN_SELECTION => Value::Bool(in_selection(sources, shared, track)),
                f::TRACK_NUM_STEPS => number(sources.num_steps(track) as f64),
                // The pattern's loop (clip-edit-target spec §5.2), inside
                // its length: the window that plays.
                f::TRACK_LOOP_START => number(sources.loop_window(track).0 as f64),
                f::TRACK_LOOP_END => number(sources.loop_window(track).1 as f64),
                f::TRACK_STEPS => {
                    let num_steps = sources.num_steps(track);
                    track_steps(store, id, num_steps)
                }
                f::TRACK_PEAK => {
                    number(stereo_level_max(*shared.borrow().peaks.get(track)?))
                }
                f::TRACK_PEAK_L => number(shared.borrow().peaks.get(track)?[0]),
                f::TRACK_PEAK_R => number(shared.borrow().peaks.get(track)?[1]),
                f::TRACK_PAN => number(params.heard_pan()),
                f::TRACK_SOLOED => Value::Bool(params.is_solo()),
                f::TRACK_POOL_VOICE => {
                    Value::Bool(sources.state.audio_player_slots().pool.is_voice_track(track))
                }
                f::TRACK_COLLAPSED => Value::Bool(
                    sources
                        .track_collapsed
                        .lock()
                        .unwrap()
                        .get(track)
                        .copied()
                        .unwrap_or(false),
                ),
                f::TRACK_PLAYHEAD => {
                    number(sources.playing_step(track).map_or(-1.0, |step| step as f64))
                }
                f::TRACK_TRIGGERED => {
                    Value::Bool(shared.borrow().pad_triggers.get(track).copied().unwrap_or(false))
                }
                f::TRACK_PLAYHEAD_PAGE => number(
                    sources
                        .playing_step(track)
                        .map_or(-1.0, |step| (step / PAGE_SIZE) as f64),
                ),
                f::TRACK_LENGTH_STEP => number(
                    track_process_length_step(&sources.state, track)
                        .map_or(-1.0, |step| step as f64),
                ),
                f::TRACK_PLAYHEAD_ROW => {
                    let rows = grid_rows(sources, shared);
                    number(
                        sources
                            .playhead_row(track, rows)
                            .map_or(-1.0, |row| row as f64),
                    )
                }
                f::TRACK_STEP_PARAMS_IN_USE => step_param_names(step_params_in_use(
                    &sources.state,
                    track,
                    sources.num_steps(track),
                )),
                f::TRACK_TIMEBASE => Value::String(params.get_timebase().label().to_string()),
                f::TRACK_MOD_OUT_LEVEL => {
                    let shared = shared.borrow();
                    number(
                        shared
                            .mod_ports
                            .track_outputs
                            .get(track)
                            .map_or(0.0, |outputs| outputs[0]),
                    )
                }
                f::TRACK_BAR_TRANSPOSES => {
                    let bars =
                        track_bar_transposes(&sources.state, track, sources.num_steps(track));
                    list_value(bars.iter().map(|semitones| number(*semitones)))
                }
                f::TRACK_DELETE_TARGET => {
                    let target = sources.active_delete_target.lock().unwrap();
                    Value::Bool(mixer_track_delete_target_selected(target.as_ref(), track))
                }
                f::TRACK_SETTING_LOCKS => {
                    let step = display_step(sources, shared, track);
                    track_setting_locks(&sources.state, track, step)
                }
                f::TRACK_LATCHED => Value::Bool(song_lane_latched(
                    sources.state.arrangement_override_mask(),
                    track,
                )),
                f::TRACK_VARIANTS => {
                    owner_variants(store, sources, shared, (id, id), track, VariantScope::Steps)
                }
                f::TRACK_ACTIVE_NOTES => graph_live_value(store, sources, shared, id, key)?,
                key if mod_input(&f::TRACK_MOD_OUT, key).is_some() => {
                    let output = mod_input(&f::TRACK_MOD_OUT, key)?;
                    let shared = shared.borrow();
                    let outputs = shared.mod_ports.track_outputs.get(track);
                    number(outputs.map_or(0.0, |outputs| outputs[output]))
                }
                key => {
                    let input = mod_input(&f::TRACK_MOD_IN, key)?;
                    let shared = shared.borrow();
                    let inputs = shared.mod_ports.track_inputs.get(track);
                    number(inputs.map_or(0.0, |inputs| inputs[input]))
                }
            }
        }
        STEP => {
            let &[parent, step] = store.key_of(id)? else {
                return None;
            };
            let track = *store.key_of(parent)?.first()? as usize;
            let step = step as usize;
            if !sources.track_exists(track) {
                return None;
            }
            match key {
                f::STEP_ACTIVE => {
                    Value::Bool(sources.state.pattern.patterns[track].is_active(step))
                }
                f::STEP_PLAYING => Value::Bool(sources.playing_step(track) == Some(step)),
                f::STEP_SELECTED => Value::Bool(
                    step < sources.num_steps(track)
                        && sources.selection_covers(track)
                        && sources.selected_steps.lock().unwrap().contains(&step),
                ),
                f::STEP_HELD => {
                    Value::Bool(track_step_duration_covered(&sources.state, track, step))
                }
                f::STEP_HELD_PAD => {
                    let held = track_step_duration_covered(&sources.state, track, step);
                    let print_step = sources.print_step(&*store, track);
                    let variant =
                        sources.shown_step_param(track, step, StepParam::Variant, print_step);
                    number(pack_held_pad(held, sources.outside_loop(track, step), variant))
                }
                f::STEP_PLOCKED | f::STEP_LOCK_KIND | f::STEP_VARIANT_COLOR => {
                    track_plock_render(sources, shared, track)
                        .get(step)?
                        .field(key)?
                }
                f::STEP_TIMEBASE => {
                    Value::String(step_timebase_label(&sources.state, track, step).to_string())
                }
                // Only the step diff sees a flip; a fresh read predates any.
                f::STEP_TOGGLED_AT => number(STEP_NEVER_TOGGLED),
                f::STEP_VARIANT => {
                    let vid = track_plock_render(sources, shared, track)
                        .get(step)?
                        .variant;
                    step_variant(store, sources, shared, (parent, track), vid)
                }
                _ => {
                    let param = step_param_named(key.1)?;
                    let print_step = sources.print_step(&*store, track);
                    number(sources.shown_step_param(track, step, param, print_step))
                }
            }
        }
        SEND => {
            let &[parent, bus] = store.key_of(id)? else {
                return None;
            };
            let track = *store.key_of(parent)?.first()? as usize;
            if !sources.track_exists(track) {
                return None;
            }
            let (state, bus) = (&sources.state, BusId(bus));
            let shown = || {
                let step = display_step(sources, shared, track);
                if let Some(locked) = track_send_lock(state, track, bus, step) {
                    return locked;
                }
                let key = sequencer::macro_engine::MacroParamKey::for_bus_send(track, bus);
                shared
                    .borrow()
                    .macro_overrides
                    .get(&key)
                    .copied()
                    .unwrap_or_else(|| track_send_base(state, track, bus))
            };
            match key {
                f::SEND_AMOUNT => number(track_send_base(state, track, bus)),
                f::SEND_DISPLAY => number(shown()),
                f::SEND_LOCKED => {
                    let step = display_step(sources, shared, track);
                    Value::Bool(track_send_lock(state, track, bus, step).is_some())
                }
                f::SEND_HAS_LOCKS => Value::Bool(send_locks(sources, shared, track).contains(&bus)),
                f::SEND_PROCESS_MAPPED => {
                    let bound = panel::process_bound_sends(sources, shared, track);
                    Value::Bool(bound.contains(&bus.0))
                }
                // The level a process last wrote, else the level shown.
                f::SEND_PROCESS_VALUE => {
                    let written = process_sends(sources, shared).get(&(track, bus.0)).copied();
                    let written = written.filter(|_| {
                        panel::process_bound_sends(sources, shared, track).contains(&bus.0)
                    });
                    number(written.map_or_else(shown, |written| written.value))
                }
                _ => return None,
            }
        }
        DEVICE => {
            let device = shared.borrow().devices.get(&id)?.clone();
            match key {
                f::DEVICE_PLAYHEAD => number(device.sampler.as_ref().map_or(0.0, |s| s.seconds())),
                f::DEVICE_DELETE_TARGET => Value::Bool(device_delete_target(sources, &device)),
                f::DEVICE_NODE_ID => device_node_id(sources, &device),
                f::DEVICE_LATENCY_SAMPLES => number(device_latency_samples(sources, &device) as f64),
                f::DEVICE_LATENCY_MS => number(device_latency_ms(sources, shared, &device)),
                f::DEVICE_MOD_PHASES => {
                    panel::numbers(&device_mod_phases(sources, shared, &device))
                }
                f::DEVICE_KEY_LOCKED_NOTES => {
                    key_locked_notes(sources, shared, &device, panel::numbers)
                }
                f::DEVICE_VARIANTS => device_variants(store, sources, shared, id, &device),
                key if is_strip_field(key) => device_strip_field(sources, shared, &device, key)?,
                f::DEVICE_MODULATOR_PHASE => number(device_modulator_meter(shared, &device, true)),
                f::DEVICE_MODULATOR_LEVEL => number(device_modulator_meter(shared, &device, false)),
                key if is_table_field(key) => table_field(sources, shared, &device, key)?,
                _ => return None,
            }
        }
        TENSOR => {
            let &[device_id, index] = store.key_of(id)? else {
                return None;
            };
            let device = shared.borrow().devices.get(&device_id)?.clone();
            tensor_live_value(sources, &device, index as usize, key)?
        }
        VARIANT => variant_live_value(store, sources, shared, id, key)?,
        PROCESS | STATE_CELL => lane_live_value(sources, shared, id, key)?,
        GRAPH | GRAPH_NODE => graph_live_value(store, sources, shared, id, key)?,
        TABLE_EDITOR => table_editor_live_value(store, sources, shared, key)?,
        NETWORK | NEURON => neural_live_value(store, sources, id, key)?,
        GENERATOR_MARK => generator_mark_value(sources, shared, id, key)?,
        RACK_MACRO => rack_macro_live_value(store, sources, shared, id, key)?,
        PARAM => {
            let &[device_id, index] = store.key_of(id)? else {
                return None;
            };
            let device = shared.borrow().devices.get(&device_id)?.clone();
            param_live_value(sources, shared, &device, index as usize, key)?
        }
        BUS => {
            let bus = *store.key_of(id)?.first()? as usize;
            let shared = shared.borrow();
            match key {
                f::BUS_PEAK => number(stereo_level_max(*shared.bus_peaks.get(bus)?)),
                f::BUS_PEAK_L => number(shared.bus_peaks.get(bus)?[0]),
                f::BUS_PEAK_R => number(shared.bus_peaks.get(bus)?[1]),
                key => {
                    let input = mod_input(&f::BUS_MOD_IN, key)?;
                    let bus_id = *shared.bus_ids.get(bus)?;
                    let ports = &shared.mod_ports.bus_inputs;
                    let inputs = ports.iter().find(|(id, _)| *id == bus_id);
                    number(inputs.map_or(0.0, |(_, inputs)| inputs[input]))
                }
            }
        }
        CELL => {
            let &[parent, pattern] = store.key_of(id)? else {
                return None;
            };
            let track = *store.key_of(parent)?.first()? as usize;
            if !sources.track_exists(track) {
                return None;
            }
            match key {
                f::CELL_QUEUED => {
                    // An audio track's cells are its clips: queued = armed.
                    let armed = sources.state.audio_player_slots().board.status(track).armed_clip;
                    Value::Bool(
                        queued_track_clip(&sources.state, track) == Some(pattern)
                            || (armed != 0 && armed == pattern),
                    )
                }
                f::CELL_SELECTED => {
                    let target = sources.active_delete_target.lock().unwrap();
                    Value::Bool(track_pattern_cell_selected(target.as_ref(), track, pattern))
                }
                _ => return None,
            }
        }
        GROUP => {
            let group = *store.key_of(id)?.first()? as usize;
            let gid = *shared.borrow().group_gids.get(group)?;
            match key {
                f::GROUP_ARMED => Value::Bool(*sources.armed_rack.lock().unwrap() == Some(gid)),
                f::GROUP_DELETE_TARGET => Value::Bool(
                    *sources.active_delete_target.lock().unwrap()
                        == Some(ActiveDeleteTarget::MixerGroup { group_id: gid }),
                ),
                _ => return None,
            }
        }
        PAD => {
            let shared = shared.borrow();
            // A member's pads share its light; the variant its last hit
            // played picks which of them shows it.
            let (track, variant) = *shared.pad_tracks.get(&id)?;
            let lit = shared.pad_triggers.get(track).copied().unwrap_or(false);
            let last = (sources.state.transport.trigger_variant.get(track))
                .map_or(0, |slot| slot.load(Ordering::Relaxed));
            Value::Bool(lit && last == variant)
        }
        ROUTE => {
            let connection = *shared.borrow().routes.get(&id)?;
            let target = sources.active_delete_target.lock().unwrap();
            Value::Bool(target.as_ref() == Some(&mod_route_delete_target(&connection)))
        }
        _ => match key {
            f::TRANSPORT_PLAYING => {
                Value::Bool(sources.state.transport.playing.load(Ordering::Relaxed))
            }
            f::TRANSPORT_RECORDING => Value::Bool(sources.recording.load(Ordering::Relaxed)),
            f::TRANSPORT_BPM => number(sources.state.transport.bpm.load(Ordering::Relaxed)),
            f::TRANSPORT_POSITION => {
                number(sources.state.transport.playhead.load(Ordering::Relaxed))
            }
            f::TRANSPORT_METRONOME => Value::Bool(
                sources
                    .state
                    .transport
                    .metronome_enabled
                    .load(Ordering::Relaxed),
            ),
            f::TRANSPORT_ROLL_MODE => {
                Value::Bool(sources.state.transport.roll_mode.load(Ordering::Relaxed))
            }
            f::TRANSPORT_RECORD_QUANTIZE => {
                let raw = sources
                    .state
                    .transport
                    .record_quantize
                    .load(Ordering::Relaxed);
                let quantize = sequencer::record_quantize::RecordQuantize::from_atomic(raw as u8);
                Value::String(quantize.transport_label().to_string())
            }
            f::TRANSPORT_RECORD_TARGET => Value::String(
                if sources.state.transport.record_into_takes.load(Ordering::Relaxed) {
                    "take"
                } else {
                    "pattern"
                }
                .to_string(),
            ),
            f::TRANSPORT_TAKE_OVERDUB => {
                Value::Bool(sources.state.transport.take_overdub.load(Ordering::Relaxed))
            }
            f::MASTER_PEAK_L => number(shared.borrow().master_peaks.0),
            f::MASTER_PEAK_R => number(shared.borrow().master_peaks.1),
            f::MASTER_RECORDING => Value::Bool(sources.master_recording.load(Ordering::Relaxed)),
            f::ENGINE_CPU_LOAD => number(shared.borrow().cpu_load),
            f::ENGINE_LATENCY_MS => number(sources.state.pdc_latency_seconds() as f64 * 1000.0),
            f::ENGINE_OVERLOADED => Value::Bool(shared.borrow().overloaded),
            f::TRANSPORT_ROLL_RATE => {
                let raw = sources.state.transport.roll_rate.load(Ordering::Relaxed);
                Value::String(roll_rate_label(raw).to_string())
            }
            f::TRANSPORT_SEQUENCE_ROLLING => Value::Bool(
                sources
                    .state
                    .transport
                    .sequence_rolling
                    .load(Ordering::Relaxed),
            ),
            f::TRANSPORT_TRACK_EVENTS => track_events_value(sources),
            f::TRANSPORT_PLOCK_EVENTS => plock_events_value(sources),
            f::TRANSPORT_TRACK_EVENTS_BEAT => number(sources.state.track_output_current_beat()),
            f::SONG_POSITION => {
                let position = song_position(&sources.state, shared.borrow().capture_head);
                number(displayed_song_position_beats(position))
            }
            f::SONG_MANUAL_LATCH => Value::Bool(song_manual_latch(&sources.state)),
            f::BROWSER_PREVIEW_PLAYING => Value::Bool(sequencer::audio::preview::is_playing()),
            // 0 while stopped.
            f::BROWSER_PREVIEW_POSITION => number(if sequencer::audio::preview::is_playing() {
                sequencer::audio::preview::position_seconds()
            } else {
                0.0
            }),
            f::RETRO_PLAYING => Value::Bool(sources.state.note_audition.generation() != 0),
            f::RETRO_POSITION => number(sources.state.note_audition.position()),
            f::RETRO_PLAYHEAD => number(sources.state.note_audition.playhead()),
            f::SONG_SCENE_LATCHED => Value::Bool(sources.state.song_scene_latch()),
            f::SELECTION_AUTO_FOLLOW => {
                Value::Bool(auto_follow_enabled(&sources.auto_follow_override_until))
            }
            f::SELECTION_STEPS => {
                let steps = selection_steps(store, sources);
                instance_list(steps.map_or_else(Vec::new, |(_, steps)| steps))
            }
            f::SELECTION_CURSOR_STEP | f::SELECTION_EDIT_STEP => {
                let (cursor, edit) = selection_cursor(store, sources);
                let step = if key == f::SELECTION_CURSOR_STEP {
                    cursor
                } else {
                    edit
                };
                instance_or_nil(step)
            }
            f::SELECTION_TRACK => {
                let track = sources.current_track.load(Ordering::Relaxed) as u64;
                instance_or_nil(store.keyed(TRACK, &[track]))
            }
            // The current track's `playhead-row` (-1 without one): a scalar
            // a view binds without reading `selection.track`.
            f::SELECTION_PLAYHEAD_ROW => {
                let track = sources.current_track.load(Ordering::Relaxed);
                let row = (sources.track_exists(track))
                    .then(|| sources.playhead_row(track, grid_rows(sources, shared)))
                    .flatten();
                number(row.map_or(-1.0, |row| row as f64))
            }
            f::PIANO_ROLL_PLAYHEAD => number(piano_roll_playhead(sources, shared)),
            f::SELECTION_TRACKS => {
                let tracks = sorted_selected_tracks(&sources.selected_tracks.lock().unwrap());
                instance_list(
                    tracks
                        .into_iter()
                        .filter_map(|track| store.keyed(TRACK, &[track as u64])),
                )
            }
            _ => return None,
        },
    };
    shared.borrow_mut().count(key);
    Some(value)
}

/// Which of the four mod inputs `key` is among `keys`.
fn mod_input(keys: &[FieldKey; 4], key: FieldKey) -> Option<usize> {
    keys.iter().position(|input| *input == key)
}

/// The bar transposes of `track`'s pattern, one per 16-step bar of its
/// `num_steps` (at least one).
fn track_bar_transposes(state: &SequencerState, track: usize, num_steps: usize) -> Vec<f64> {
    (0..bar_count(num_steps))
        .map(|bar| state.bar_transpose(track, bar) as f64)
        .collect()
}

/// The step params some active step of `track` holds off their default
/// (`t.step-params-in-use`): a bit per [`FOCUS_STEP_PARAMS`] entry.
pub(super) fn step_params_in_use(state: &SequencerState, track: usize, num_steps: usize) -> u32 {
    let (pattern, data) = (
        &state.pattern.patterns[track],
        &state.pattern.step_data[track],
    );
    let all = (1u32 << FOCUS_STEP_PARAMS.len()) - 1;
    let mut mask = 0;
    for step in (0..num_steps).filter(|step| pattern.is_active(*step)) {
        for (bit, (_, param)) in FOCUS_STEP_PARAMS.iter().enumerate() {
            if (data.get(step, *param) - param.default_value()).abs() > 1e-6 {
                mask |= 1 << bit;
            }
        }
        if mask == all {
            break;
        }
    }
    mask
}

/// The focus-step field names of the [`FOCUS_STEP_PARAMS`] entries in
/// `mask`, in its order.
pub(super) fn step_param_names(mask: u32) -> Value {
    let names = (FOCUS_STEP_PARAMS.iter().enumerate())
        .filter(|(bit, _)| mask & (1 << bit) != 0)
        .map(|(_, ((_, name), _))| text(name));
    list_value(names)
}

/// The current track's instance and its length, while it exists.
fn current_track<S: KindStore>(store: &S, sources: &KindsHandles) -> Option<(InstanceId, usize)> {
    let track = sources.current_track.load(Ordering::Relaxed);
    if !sources.track_exists(track) {
        return None;
    }
    let id = store.keyed(TRACK, &[track as u64])?;
    Some((id, sources.num_steps(track)))
}

/// Step `step` of a track (instance `track`, `num_steps` long), registering
/// the track's steps when it has none yet (spec D2).
pub(super) fn step_of<S: KindStore>(
    store: &mut S,
    track: InstanceId,
    num_steps: usize,
    step: usize,
) -> Option<InstanceId> {
    if step >= num_steps {
        return None;
    }
    if let Some(id) = store.keyed(STEP, &[track, step as u64]) {
        return Some(id);
    }
    track_steps(store, track, num_steps);
    store.keyed(STEP, &[track, step as u64])
}

/// The current track and its selected steps (`selection.steps`), in order.
fn selection_steps<S: KindStore>(
    store: &mut S,
    sources: &KindsHandles,
) -> Option<(InstanceId, Vec<InstanceId>)> {
    let (track, num_steps) = current_track(store, sources)?;
    let mut selected: Vec<usize> = sources
        .selected_steps
        .lock()
        .unwrap()
        .iter()
        .copied()
        .collect();
    selected.sort_unstable();
    let steps = selected
        .into_iter()
        .filter_map(|step| step_of(store, track, num_steps, step))
        .collect();
    Some((track, steps))
}

/// `selection.cursor-step` and `selection.edit-step`: the step under the
/// step cursor (the Lisp global the step panel moves) and the step the
/// panel edits, on the current track ([`fx_step_cursor`]).
fn selection_cursor<S: KindStore>(
    store: &mut S,
    sources: &KindsHandles,
) -> (Option<InstanceId>, Option<InstanceId>) {
    let Some((track, num_steps)) = current_track(store, sources) else {
        return (None, None);
    };
    let cursor = fx_step_cursor_value(store.global(FX_STEP_CURSOR_GLOBAL));
    let selected = selected_plock_step(&sources.selected_steps);
    let (cursor, edit) = fx_step_cursor(num_steps, cursor, selected);
    (
        step_of(store, track, num_steps, cursor),
        step_of(store, track, num_steps, edit),
    )
}

/// Install the reader hook that answers by-value reads of unobserved live
/// fields (and registers steps on a cold `t.steps`, params on the first
/// `d.params`). Anything but a live
/// field name returns `None` before any lookup.
pub(super) fn install_reader(
    rt: &mut Runtime,
    sources: Rc<KindsHandles>,
    shared: Rc<RefCell<KindsShared>>,
) {
    let reader: HostFieldReader = Rc::new(move |vm: &mut VM, id: InstanceId, field: &str| {
        if field == f::DEVICE_PARAMS.1 && vm.instance_kind(id) == Some(DEVICE) {
            // A model field, but registered on the first read.
            return cold_device_params(vm, &shared, id);
        }
        if field == f::PIANO_ROLL_NOTES.1 && vm.instance_kind(id) == Some(PIANO_ROLL) {
            // A model field, but registered on the first read.
            return cold_piano_roll_notes(vm, &sources, &shared);
        }
        if field == f::PIANO_ROLL_STEPS.1 && vm.instance_kind(id) == Some(PIANO_ROLL) {
            // A model field, but registered on the first read (`t.steps`
            // shares the name: a live field, answered below).
            return cold_piano_roll_steps(vm, &sources, &shared);
        }
        let parts = [
            f::GRAPH_NODE_PARAMS,
            f::GRAPH_NODE_EDGES,
            f::GRAPH_NODE_PROCESSES,
            f::GRAPH_EDGE_PARAMS,
        ];
        if parts.iter().any(|key| key.1 == field) {
            // `n.params`, `n.edges`, `n.processes` or `e.params`: model
            // fields, but registered on the first read (`t.processes` is a
            // track's, below).
            let kind = vm.instance_kind(id);
            let key = (parts.into_iter()).find(|key| key.1 == field && Some(key.0) == kind);
            if let Some(key) = key {
                return cold_graph_parts(vm, &sources, &shared, id, key);
            }
        }
        let lanes = [f::TRACK_PROCESSES, f::TRACK_LANES];
        if let Some(key) = lanes.into_iter().find(|key| key.1 == field) {
            if vm.instance_kind(id) == Some(TRACK) {
                // Model fields, but registered on the first read.
                return cold_track_lanes(vm, &sources, &shared, id, key);
            }
        }
        if !LIVE_KEYS.iter().any(|(_, live)| *live == field) {
            return None;
        }
        live_value(vm, &sources, &shared, id, field)
    });
    rt.set_host_field_reader(Some(reader));
}

/// `step.held-pad`, one shader float for the step grid: held (0/1) + 2 x
/// outside the loop (0/1) + 4 x the pad variant.
pub(super) fn pack_held_pad(held: bool, outside_loop: bool, variant: f64) -> f64 {
    f64::from(u8::from(held)) + 2.0 * f64::from(u8::from(outside_loop)) + 4.0 * variant.round().max(0.0)
}
