use super::*;

pub fn default_empty_effect_chain() -> Vec<EffectSlotState> {
    use crate::lisp_host::MAX_CUSTOM_FX;
    (0..MAX_CUSTOM_FX)
        .map(|_| EffectSlotState::empty())
        .collect()
}

/// Per-engine / per-pool voice counts plus a bitmap of the nonzero entries.
///
/// The audio callback walks these tables every block, and they are sized for
/// every possible engine or pool (over a thousand entries) while a project
/// uses a handful. Scanning the counts directly touches ~70 cold cache lines
/// per table per block; the bitmap is three. A nonzero count sets its bit
/// before the count is published and a zero count clears it after, so a
/// bitmap walk observes every count a full scan would.
pub struct VoiceCountTable {
    counts: Vec<AtomicU32>,
    live: Vec<AtomicU64>,
}

impl VoiceCountTable {
    pub fn new(len: usize) -> Self {
        Self {
            counts: (0..len).map(|_| AtomicU32::new(0)).collect(),
            live: (0..len.div_ceil(64)).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    pub fn len(&self) -> usize {
        self.counts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.counts.is_empty()
    }

    pub fn load(&self, idx: usize, order: Ordering) -> u32 {
        self.counts[idx].load(order)
    }

    pub fn store(&self, idx: usize, count: u32, order: Ordering) {
        let (word, bit) = (idx / 64, 1u64 << (idx % 64));
        if count != 0 {
            self.live[word].fetch_or(bit, Ordering::Release);
            self.counts[idx].store(count, order);
        } else {
            self.counts[idx].store(0, order);
            self.live[word].fetch_and(!bit, Ordering::Release);
        }
    }

    /// Indices whose count may be nonzero, ascending. Callers still load the
    /// count (it can be zero while a store races the walk).
    pub fn live_indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.live.iter().enumerate().flat_map(|(word_idx, word)| {
            let mut bits = word.load(Ordering::Acquire);
            std::iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                Some(word_idx * 64 + bit)
            })
        })
    }
}

pub struct PatternState {
    pub patterns: Vec<TrackPattern>,
    pub neural_reset_patterns: Vec<TrackPattern>,
    pub(super) scene_silenced: Vec<AtomicBool>,
    pub step_data: Vec<StepData>,
    pub chord_data: Vec<ChordData>,
    pub track_params: Vec<TrackParams>,
    pub effect_chains: Vec<Vec<EffectSlotState>>,
    pub midi_fx_slots: Vec<Vec<EffectSlotState>>,
    pub(super) scenes: RevisionedMutex<ProjectScenes>,
    /// The committed song (docs/song-mode-spec.md section 5), or `None` when
    /// the project has no song. Stored beside — not inside — `ProjectScenes`
    /// because several paths rebuild `ProjectScenes` wholesale from snapshots
    /// (`from_pattern_snapshots`) and would silently drop an embedded song.
    pub(super) song: Mutex<Option<ProjectSong>>,
    /// The committed arrangement (docs/arrangement-lane-model-spec.md 6), or
    /// `None` when the project has no arrangement. This is the *authored*
    /// model; `song` above is its compiled playback form, kept in lockstep by
    /// `set_committed_arrangement` (spec 7). Lives beside `song` for the same
    /// reason: `ProjectScenes` is rebuilt wholesale from snapshots.
    pub(super) arrangement: Mutex<Option<ProjectArrangement>>,
    /// Bumped on every committed-song replacement/edit so per-frame UI code
    /// can rebuild song-derived reactive values (`song-rows`) only when the
    /// song actually changed (docs/song-mode-spec.md 12).
    pub(super) song_revision: AtomicU64,
    /// Bumped on every pool step/geometry write (the
    /// `restore_pattern_*_no_publish` funnel every step edit, undo and redo
    /// passes through). Per-frame UI code that projects POOL CONTENT — the
    /// arrangement lane dots — keys its rebuild off this
    /// (docs/realtime-arrangement-feedback-spec.md 5.2). Deliberately not
    /// `pattern_epoch`: that epoch drives scene-launch-scale resyncs and a
    /// per-note bump would stampede unrelated caches.
    pub(super) pool_content_revision: AtomicU64,
    pub(super) current_pattern: AtomicU32,
    pub(super) num_patterns: AtomicU32,
    /// Per-track, per-bar transpose of THIS pattern (Cirklon P3 bar XPOSE).
    /// Indexed by track; each entry holds one semitone value per 16-step
    /// page. Swaps with the pattern on a scene switch via
    /// `TrackPatternData::bar_transpose_snapshot`.
    pub bar_transposes: Vec<BarTransposeData>,
    pub timebase_plocks: Vec<TimebasePLockData>,
    pub swing_plocks: Vec<SwingPLockData>,
    pub swing_resolution_plocks: Vec<SwingResolutionPLockData>,
    pub track_send_plocks: Vec<TrackSendPLockData>,
    /// Transient graph bindings for bus-send p-lock dispatch. Authoring locks
    /// remain keyed by stable BusId and survive graph reconstruction.
    pub track_send_runtime_targets: Mutex<Vec<Vec<TrackSendRuntimeTarget>>>,
    pub instrument_slots: Vec<EffectSlotState>,
    pub instrument_base_note_offsets: Vec<AtomicU32>,
    pub instrument_run_modes: Vec<AtomicU32>,
    pub track_sound_state: Mutex<Vec<TrackSoundState>>,
    pub rack_tracks: RevisionedMutex<Vec<Option<RackTrackSnapshot>>>,
    /// Per-track pre-instrument sequencer device chains
    /// (`docs/sequencer-devices-spec.md`).
    pub sequencer_slots: RevisionedMutex<Vec<Vec<SequencerSlotSnapshot>>>,
    pub process_chains: Mutex<Vec<crate::process::TrackProcessChain>>,
    /// Per-track roster of user-added process slots (eseq-53y7): the
    /// scene-INDEPENDENT structure half of a track's own process chain.
    /// Lives here rather than in pattern data precisely because the set of
    /// lanes a track carries must be the same in every scene; each pattern's
    /// `TrackProcessChain` still owns that slot's lane values, inlet
    /// literals, bindings, fan-out and enabled flag.
    /// `crate::process::reconcile_track_lane_roster` joins the two at every
    /// point a pattern's chain becomes live.
    pub track_lane_rosters: Mutex<Vec<crate::process::TrackLaneRoster>>,
    pub project_process_lane_overrides: Mutex<Vec<crate::process::ProjectLaneOverrides>>,
    pub plock_variant_registries: Mutex<Vec<PlockVariantRegistry>>,
    pub key_lock_variant_registries: Mutex<Vec<PlockVariantRegistry>>,
    /// Rack layers' key-lock variant registries, by (track position, slot
    /// id). Not saved: with no variant names to keep, a reload only
    /// re-derives the labels from the layers' key locks.
    pub rack_key_lock_variant_registries:
        Mutex<std::collections::HashMap<(usize, u64), PlockVariantRegistry>>,
}

pub struct TransportState {
    pub playhead: AtomicU32,
    pub playing: AtomicBool,
    pub bpm: AtomicU32,
    pub master_volume: AtomicU32,
    pub pattern_epoch: AtomicU64,
    pub topology_epoch: AtomicU64,
    pub topology_edit_kind: AtomicU32,
    pub topology_edit_track: AtomicU32,
    pub topology_edit_request_id: AtomicU64,
    pub topology_edit_ready_id: AtomicU64,
    pub topology_edit_applied_id: AtomicU64,
    pub mod_reset_counter: AtomicU32,
    pub pending_mod_resync: AtomicBool,
    pub peak_l: AtomicU32,
    pub peak_r: AtomicU32,
    pub cpu_load_pct: AtomicU32,
    /// Complete device callbacks exceeding their frame/sample-rate budget.
    /// Monotonic event count so an isolated miss survives slow UI polling.
    pub audio_deadline_misses: AtomicU64,
    /// Monotonic device-callback wall time and budget (ns). Differences over
    /// any window give that window's exact load, unlike the startup-seeded
    /// `cpu_load_pct` EMA; the workgroup policy reads them.
    pub callback_busy_ns: AtomicU64,
    pub callback_budget_ns: AtomicU64,
    pub trigger_flash: Vec<AtomicU32>,
    /// The pad variant each track's last hit played (docs/rack-pad-variants-
    /// spec.md), so the light reaches the pad that was hit, not every pad of
    /// its member. Written beside `trigger_flash`.
    pub trigger_variant: Vec<AtomicU32>,
    pub num_tracks: AtomicU32,
    pub track_playheads: Vec<AtomicU32>,
    /// Per-track step count a `length!` process last set (the length lane),
    /// or 0 while none drives the track. Published by the scheduler every
    /// chunk; the step grids underline that step.
    pub track_process_lengths: Vec<AtomicU32>,
    /// Per-track count of latched launches mirrored during song playback,
    /// one per manual-latch lane (the latch mask is 64 bits). Copied into
    /// each snapshot, so the scheduler re-adopts exactly the latched lanes
    /// a launch switched, in the snapshot that carries the switch.
    pub track_launch_generations: Vec<AtomicU32>,
    /// Per-track phase within the active step, normalized to 0.0..=1.0.
    pub track_playhead_phases: Vec<AtomicU32>,
    /// Per-track sampler playhead as normalized 0.0–1.0 (f32 bits).
    pub sampler_playheads: Vec<AtomicU32>,
    pub active_voice_counts: Vec<AtomicU32>,
    /// Per-track graph node id of the modulator belonging to the voice that
    /// was allocated most recently (eseq-6mva), or `0` when the track has no
    /// modulated voice. Published from the audio thread beside
    /// `active_voice_counts` and read by the UI's effective-value sampler,
    /// which needs one voice's modulator outputs to display a poly
    /// instrument's live modulation. Recency comes from `VoiceSlot::age`, so
    /// this follows the note you played last and survives voice stealing.
    pub display_modulator_node_ids: Vec<AtomicU32>,
    /// The same signal per rack slot (eseq-hpc): a rack track has no
    /// instrument of its own, each slot does, and the panel shows one slot's
    /// params at a time. `0` when the slot has no modulated voice.
    pub rack_slot_display_modulator_node_ids: Vec<[AtomicU32; MAX_RACK_SLOTS]>,
    pub playhead_phase: AtomicU32,
    /// The live-keyboard record quantization mode (`RecordQuantize as u8`).
    pub record_quantize: AtomicU32,
    /// Audio *device* output latency, in seconds (f32 bits): the cost of the
    /// output buffer path, published once when the stream is built.
    pub record_latency_seconds: AtomicU32,
    /// Plugin-delay-compensation latency of the current graph, in seconds
    /// (f32 bits), republished by the latency planner whenever the plan
    /// changes. Held separately from `record_latency_seconds` so the device
    /// term and the graph term compose rather than clobber each other; note
    /// timestamping uses the sum, via
    /// [`SequencerState::total_record_latency_seconds`].
    pub pdc_latency_seconds: AtomicU32,
    /// Monotonic audio-clock anchor published by the audio callback.
    pub record_clock: RecordClockAnchor,
    pub metronome_enabled: AtomicBool,
    /// What recording targets (unified-transport spec 5, the transport's
    /// Take | Pattern toggle): true records takes, audio takes, and
    /// scene/clip launches into the arrangement; false overdubs armed tracks
    /// into the playing pattern without recording into the arrangement.
    pub record_into_takes: AtomicBool,
    pub record_quantize_thresh: AtomicU32,
    /// Roll mode toggle (docs/rolling-core-spec.md 3): while on, held live
    /// keys retrigger on the roll grid instead of firing immediately.
    pub roll_mode: AtomicBool,
    /// Current roll rate as a `Timebase` discriminant. Read fresh by the
    /// scheduler every chunk (feel invariant F2), never cached.
    pub roll_rate: AtomicU32,
    /// Momentary: the sequence-roll key is held (sequencer rolling is phase 2;
    /// the state is published now so UI and commands stay in lockstep).
    pub sequence_rolling: AtomicBool,
    /// Scheduler-published sequence-roll window per track (f64 bits). A NaN
    /// start marks a non-participating track; lengths are zero in that case.
    pub roll_window_starts: Vec<AtomicU64>,
    pub roll_window_lengths: Vec<AtomicU64>,
}

/// Lock-free snapshot of the render clock for wall-clock interpolation on the
/// UI thread. The sequence counter makes the two payload values atomic as a
/// pair without placing a mutex on the realtime callback.
pub struct RecordClockAnchor {
    pub(super) sequence: AtomicU64,
    pub(super) beats_bits: AtomicU64,
    pub(super) timestamp_nanos: AtomicU64,
}

impl RecordClockAnchor {
    pub fn new() -> Self {
        Self {
            sequence: AtomicU64::new(0),
            beats_bits: AtomicU64::new(0.0_f64.to_bits()),
            timestamp_nanos: AtomicU64::new(0),
        }
    }

    /// Publish an anchor from the audio callback. The odd/even sequence is a
    /// standard seqlock protocol; readers retry rather than observing a mixed
    /// beat/timestamp pair.
    pub fn publish(&self, beats: f64, timestamp: Instant) {
        self.sequence.fetch_add(1, Ordering::Release);
        self.beats_bits
            .store(beats.max(0.0).to_bits(), Ordering::Relaxed);
        self.timestamp_nanos
            .store(record_clock_nanos(timestamp), Ordering::Relaxed);
        self.sequence.fetch_add(1, Ordering::Release);
    }

    /// Invalidate the anchor so `sample` returns `None` until the audio
    /// callback publishes a fresh one. Called on the playing→stopped
    /// transition: the anchor otherwise freezes at the last played beat, and
    /// a key press in the window between the next Play and the first playing
    /// audio block would resolve against that stale clock (the note lands at
    /// the previous run's playhead instead of the reset one).
    pub fn invalidate(&self) {
        self.sequence.fetch_add(1, Ordering::Release);
        self.timestamp_nanos.store(0, Ordering::Relaxed);
        self.beats_bits
            .store(0.0_f64.to_bits(), Ordering::Relaxed);
        self.sequence.fetch_add(1, Ordering::Release);
    }

    /// Sample the anchor at `timestamp`, returning the anchor beat and the
    /// SIGNED elapsed seconds from the anchor to `timestamp`. The elapsed
    /// term is negative when `timestamp` predates the newest anchor — the
    /// normal case for note-on instants resolved at key RELEASE (the anchor
    /// republishes every audio block, so a held note's press is always in
    /// the anchor's past). Clamping that to zero would stamp the note at its
    /// release instant instead of its press.
    pub fn sample(&self, timestamp: Instant) -> Option<(f64, f64)> {
        for _ in 0..8 {
            let before = self.sequence.load(Ordering::Acquire);
            if before & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let beats = f64::from_bits(self.beats_bits.load(Ordering::Relaxed));
            let anchor_nanos = self.timestamp_nanos.load(Ordering::Relaxed);
            let after = self.sequence.load(Ordering::Acquire);
            if before == after {
                if !beats.is_finite() || anchor_nanos == 0 {
                    return None;
                }
                let now_nanos = record_clock_nanos(timestamp);
                let elapsed_secs =
                    (now_nanos as i128 - anchor_nanos as i128) as f64 / 1.0e9;
                return Some((beats, elapsed_secs));
            }
        }
        None
    }
}

impl Default for RecordClockAnchor {
    fn default() -> Self {
        Self::new()
    }
}

pub(super) static RECORD_CLOCK_ORIGIN: OnceLock<Instant> = OnceLock::new();

pub(super) fn record_clock_nanos(timestamp: Instant) -> u64 {
    timestamp
        .saturating_duration_since(*RECORD_CLOCK_ORIGIN.get_or_init(Instant::now))
        .as_nanos()
        .min(u64::MAX as u128) as u64
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RecordPosition {
    pub step: usize,
    pub phase: f32,
}

pub struct RuntimeBindingState {
    pub sampler_lids: Vec<AtomicU64>,
    pub modulator_lids: Vec<AtomicU64>,
    pub pan_lids: Vec<AtomicU64>,
    pub delay_lids: Vec<AtomicU64>,
    pub send_lids: Vec<AtomicU64>,
    pub rack_slot_pan_lids: Vec<[AtomicU64; MAX_RACK_SLOTS]>,
    pub voice_lids: Vec<[AtomicU64; MAX_VOICES]>,
    pub voice_counts: VoiceCountTable,
    pub instrument_type_flags: Vec<AtomicU32>,
    pub instrument_run_mode_flags: Vec<AtomicU32>,
    pub synth_node_ids: Vec<[AtomicU32; MAX_VOICES]>,
    pub sampler_gatepitch_node_ids: Vec<[AtomicU32; MAX_VOICES]>,
    pub sampler_modulator_node_ids: Vec<[AtomicU32; MAX_VOICES]>,
    pub track_engine_ids: Vec<AtomicU32>,
    pub engine_voice_lids: Vec<[AtomicU64; MAX_VOICES]>,
    pub engine_synth_node_ids: Vec<[AtomicU32; MAX_VOICES]>,
    pub engine_modulator_node_ids: Vec<[AtomicU32; MAX_VOICES]>,
    pub engine_voice_counts: VoiceCountTable,
    pub engine_route_lids: Vec<[[AtomicU64; MAX_TRACKS]; MAX_VOICES]>,
    pub engine_route_lids_r: Vec<[[AtomicU64; MAX_TRACKS]; MAX_VOICES]>,
    pub engine_ext_route_lids: Vec<[[[AtomicU64; EXT_MOD_INPUT_COUNT]; MAX_TRACKS]; MAX_VOICES]>,
    /// Per-rack-slot routes for shared custom engines. Rack slots use the same
    /// stable pool identity as sampler rack slots, so multiple slots on one
    /// track can consume one engine without manufacturing duplicate engines.
    pub rack_engine_route_lids: Vec<[AtomicU64; MAX_VOICES]>,
    pub rack_engine_route_lids_r: Vec<[AtomicU64; MAX_VOICES]>,
    pub rack_engine_route_engine_ids: Vec<AtomicU32>,
    pub rack_engine_ext_route_lids: Vec<[[AtomicU64; EXT_MOD_INPUT_COUNT]; MAX_VOICES]>,
    pub sampler_analysis_buffer_ids: Vec<AtomicU32>,
    pub sampler_analysis_bpm: Vec<AtomicU32>,
    pub sampler_onset_ptr_lo: Vec<AtomicU32>,
    pub sampler_onset_ptr_hi: Vec<AtomicU32>,
    pub sampler_analysis_status: Vec<AtomicU32>,
    /// Drum rack v2 choke assignments, one entry per track, published by the
    /// control thread whenever rack membership or a pad's choke group changes
    /// (`App::publish_rack_choke_runtime`) and read lock-free on the audio
    /// thread. `0` means the track is not a rack pad with a choke group;
    /// otherwise see [`rack_choke_key`].
    pub rack_choke_keys: Vec<AtomicU64>,
}

/// Packs a drum rack v2 choke assignment into the value stored in
/// [`RuntimeBindingState::rack_choke_keys`]: the owning rack's group id in the
/// high bits, the choke group in the low 8. Two tracks choke each other iff
/// their keys are equal and non-zero, so the audio thread never has to walk
/// group membership. Choke group `0` means "unassigned" and packs to `0`.
pub fn rack_choke_key(group_id: u64, choke_group: u8) -> u64 {
    if choke_group == 0 {
        return 0;
    }
    (group_id << 8) | choke_group as u64
}

/// A sequencer definition published from the UI/editor runtime to the scheduler VM.
///
/// Two shapes share this channel:
/// - **tick mode** (`graph == None`): `tick_source` is the auto-quoted `:tick` body
///   serialized to re-evaluable lisp (see `lisp_host::sequencer_tick_source`) and
///   `resolution` is a `Timebase` index; the scheduler registers it into its generator
///   runtime.
/// - **graph mode** (`graph == Some(_)`): the whole-body manifest is carried in-process
///   as a [`crate::graph::GraphManifest`]; the scheduler materializes it into a
///   `GraphRuntime`. `tick_source`/`resolution` are unused.
///
/// The scheduler polls [`SequencerState::published_sequencers_version`] and reconciles.
#[derive(Clone, Debug, PartialEq)]
pub struct PublishedSequencer {
    pub id: u64,
    pub name: String,
    pub resolution: u8,
    pub tick_source: String,
    /// Module names the shipped `tick_source` calls into (`:requires`). The
    /// scheduler imports each through its module load path before compiling
    /// the tick, so package functions (e.g. `alez.jaki.core/run`) resolve in
    /// the scheduler VM without shipping the authoring file's source.
    pub requires: Vec<String>,
    /// Present iff this is a graph-mode sequencer.
    pub graph: Option<crate::graph::GraphManifest>,
    /// Tick mode only: the rack that owns this generator (a rack-owned kind
    /// instance, docs/jaki-kind-spec.md §4). Its emissions' `:track` is a
    /// member index, mapped through the rack's members by the scheduler.
    /// Graph mode carries its owner on the manifest instead.
    pub owner_rack: Option<u64>,
    /// Tick mode only: `:trigger` source, evaluating to the track whose
    /// played steps open this generator's gate (`gen-gate`; a member of
    /// `owner_rack` for a rack-owned generator), or a negative number for
    /// none. Re-read each chunk, like the tick.
    pub trigger_source: Option<String>,
    /// Tick mode only: `:before-steps`. The scheduler ticks this generator
    /// before each chunk's step sequencer rather than after, so a lock hold
    /// it starts on a boundary covers that boundary's steps.
    pub before_steps: bool,
}

/// First tick failure of a registered generator, reported once by the
/// scheduler and drained by the UI event loop (eseq-85a.5). Without this
/// channel a failing `:tick` was silently `unwrap_or(empty)`-ed 16 times a
/// bar — "publishes fine, plays nothing".
#[derive(Clone, Debug)]
pub struct GeneratorTickErrorNotice {
    pub id: u64,
    pub name: String,
    pub error: String,
}

/// Live step-param print override (bead eseq-jc9), read lock-free by the
/// scheduler. While the *step* panel's print latch is armed, the scheduler
/// substitutes these values when it resolves step events on the armed track:
/// the pattern write only lands BEHIND the playhead (each step is stamped as
/// it passes, after it was already scheduled), so without this override the
/// printed value would only be heard one loop later. `mask` carries one bit
/// per [`StepParam`] index; 0 = disarmed. Values are f32 bits. Written by the
/// control thread on latch/disarm, read per scheduled step by the scheduler.
///
/// The scheduler also logs every substitution it makes ([`StepPrintHeard`]):
/// the control thread prints exactly those values into the pattern, so the
/// recording reproduces what was heard rather than wherever the picker had
/// moved by the time the UI frame stamped the step.
pub struct StepPrintOverride {
    track: std::sync::atomic::AtomicUsize,
    mask: AtomicU32,
    values: [AtomicU32; NUM_PARAMS],
    heard: ScheduledStepLog<StepPrintOverrideValues>,
}

impl Default for StepPrintOverride {
    fn default() -> Self {
        Self {
            track: std::sync::atomic::AtomicUsize::new(0),
            mask: AtomicU32::new(0),
            values: std::array::from_fn(|_| AtomicU32::new(0)),
            heard: ScheduledStepLog::default(),
        }
    }
}

/// Cap for the scheduler→control mailboxes (heard print steps, recorded roll
/// hits): only reached when the control thread never drains.
pub(crate) const SCHEDULER_MAILBOX_CAP: usize = 4096;

/// One step the scheduler scheduled, with what it logged for that step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScheduledStep<T> {
    pub track: usize,
    pub step: usize,
    pub value: T,
}

/// Scheduler→control mailbox of scheduled steps (the print logs). The
/// scheduler records; the control thread drains once per UI frame.
pub struct ScheduledStepLog<T> {
    log: Mutex<Vec<ScheduledStep<T>>>,
    /// Lock-free "the log is non-empty", so the idle UI frame never takes
    /// the mutex.
    has_entries: AtomicBool,
}

impl<T> Default for ScheduledStepLog<T> {
    fn default() -> Self {
        Self {
            log: Mutex::new(Vec::new()),
            has_entries: AtomicBool::new(false),
        }
    }
}

impl<T> ScheduledStepLog<T> {
    /// Scheduler side. A re-schedule of the same (track, step) replaces its
    /// value.
    pub fn record(&self, track: usize, step: usize, value: T) {
        let mut log = self.log.lock().unwrap();
        if let Some(entry) = log
            .iter_mut()
            .find(|entry| entry.track == track && entry.step == step)
        {
            entry.value = value;
            return;
        }
        // Backstop for a control thread that never drains (headless
        // schedulers): printing cannot be armed there, so dropping is safe.
        if log.len() < SCHEDULER_MAILBOX_CAP {
            log.push(ScheduledStep { track, step, value });
            self.has_entries.store(true, Ordering::Release);
        }
    }

    pub fn has_entries(&self) -> bool {
        self.has_entries.load(Ordering::Acquire)
    }

    /// Control side: take every entry logged since the last drain, in
    /// schedule order. Drains in place so the shared Vec keeps its capacity:
    /// the scheduler never reallocates under the lock while a print runs.
    pub fn drain(&self) -> Vec<ScheduledStep<T>> {
        let mut log = self.log.lock().unwrap();
        self.has_entries.store(false, Ordering::Release);
        log.drain(..).collect()
    }
}

/// A scheduled pattern step that played with latched print values: the exact
/// values the scheduler substituted, which the control thread then writes
/// onto that step.
pub type StepPrintHeard = ScheduledStep<StepPrintOverrideValues>;

/// A snapshot of the latched overrides for one track, taken in a single
/// `Acquire` read so the scheduler never mixes values from two latch states.
#[derive(Clone, Copy, Default)]
pub struct StepPrintOverrideValues {
    mask: u32,
    values: [f32; NUM_PARAMS],
}

impl StepPrintOverrideValues {
    pub fn get(&self, param: StepParam) -> Option<f32> {
        let index = param.index();
        (self.mask & (1 << index) != 0).then(|| self.values[index])
    }

    pub fn is_empty(&self) -> bool {
        self.mask == 0
    }

    /// The latched (param, value) pairs, in `StepParam` index order.
    pub fn iter(&self) -> impl Iterator<Item = (StepParam, f32)> + '_ {
        StepParam::ALL
            .iter()
            .copied()
            .filter_map(|param| self.get(param).map(|value| (param, value)))
    }
}

impl StepPrintOverride {
    /// Publish the full latch state: values first, mask last (Release), so a
    /// reader that observes a set bit never sees a stale value for it.
    pub fn set(&self, track: usize, values: &[(StepParam, f32)]) {
        self.track.store(track, Ordering::Relaxed);
        let mut mask = 0;
        for (param, value) in values {
            let index = param.index();
            self.values[index].store(value.to_bits(), Ordering::Relaxed);
            mask |= 1 << index;
        }
        self.mask.store(mask, Ordering::Release);
    }

    /// Disarm the substitution. Deliberately keeps the heard log: steps
    /// already scheduled with the latch still owe their print.
    pub fn clear(&self) {
        self.mask.store(0, Ordering::Relaxed);
    }

    /// Scheduler side: `step` on `track` was scheduled with `values`
    /// substituted. A re-schedule of the same step replaces its entry.
    pub fn record_heard(&self, track: usize, step: usize, values: StepPrintOverrideValues) {
        if !values.is_empty() {
            self.heard.record(track, step, values);
        }
    }

    /// Whether heard steps are waiting to be printed.
    pub fn has_heard(&self) -> bool {
        self.heard.has_entries()
    }

    /// Control side: take every heard step logged since the last drain.
    pub fn drain_heard(&self) -> Vec<StepPrintHeard> {
        self.heard.drain()
    }

    /// The latched overrides for `track`; empty when disarmed or armed for a
    /// different track.
    pub fn values_for_track(&self, track: usize) -> StepPrintOverrideValues {
        let mask = self.mask.load(Ordering::Acquire);
        if mask == 0 || self.track.load(Ordering::Relaxed) != track {
            return StepPrintOverrideValues::default();
        }
        let mut values = [0.0f32; NUM_PARAMS];
        for (index, slot) in values.iter_mut().enumerate() {
            if mask & (1 << index) != 0 {
                *slot = f32::from_bits(self.values[index].load(Ordering::Relaxed));
            }
        }
        StepPrintOverrideValues { mask, values }
    }
}

/// Device-param print boundary log (bead eseq-t49x). While a print latch
/// holds device targets (instrument / effect / bus / MIDI-FX / rack), the UI
/// versions every latch change and arms this log with (track, version); the
/// scheduler clock records each step boundary it schedules on the armed track
/// with the version current at that moment. The control thread p-locks each
/// logged boundary with that version's values — the latch as it stood when
/// the boundary was scheduled (and, for the scheduler-substituted families,
/// as it was heard) rather than wherever the knob had moved by the time the
/// UI frame ran.
#[derive(Default)]
pub struct PrintBoundaryLog {
    /// `(version << PRINT_TRACK_BITS) | track`; 0 = disarmed. One word, so
    /// the scheduler never pairs a track with another latch's version.
    armed: AtomicU64,
    log: ScheduledStepLog<u64>,
}

const PRINT_TRACK_BITS: u32 = 8;
const PRINT_TRACK_MASK: u64 = (1 << PRINT_TRACK_BITS) - 1;
const _: () = assert!(MAX_TRACKS as u64 <= PRINT_TRACK_MASK + 1);

/// One scheduled step boundary on the armed track and (as `value`) the latch
/// version it was scheduled under.
pub type PrintBoundary = ScheduledStep<u64>;

impl PrintBoundaryLog {
    /// Arm for `track` at latch `version` (must be non-zero).
    pub fn arm(&self, track: usize, version: u64) {
        debug_assert!(version != 0 && version >> (64 - PRINT_TRACK_BITS) == 0);
        debug_assert!(track < MAX_TRACKS);
        self.armed.store(
            (version << PRINT_TRACK_BITS) | (track as u64 & PRINT_TRACK_MASK),
            Ordering::Release,
        );
    }

    /// Stop logging. Deliberately keeps logged boundaries: they were
    /// scheduled under the latch and still owe their print.
    pub fn disarm(&self) {
        self.armed.store(0, Ordering::Release);
    }

    /// Scheduler side: `step` on `track` was just scheduled. A re-schedule of
    /// the same boundary replaces its version.
    pub fn record(&self, track: usize, step: usize) {
        let armed = self.armed.load(Ordering::Acquire);
        if armed == 0 || (armed & PRINT_TRACK_MASK) as usize != track {
            return;
        }
        self.log.record(track, step, armed >> PRINT_TRACK_BITS);
    }

    pub fn has_entries(&self) -> bool {
        self.log.has_entries()
    }

    /// Control side: take every boundary logged since the last drain, in
    /// schedule order.
    pub fn drain(&self) -> Vec<PrintBoundary> {
        self.log.drain()
    }
}

/// One live device-param print target, addressed the way the UI latch keys it
/// (resolved slot/param indices on the armed track).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceParamPrintTarget {
    Instrument { param_idx: usize },
    Effect { slot_idx: usize, param_idx: usize },
}

#[derive(Default, Clone)]
pub struct DeviceParamPrintValues {
    pub track: usize,
    pub entries: Vec<(DeviceParamPrintTarget, f32)>,
}

/// Engine-side live override for device-param printing (bead eseq-prm), the
/// device analog of [`StepPrintOverride`]: while a print latch holds
/// instrument/effect params, the scheduler substitutes the latched values when
/// resolving per-trigger params. Without it the gesture is inaudible while it
/// is being made — every trigger stamps ALL device params from the published
/// snapshot, so passing steps actively reset a held knob to its old value and
/// the printed p-locks (which land behind the already-scheduled playhead) are
/// only heard one loop later.
///
/// Written by the control thread on latch changes/disarm, read per scheduled
/// trigger by the scheduler thread (not the audio thread), so a mutex behind
/// an armed fast-path flag is fine.
#[derive(Default)]
pub struct DeviceParamPrintOverride {
    armed: AtomicBool,
    values: Mutex<DeviceParamPrintValues>,
}

impl DeviceParamPrintOverride {
    /// Publish the full latch state; an empty entry list disarms.
    pub fn set(&self, track: usize, entries: Vec<(DeviceParamPrintTarget, f32)>) {
        if entries.is_empty() {
            self.clear();
            return;
        }
        *self.values.lock().unwrap() = DeviceParamPrintValues { track, entries };
        self.armed.store(true, Ordering::Release);
    }

    pub fn clear(&self) {
        self.armed.store(false, Ordering::Release);
        self.values.lock().unwrap().entries.clear();
    }

    /// The latched device overrides for `track`; `None` when disarmed or
    /// armed for a different track. Clones the (small) entry list so the
    /// caller holds no lock while resolving a trigger.
    pub fn values_for_track(&self, track: usize) -> Option<DeviceParamPrintValues> {
        if !self.armed.load(Ordering::Acquire) {
            return None;
        }
        let values = self.values.lock().unwrap();
        if values.track != track || values.entries.is_empty() {
            return None;
        }
        Some(values.clone())
    }
}

/// Engine-side live override for rack-macro printing, the rack analog of
/// [`DeviceParamPrintOverride`]: while a print latch holds a rack macro, the
/// audio thread substitutes the latched value when applying macros at a
/// trigger. Without it the gesture is inaudible while it is being made — the
/// printed macro p-locks land behind the already-scheduled playhead and are
/// only heard one loop later. Values are 0..1 normalized macro positions.
///
/// Written by the control thread on latch changes/disarm, read per rack
/// trigger on the AUDIO thread, so it is atomics only (like
/// [`StepPrintOverride`]): values first, mask last with `Release`, so a
/// reader that observes a set bit never sees a stale value for it.
pub struct RackMacroPrintOverride {
    track: std::sync::atomic::AtomicUsize,
    mask: AtomicU32,
    values: [AtomicU32; RACK_MACRO_COUNT],
}

impl Default for RackMacroPrintOverride {
    fn default() -> Self {
        Self {
            track: std::sync::atomic::AtomicUsize::new(0),
            mask: AtomicU32::new(0),
            values: std::array::from_fn(|_| AtomicU32::new(0)),
        }
    }
}

impl RackMacroPrintOverride {
    pub fn set(&self, track: usize, values: &[(usize, f32)]) {
        self.track.store(track, Ordering::Relaxed);
        let mut mask = 0;
        for (macro_idx, value) in values {
            if *macro_idx >= RACK_MACRO_COUNT {
                continue;
            }
            self.values[*macro_idx].store(value.to_bits(), Ordering::Relaxed);
            mask |= 1 << macro_idx;
        }
        self.mask.store(mask, Ordering::Release);
    }

    pub fn clear(&self) {
        self.mask.store(0, Ordering::Relaxed);
    }

    /// The latched macro values for `track`, `None` per macro when disarmed,
    /// armed for a different track, or not latched.
    pub fn values_for_track(&self, track: usize) -> [Option<f32>; RACK_MACRO_COUNT] {
        let mut values = [None; RACK_MACRO_COUNT];
        let mask = self.mask.load(Ordering::Acquire);
        if mask == 0 || self.track.load(Ordering::Relaxed) != track {
            return values;
        }
        for (index, slot) in values.iter_mut().enumerate() {
            if mask & (1 << index) != 0 {
                *slot = Some(f32::from_bits(self.values[index].load(Ordering::Relaxed)));
            }
        }
        values
    }
}

/// Take-local macro positions, independent of the single pointer print latch.
/// Multiple armed racks can receive hardware CCs in one capture. The audio
/// callback consumes the changed-track mailbox to update already sounding
/// voices; note-ons read the persistent values until capture ends.
pub struct TakeRackMacroOverride {
    values: Vec<[AtomicU64; RACK_MACRO_COUNT]>,
    changed_tracks: AtomicU64,
}

impl Default for TakeRackMacroOverride {
    fn default() -> Self {
        Self {
            values: (0..MAX_TRACKS)
                .map(|_| std::array::from_fn(|_| AtomicU64::new(0)))
                .collect(),
            changed_tracks: AtomicU64::new(0),
        }
    }
}

impl TakeRackMacroOverride {
    pub fn set(&self, track: usize, id: RackMacroId, value: f32) {
        let Some(values) = self.values.get(track) else { return };
        values[id.index()].store(
            (1_u64 << 32) | u64::from(value.clamp(0.0, 1.0).to_bits()),
            Ordering::Release,
        );
        self.changed_tracks.fetch_or(1_u64 << track, Ordering::Release);
    }

    pub fn values_for_track(&self, track: usize) -> [Option<f32>; RACK_MACRO_COUNT] {
        std::array::from_fn(|index| {
            let value = self.values.get(track)?[index].load(Ordering::Acquire);
            (value >> 32 != 0).then(|| f32::from_bits(value as u32))
        })
    }

    pub fn take_changed_tracks(&self) -> u64 {
        self.changed_tracks.swap(0, Ordering::AcqRel)
    }

    pub fn clear(&self) {
        for track in &self.values {
            for value in track {
                value.store(0, Ordering::Release);
            }
        }
        self.changed_tracks.store(0, Ordering::Release);
    }
}

impl SequencerState {
    pub fn rack_macro_values_for_track(&self, track: usize) -> [Option<f32>; RACK_MACRO_COUNT] {
        let take = self.take_rack_macro_override.values_for_track(track);
        let print = self.rack_macro_print_override.values_for_track(track);
        std::array::from_fn(|index| take[index].or(print[index]))
    }
}

/// Resolved parameter destination for a live trigless lock hold displayed on
/// instrument, audio FX, rack slot, and rack macro knobs during playback.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LiveLockTarget {
    Instrument { track: usize, param_idx: usize },
    Effect { track: usize, slot: usize, param_idx: usize },
    RackMacro { track: usize, macro_idx: usize },
    RackSlotInstrument { track: usize, slot: usize, param_idx: usize },
}

/// One resolved parameter lock hold in the scheduler's absolute sample clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveLockEntry {
    pub owner_id: u64,
    pub target: LiveLockTarget,
    pub value: f32,
    pub engage_sample: u64,
    pub release_sample: u64,
}

pub struct SequencerState {
    pub(crate) live_instrument_params: crate::audio::live_params::LiveInstrumentParams,
    pub note_audition: crate::scheduler::audition::AuditionMailbox,
    /// Quantized sampler retargets, main -> audio (spores-spec §5.3).
    pub sampler_retargets: crate::instruments::sampler_retarget::SamplerRetargetMailbox,
    pub pattern: PatternState,
    pub transport: TransportState,
    /// Live step-param print override (bead eseq-jc9): scheduler-side
    /// substitution so the printed value is audible the moment it is touched.
    pub step_print_override: StepPrintOverride,
    /// Device-param analog of `step_print_override` (bead eseq-prm): latched
    /// instrument/effect print values the scheduler substitutes per trigger.
    pub device_print_override: DeviceParamPrintOverride,
    /// Rack-macro analog of `device_print_override`: latched macro values the
    /// audio thread substitutes when applying rack macros at a trigger.
    pub rack_macro_print_override: RackMacroPrintOverride,
    /// Step boundaries scheduled while device targets are latched, for the
    /// control thread to p-lock with the latch version they were scheduled
    /// under (bead eseq-t49x).
    pub print_boundary_log: PrintBoundaryLog,
    pub take_rack_macro_override: TakeRackMacroOverride,
    pub runtime: RuntimeBindingState,
    pub(super) scheduler_snapshot: Mutex<Arc<SequencerSnapshot>>,
    pub(super) scheduler_snapshot_version: AtomicU64,
    /// Realtime-safe delivery of the published snapshot to the audio callback,
    /// and of the outgoing snapshot back to a non-realtime thread that frees it
    /// (bead eseq-sj01). The audio thread never touches `scheduler_snapshot`.
    pub(super) snapshot_handoff: SchedulerSnapshotHandoff,
    /// Lock-free control -> audio handoff for compiled pre-instrument sequencer
    /// runtimes (`docs/sequencer-devices-spec.md`).
    pub(super) sequencer_runtime_handoff: crate::audio::sequencer_stage::SequencerRuntimeHandoff,
    /// Depth of the active `publish coalescing` scopes. While non-zero,
    /// `publish_scheduler_snapshot` records the intent in
    /// `pending_coalesced_publish` instead of capturing, and the scope's exit
    /// performs one capture for the whole transition (bead eseq-sj01).
    pub(super) publish_coalesce_depth: AtomicU64,
    pub(super) pending_coalesced_publish: AtomicBool,
    /// Command-thread macro values waiting to be folded into the next
    /// immutable scheduler snapshot. The scheduler never reads this lock:
    /// the live snapshot carries the same table (`macro_overrides`).
    pub(super) live_macro_overrides: Mutex<Arc<HashMap<crate::macro_engine::MacroParamKey, f32>>>,
    /// The recorded scene pushes about to play, for the scheduler
    /// (`SequencerSnapshot::scene_push_schedule`).
    pub(super) scene_push_schedule: Mutex<Option<Arc<crate::sequencer::ScenePushSchedule>>>,
    pub(super) rack_macro_runtime_values: Arc<RackMacroRuntimeValues>,
    pub(super) neural_visualization: Mutex<NeuralVisualizationSnapshot>,
    /// The next native neural network id to mint (`mint_neural_network_id`):
    /// only ever grows, so a deleted network's id is never reused in the
    /// session (held handles and history entries name networks by id).
    pub(super) next_neural_network_id: AtomicU64,
    pub(super) graph_visualizations: Mutex<Vec<GraphVisualizationSnapshot>>,
    /// `gen-mark` values per (generator id, key): (audio sample, value),
    /// oldest first, capped (see `push_generator_mark`).
    pub(super) generator_marks: Mutex<HashMap<(u64, String), std::collections::VecDeque<(u64, f64)>>>,
    /// Moved (under the `generator_marks` lock) whenever its key set changes:
    /// a first mark under a new (generator id, key), or a clear.
    pub(super) generator_mark_keys_revision: AtomicU64,
    pub(super) graph_control_commands: Mutex<Vec<crate::graph::GraphControlCommand>>,
    /// Control-thread hold ownership and ordered roll commands, drained at
    /// the top of every scheduler worker iteration.
    pub(super) roll_input: Mutex<crate::sequencer::RollInputState>,
    /// Scheduler → control-thread rolled-hit feedback, drained in the UI
    /// reactive tick and written back on note release
    /// (docs/rolling-core-spec.md 6).
    pub(super) roll_recorded_hits: Mutex<Vec<crate::sequencer::RollHitRecorded>>,
    /// Audio-callback → control-thread live note-on stamps (bead eseq-2awi):
    /// the render-timeline beat each live keyboard/pad trigger actually
    /// sounded at, drained in the UI reactive tick and at note release to
    /// reposition the recorded step (record-as-heard for unquantized live
    /// recording). Realtime-safe SPSC ring — the callback never locks.
    pub(super) live_trigger_stamps: crate::sequencer::LiveTriggerStampRing,
    pub(super) track_output_events: Mutex<Vec<TrackOutputEvent>>,
    /// Moved (under the `track_output_events` lock) by every append and
    /// clear that changed the history, so a reader skips an unchanged one
    /// with one atomic load.
    pub(super) track_output_events_revision: AtomicU64,
    pub(super) track_output_current_beat_bits: AtomicU64,
    /// Scheduler → control-thread live p-lock stream
    /// (`transport.plock-events`): a bounded lock-free queue the scheduler
    /// `force_push`es into (never blocks, never allocates; when full the
    /// oldest undrained event is dropped).
    pub(super) plock_output_queue: crossbeam_queue::ArrayQueue<PlockOutputEvent>,
    /// The drained p-lock history, oldest first, capped at
    /// [`PLOCK_OUTPUT_EVENT_HISTORY_CAP`]. Control-thread only: the
    /// scheduler never takes this lock (it only pushes to the queue).
    pub(super) plock_output_history: Mutex<std::collections::VecDeque<PlockOutputEvent>>,
    /// Moved by every drain or clear that changed the history.
    pub(super) plock_output_events_revision: AtomicU64,
    /// Whether anything reads `transport.plock-events`: while false the
    /// scheduler skips the per-trigger p-lock scan entirely.
    pub(super) plock_output_observed: AtomicBool,
    pub(super) active_note_until_samples: Vec<[AtomicU64; 128]>,
    pub(super) active_note_velocity_bits: Vec<[AtomicU32; 128]>,
    pub(super) live_note_velocity_bits: Vec<[AtomicU32; 128]>,
    pub(super) active_note_trigger_ids: Vec<[AtomicU64; 128]>,
    pub(super) active_note_trigger_sequence: AtomicU64,
    pub(super) audio_rendered_sample: AtomicU64,
    /// How far past `audio_rendered_sample` the scheduler thread schedules
    /// (its lookahead, in samples; 0 until it starts).
    pub(super) scheduler_lookahead_samples: AtomicU64,
    /// The audio regions selected for locking and what the effect knobs
    /// show for them (eseq-a921), published by `App`.
    pub(super) audio_lock_view: Mutex<AudioLockView>,
    /// Whether `audio_lock_view` holds any selection or lock, so every
    /// other knob read skips its mutex.
    pub(super) audio_locks_present: AtomicBool,
    /// Every audio-track player slot, for the callback's region-lock pass.
    pub(super) audio_player_slots: crate::audio_track::AudioSlotRegistry,
    /// When the block ending at `audio_rendered_sample` started, so the
    /// playhead can move between blocks (audio_clock.rs).
    pub(super) audio_clock: AudioClockStamp,
    /// The scheduler's rendered-beat clock (`rendered_total_beats` in
    /// scheduler/worker.rs), published every scheduler loop. This is the same
    /// clock quantized-launch deadlines are computed against
    /// (`quantized_launch::launch_deadline`), so song capture reads it as the
    /// audible beat for immediate/unquantized launches
    /// (docs/song-mode-spec.md 8.2). Stored as `f64::to_bits`.
    pub(super) scheduler_rendered_beats_bits: AtomicU64,
    pub(super) scratch_source: Mutex<String>,
    pub(super) scratch_source_version: AtomicU64,
    pub(super) published_sequencers: Mutex<Vec<PublishedSequencer>>,
    /// Drum-rack member lists mirrored from the app's track groups, captured
    /// into every scheduler snapshot for rack-owned graph route resolution.
    pub(super) rack_memberships: Mutex<Vec<crate::graph::RackMembership>>,
    /// Pre-resolved rack groove per track (docs/rack-groove-spec.md,
    /// "Scheduler snapshot"), mirrored from the app's rack configs by the same
    /// group-topology funnel as `rack_memberships`.
    pub(super) rack_groove_variants: Mutex<Arc<crate::groove::RackGrooveVariants>>,
    /// Every rack member's pad variants as param names + values
    /// (docs/rack-pad-variants-spec.md §3.3), mirrored by the same funnel;
    /// each scheduler snapshot resolves them against the live instruments.
    pub(super) rack_pad_variants:
        Mutex<Arc<Vec<crate::sequencer::pad_variants::RackPadVariantRuntime>>>,
    pub(super) published_sequencers_version: AtomicU64,
    /// Scene-slot declarations (`defscene` name → default) shared across VMs.
    /// Each runtime keeps its own declaration table for the slots it evaluated
    /// itself; this map is the publish channel that lets a scheduler runtime
    /// resolve a shipped `(__defscene-resolve …)` read whose declaring
    /// `defscene` only ever ran in an authoring (UI) VM. Slot *values* cross
    /// separately via the scheduler snapshot's `SceneSlotStore`.
    pub(super) published_scene_slot_declarations:
        Mutex<std::collections::BTreeMap<String, crate::process::ProcessLiteral>>,
    /// First-failure tick errors reported by the scheduler, drained by the UI
    /// event loop. Bounded; one pending entry per generator id.
    pub(super) generator_tick_errors: Mutex<Vec<GeneratorTickErrorNotice>>,
    pub(super) published_process_authoring: Mutex<crate::process::PublishedProcessAuthoringSnapshot>,
    pub(super) published_process_authoring_version: AtomicU64,
    /// Hidden `expr#<hash>` classes compiled from expr card bodies
    /// (docs/expr-process-spec.md §2.1), by class name. Merged into every
    /// `published_process_authoring()` read. They live here rather than in
    /// the UI VM's authoring registry because they are a pure function of
    /// project data: the registry is reset on a project switch and rebuilt
    /// with the UI runtime, while a class compiled from a body stays valid
    /// for as long as any slot holds that body.
    pub(super) expr_process_defs:
        Mutex<std::collections::BTreeMap<String, crate::process::PublishedProcessDef>>,
    /// Scheduler → UI mirror of the last process run error per runtime id
    /// (a node slot's is its instance id); an expr card's error dot.
    pub(super) process_run_errors: Mutex<std::collections::BTreeMap<u64, String>>,
    pub(super) process_run_errors_version: AtomicU64,
    /// Control-thread channel writes awaiting the scheduler
    /// (docs/jaki-live-channel-widgets-spec.md 7). These deliberately do not
    /// ride `published_process_authoring`: `ProcessRuntime::sync_channels`
    /// prefers an existing runtime value over the authored initial, so a value
    /// smuggled in as an initial would be dropped. The lookahead worker drains
    /// this queue at the top of a chunk instead.
    pub(super) pending_process_channel_writes: Mutex<Vec<(String, crate::process::ProcessLiteral)>>,
    /// Latest scheduler-owned value for each value channel. Inline channel
    /// widgets poll this mirror; values stay scheduler-owned and are copied
    /// here only in the thread-safe process-literal representation.
    pub(super) process_channel_values: Mutex<HashMap<String, crate::process::ProcessLiteral>>,
    /// Incremented only when `process_channel_values` changes, so the
    /// event-driven UI can request a frame that polls inline bindings.
    pub(super) process_channel_values_version: AtomicU64,
    /// Scheduler → UI mirror of each step process instance's state history
    /// (runtime id → state cell → samples, newest last). The lane strip
    /// draws it as a scope; read-only on the UI side.
    pub(super) process_scope_values: Mutex<HashMap<u64, HashMap<String, Vec<f32>>>>,
    pub(super) process_scope_values_version: AtomicU64,
    /// Last value each process OUT port wrote onto an instrument param, keyed
    /// `(track, descriptor param index)`. Read-only UI display feed.
    pub(super) process_effective_params:
        Mutex<HashMap<(usize, usize), crate::process::ProcessEffectiveParam>>,
    pub(super) process_effective_params_version: AtomicU64,
    /// Bus-send twin of `process_effective_params`, keyed `(track, bus id)`.
    /// Shares the version counter above so one UI gate covers both feeds.
    pub(super) process_effective_sends:
        Mutex<HashMap<(usize, u64), crate::process::ProcessEffectiveSend>>,
    /// Audio-clock mirror of active/upcoming trigless lock holds from parallel
    /// p-lock sequencers (`cascade`, `phasor`, `cells`, `wake`, etc.), so
    /// instrument, audio FX, rack slot, and rack macro knobs visibly animate
    /// to their locked values during playback.
    pub(super) live_lock_holds: Mutex<Vec<LiveLockEntry>>,
    pub(super) has_live_lock_holds: AtomicBool,
    pub(super) scratch_effect_descriptors: Mutex<Vec<Vec<EffectDescriptor>>>,
    pub(super) scratch_instrument_descriptors: Mutex<Vec<EffectDescriptor>>,
    /// Instrument descriptors by engine id (the UI's engine registry), so the
    /// scheduler can name a rack slot's instrument params
    /// (`SequencerSnapshot::rack_slot_instrument_descriptor`), with the
    /// registry epoch they were taken at.
    pub(super) engine_instrument_descriptors: Mutex<(u64, Arc<Vec<EffectDescriptor>>)>,
    pub(super) process_trace_enabled: AtomicBool,
    pub(super) pending_accumulator_reset_all: AtomicBool,
    pub(super) pending_accumulator_reset_tracks: [AtomicBool; MAX_TRACKS],
    pub(super) quantized_launches: crate::quantized_launch::QuantizedLaunchMailbox,
    /// Sequenced mixer-control holds (jaki mute/solo routes): the scheduler
    /// lookahead pushes sample-stamped holds; the app thread drains due ones
    /// each frame (docs/jaki-mixer-control-routes-spec.md).
    pub(super) scheduled_mixer_controls: crate::mixer_control::MixerControlMailbox,
    /// Song playback command/notice channels plus render-rate position
    /// atomics (docs/song-mode-spec.md 10.2).
    pub(super) song_playback: SongPlaybackMailbox,
    /// Manual-override latch bitmask (takes spec 10): while a bit is set,
    /// the song's launch authority is suspended for that track — the
    /// scheduler schedules the track from the LIVE session snapshot
    /// (free-running) instead of the active song row, and the control-side
    /// row mirror leaves the lane alone. Transient transport state; never
    /// serialized. Bit `t` = track `t` (`MAX_TRACKS <= 64`).
    pub(super) song_manual_latch: AtomicU64,
    /// Audio tracks a session clip overrides (bit per track index): a clip
    /// is launched there, so its arrangement regions are ducked out until
    /// it stops. The audio counterpart of `song_manual_latch`, published by
    /// the control thread when the launches change and every frame
    /// (`App::sync_audio_clips`, so track reorders move the bits).
    pub(super) audio_session_overrides: AtomicU64,
    /// The audio tracks. They never join `song_manual_latch`: a scene
    /// launch has no pattern to override there; a session clip overrides
    /// them through `audio_session_overrides` instead
    /// (docs/audio-tracks-spec.md). Bit `t` = track `t`; kept current by
    /// `App::sync_audio_track_playback`.
    pub(super) audio_track_lanes: AtomicU64,
    /// Scene-scoped manual-override latch (takes spec 10): set by a manual
    /// SCENE launch during song playback/capture. While set, the song's
    /// SCENE-LEVEL authority is suspended too — the control-side row mirror
    /// must not move the session's current scene, the `current_pattern`
    /// atomic, or the bus pattern (scene-keyed reactive bindings and bus/
    /// group fx recall would audibly re-apply the row's scene over the
    /// performer's launch). Cleared with the track latch (Back to Song,
    /// transport stop, punch-out); per-track Back to Song leaves it.
    /// Transient transport state; never serialized.
    pub(super) song_scene_latch: AtomicBool,
    /// Which lanes the CURRENTLY MIRRORED song row resolves to a take chunk
    /// (takes spec 11.2 UX). Written by the control-side row mirror; read by
    /// `track_pattern_cells` so the mixer clip grid never marks a scene clip
    /// "playing" while the lane is actually playing a take. Transient
    /// transport state; never serialized. Bit `t` = track `t`.
    pub(super) song_take_lane_mask: AtomicU64,
    /// Tracks whose live device state is on loan to a sound binding (takes
    /// spec 16.2): the mirror shows a take's or a track clip's frozen
    /// devices instead of the effective scene pattern's. Any session
    /// save-back (`capture_current_pattern_snapshot`) would otherwise write
    /// the borrowed sound over the scene pattern, so capture releases these
    /// lanes first. Transient; never serialized. Bit `t` = track `t`.
    pub(super) sound_binding_borrowed: AtomicU64,
    /// Per borrowed track, the pool pattern whose device state the live
    /// mirror is showing. Device edits key off "is this pattern the live
    /// mirror?" (`mirror_device_pattern_id`), which is the bound pattern
    /// while a lane is borrowed and the effective scene pattern otherwise.
    pub(super) sound_binding_patterns: Mutex<HashMap<usize, PatternId>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrackOutputEvent {
    pub track: usize,
    pub sample_time: u64,
    pub beat: f64,
    pub transpose: f32,
    pub velocity: f32,
    /// What the instrument sounds, for `(read (track n :chord :output))`.
    pub harmony: TrackOutputPitches,
}

/// The pitches one enqueued trigger sounds (semitones from the track root,
/// after MIDI FX and fit-to-scale, before the project's global transpose so
/// they share a space with a follower's own pre-global note) and the beat
/// its gate closes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TrackOutputPitches {
    pub end_beat: f64,
    pub count: usize,
    pub pitches: [f32; crate::audio::MAX_VOICES],
}

impl TrackOutputPitches {
    pub fn pitches(&self) -> &[f32] {
        &self.pitches[..self.count.min(self.pitches.len())]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveNoteActivity {
    pub note: u8,
    pub velocity: f32,
    /// Monotonic identity of the most recent note-on for this track and pitch.
    /// A changed ID is an onset even when the note never left the active set.
    pub trigger_id: u64,
}

pub(super) const TRACK_OUTPUT_EVENT_HISTORY_CAP: usize = 1024;

/// One explicit p-lock (or live macro / scene-push value) the scheduler
/// applied at a trigger, for the live p-lock stream
/// (`transport.plock-events`). Small and `Copy`: pushed lock-free from the
/// scheduler thread without allocating.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlockOutputEvent {
    pub track: u32,
    /// -1 for the instrument slot, else the effect slot index.
    pub device_slot: i32,
    pub param_idx: u32,
    /// The trigger's absolute beat.
    pub beat: f64,
    /// The applied value in stored (descriptor) units.
    pub value: f32,
    /// Whether the value came from the live macro layer (a scene push /
    /// scene morph or a macro) rather than a stored p-lock.
    pub from_macro: bool,
}

/// Bounded lock-free queue between the scheduler and the drain.
pub(super) const PLOCK_OUTPUT_QUEUE_CAP: usize = 4096;
/// Drained p-lock history kept for `transport.plock-events`.
pub(super) const PLOCK_OUTPUT_EVENT_HISTORY_CAP: usize = 2048;

#[derive(Clone, Debug, Default)]
pub struct PatternSwitchProfile {
    pub total: Duration,
    pub capture_current_snapshot: Duration,
    pub scene_lock_wait: Duration,
    pub save_current_snapshot: Duration,
    pub launch_scene_data: Duration,
    pub restore_tracks: Duration,
    pub collect_sample_ids: Duration,
    pub update_pattern_atoms: Duration,
    pub schedule_mod_resync: Duration,
    pub publish_scheduler_snapshot: Duration,
}

#[derive(Clone, Debug)]
pub struct PatternSwitchResult {
    pub sample_ids: Vec<(i32, String, u32)>,
    pub profile: PatternSwitchProfile,
}

pub(super) const TOPOLOGY_EDIT_NONE: u32 = 0;
pub(super) const TOPOLOGY_EDIT_DELETE_TRACK: u32 = 1;

pub(super) fn capture_track_params_snapshot(track_params: &TrackParams) -> TrackParamsSnapshot {
    TrackParamsSnapshot {
        gate: track_params.is_gate_on(),
        attack_ms: track_params.get_attack_ms(),
        release_ms: track_params.get_release_ms(),
        swing: track_params.get_swing(),
        swing_resolution: track_params.get_swing_resolution(),
        num_steps: track_params.get_num_steps(),
        loop_start: track_params.get_loop_start(),
        loop_end: track_params.get_loop_end(),
        volume: track_params.get_volume(),
        pan: track_params.get_pan(),
        mute: track_params.is_muted(),
        send: track_params.get_send(),
        output: track_params.output(),
        sends: track_params.sends(),
        polyphonic: track_params.is_polyphonic(),
        max_polyphony: track_params.get_max_polyphony(),
        timebase: track_params.get_timebase(),
        accumulator_idx: track_params.get_accumulator_idx(),
        script_accumulator_name: track_params.script_accumulator_name(),
        midi_fx_chain: track_params.midi_fx_chain(),
        midi_fx_position: track_params.get_midi_fx_position(),
        accum_limit: track_params.get_accum_limit(),
        accum_mode: track_params.get_accum_mode(),
        fts_scale: track_params.get_fts_scale(),
        tuning: track_params.tuning(),
        mono_trigger: track_params.get_mono_trigger(),
        voice_priority: track_params.get_voice_priority(),
        mute_group: track_params.get_mute_group(),
        global_transpose: track_params.uses_global_transpose(),
        mod_roles: track_params.mod_roles(),
    }
}

pub(super) fn restore_track_params_snapshot(track_params: &TrackParams, snapshot: &TrackParamsSnapshot) {
    track_params.gate.store(snapshot.gate, Ordering::Relaxed);
    track_params.set_attack_ms(snapshot.attack_ms);
    track_params.set_release_ms(snapshot.release_ms);
    track_params.set_swing(snapshot.swing);
    track_params.set_swing_resolution(snapshot.swing_resolution);
    track_params.set_num_steps(snapshot.num_steps);
    track_params.set_loop_start(snapshot.loop_start);
    track_params.set_loop_end(snapshot.loop_end);
    track_params.set_volume(snapshot.volume);
    track_params.set_pan(snapshot.pan);
    track_params.set_mute(snapshot.mute);
    track_params.set_send(snapshot.send);
    track_params.set_output(snapshot.output.clone());
    track_params.set_sends(snapshot.sends.clone());
    track_params.polyphonic.store(snapshot.polyphonic, Ordering::Relaxed);
    track_params.set_max_polyphony(snapshot.max_polyphony);
    track_params.set_timebase(snapshot.timebase);
    track_params.set_accumulator_idx(snapshot.accumulator_idx);
    track_params.set_script_accumulator_name(snapshot.script_accumulator_name.clone());
    track_params.set_midi_fx_chain(snapshot.midi_fx_chain.clone());
    track_params.set_midi_fx_position(snapshot.midi_fx_position);
    track_params.set_accum_limit(snapshot.accum_limit);
    track_params.set_accum_mode(snapshot.accum_mode);
    track_params.set_fts_scale(snapshot.fts_scale);
    track_params.set_tuning(snapshot.tuning.clone());
    track_params.set_mono_trigger(snapshot.mono_trigger);
    track_params.set_voice_priority(snapshot.voice_priority);
    track_params.set_mute_group(snapshot.mute_group);
    track_params.set_global_transpose(snapshot.global_transpose);
    track_params.set_mod_roles(snapshot.mod_roles);
}

#[cfg(test)]
mod voice_count_table_tests {
    use super::VoiceCountTable;
    use std::sync::atomic::Ordering;

    #[test]
    fn live_indices_track_nonzero_counts_across_words() {
        let table = VoiceCountTable::new(130);
        assert_eq!(table.live_indices().count(), 0);
        for idx in [0, 63, 64, 129] {
            table.store(idx, 12, Ordering::Release);
        }
        table.store(63, 0, Ordering::Release);
        table.store(129, 3, Ordering::Release);
        assert_eq!(table.live_indices().collect::<Vec<_>>(), vec![0, 64, 129]);
        assert_eq!(table.load(129, Ordering::Acquire), 3);
        assert_eq!(table.load(63, Ordering::Acquire), 0);
        for idx in 0..table.len() {
            let listed = table.live_indices().any(|live| live == idx);
            assert_eq!(listed, table.load(idx, Ordering::Relaxed) != 0, "index {idx}");
        }
    }
}
