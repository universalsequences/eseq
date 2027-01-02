#[path = "sequencer/clock.rs"]
mod clock;
#[path = "sequencer/data.rs"]
mod data;
#[path = "sequencer/pad_variants/mod.rs"]
pub mod pad_variants;
#[path = "sequencer/snapshot.rs"]
mod snapshot;
#[path = "sequencer/state/mod.rs"]
mod state;

pub(crate) use data::RollInputState;

#[allow(unused_imports)]
pub use clock::{SequencerClock, TrackClockState};
#[allow(unused_imports)]
pub use data::{
    bar_of_step, ceil_to_grid, rack_slot_pool_index, sync_beats, BarTransposeData, BusId,
    ChordData, ChordSnapshot, NoteId, new_note_id, note_id_or_new,
    CustomInstrumentRunMode, PatternStepGeometry, effective_loop_window,
    InstrumentType, KeyboardTrigger, LiveNoteSource, LiveNoteOrigin, LiveInputEvent, MidiFxPosition, MonoTrigger, VoicePriority, ModInputRole, ModInputRoles, ModSteps, ModConnection, ModDestination,
    LiveTriggerStamp, LiveTriggerStampRing, RollCommand, RollHitRecorded, SequenceRollSource,
    StepData, StepParam, SwingResolution, Timebase, TimebasePLockData, TrackOutput, TrackParams,
    TrackParamsSnapshot, TrackPattern, TrackSendBaseline, TrackSendPLockData,
    TrackSendRuntimeTarget, TrackSendSnapshot, TRACK_ATTACK_MAX_MS, TrackSoundState, Trigger, DEFAULT_BPM,
    DEFAULT_BUS_A_ID, DEFAULT_BUS_B_ID, DRUM_RACK_FIRST_PAD_NOTE, DRUM_RACK_LAST_PAD_NOTE,
    DRUM_RACK_TOTAL_PAD_NOTES, EXT_MOD_INPUT_COUNT, MAX_TRACK_MOD_OUTPUTS, MOD_PORT_COUNT,
    visible_mod_inputs, MAX_INSTRUMENT_ENGINES, MAX_RACK_SLOTS,
    BARS_PER_PATTERN, BAR_TRANSPOSE_LIMIT,
    MAX_SAMPLER_POOLS, MAX_STEPS, MAX_TRACKS, MIX_BUS_ID, NUM_PARAMS, STEPS_PER_PAGE, SYNC_COUNT,
    SYNC_RESOLUTIONS, TRACK_PATTERN_WORDS, RETRIG_INFINITE, RETRIG_RATE_PITCH_THRESHOLD,
    RETRIG_RATE_SEMITONE, format_retrig_rate, retrig_rate_hz, MAX_PAD_VARIANT,
};
#[allow(unused_imports)]
pub use snapshot::{
    SequencerSnapshot, SequencerStepSnapshot, SequencerTrackSnapshot, SequencerTransportSnapshot,
};
#[allow(unused_imports)]
pub use state::{
    InstanceSlotChange, InstanceSlotLocation, remap_document_routes,
    arrangement_for_serialization, arrangement_scene_spans, loose_pattern_file_id,
    compile_arrangement, insert_clip_sorted, legacy_backdrop_spans, migrate_legacy_backdrops,
    insert_rack_clip_sorted, lower_rows_to_arrangement, occlude_rack_span, occlude_span,
    pattern_play_step, restamp_changed_scene_spans, restamped_clip, stamp_scene_clips, stamp_scene_clips_around_takes, LaneSpan, RackArrClip,
    stamped_clip_override, ArrClip, LegacyBackdropSpan, SceneSpan,
    ArrangementContext, ClipId, ProjectArrangement, SceneEvent, SongCompileContext,
    automation_target, AutomationLane, AutomationShape, AutomationSpan, ScheduledAutomation,
    ComboEvent, ComboEventKind, ComboLaneTarget, ComboRegion,
    ScenePushPoint, ScenePushRegion, ScenePushSchedule, ScheduledScenePush, thin_scene_push_points,
    DEFAULT_ARRANGEMENT_END, DEFAULT_LOOP_RANGE,
    default_empty_effect_chain, default_rack_macros, format_song_row_positions, project_lanes,
    VoiceCountTable,
    remap_scene_index_after_move, remap_song_after_scene_delete, remap_song_after_scene_move,
    song_for_serialization, song_rows_referencing_scene,
    song_rows_referencing_track_pattern, state_at_beat, BusPatternSnapshot,
    validate_track_take_pool, LaneClip, LaneSource, ProjectSong, ProjectSongRow,
    ProjectSongTrackOverride, SerializedSongContext, SongProjectContext, SongRowId, TakeId,
    TrackTake, TrackTakePool,
    ActiveNoteActivity, AudibleSongRowApplied, LiveLockEntry, LiveLockTarget, RuntimeSong, RuntimeSongRow, SongChunkPlan,
    SongPlaybackCommand, SongPlaybackMailbox, SongPlaybackNotice, SongPlaybackRuntime,
    SongPositionShared, SongRenderMapping, AudioClip, AudioClipId, AudioClipStore, ClipEdit, ClipEditOp, ClipFollowAction, EdgeMode, EditPos, EditRange, FadeDirection, ProjectAudioClip, SliceWarpMode, AudioRegion, AudioSourceId, AudioSourceMeta, AudioLockView, ChannelMode, RegionLock, RegionLockTarget, RegionWarp, WarpMode,
    audio_frames_to_beats, crossfade_gains, crossfade_room, crossfade_window, fade_curve_for_midpoint,
    fade_curve_power, fade_shape, regions_abut, FadeHandle,
    DeviceParamPrintOverride, DeviceParamPrintTarget, DeviceParamPrintValues, RackMacroPrintOverride,
    PrintBoundary, PrintBoundaryLog, ScheduledStep, ScheduledStepLog, StepPrintHeard,
    EffectInstanceId, InstrumentDeviceValuesSnapshot, InstrumentSlotResetSummary,
    GeneratorTickErrorNotice, MidiFxInstanceId, PatternId, PatternSnapshot, ProjectScenes, RackClip, RackClipBank, RackClipId, rack_clip_label, PublishedSequencer, RackMacro, RackMacroCurve,
    ResolvedSceneSlot, SceneSlotStore, SCENE_COLOR_SLOT, SCENE_SLOT_SOFT_SERIALIZED_BYTES, SCENE_TRANSPOSE_SLOT,
    rack_choke_key,
    RackMacroField, RackMacroId, RackMacroMapping, RackMacroTarget, RackSlotId, RackSlotParam,
    RackSlotParamPlocks, RackSlotSnapshot, RackSlotValuesSnapshot, RackTrackSnapshot,
    auto_wire_sequencer_outputs, next_sequencer_slot_id, NoteCombineMode, SequencerChainMode,
    SequencerDeviceKind, SequencerOutputRoute, SequencerOutputTarget, SequencerPitchQuantize,
    SequencerResetMode, SequencerSlotSnapshot,
    RackMacroPatternStateSnapshot, RackSlotPatternStateSnapshot, RecordPosition, SequencerState,
    StepCellSnapshot,
    StepSlotPlocks, StepSnapshot, TrackId,
    TrackInstrumentPatternState, TrackInstrumentPatternStateSnapshot, TrackOutputEvent,
    PlockOutputEvent,
    TrackOutputPitches,
    Mix, MixId, Patch, PatchId, SoundEntityMeta, SoundRefs, StoredPattern, TrackPatternSeq,
    TrackSoundPool, SOUND_COLOR_SET,
    Scene, SceneBank, SceneBankId, SceneCellClear, SceneId, TrackPatternCellView, TrackPatternData, TrackPatternId, TrackPatternPool, TrackRegistry, TrackRegistryError,
    TrackPatternLaneState, MAX_SCENES_PER_BANK,
    NeuralInstrumentOverrideState, TrackEffectBindingStateSnapshot,
    RACK_MACRO_COUNT, RACK_SLOT_PARAM_COUNT,
    resolve_slot_enabled, scene_bank_auto_label, BankMask, BankUsage, BankParkingRow, BankState, KitMembers, ParkedInstances, ParkedKits, ParkedSet, SceneParking, SceneSwapInheritance, SlotEnable,
};
