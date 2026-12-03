use super::*;
use crate::effects::EffectDescriptor;
use crate::lisp_host::{DGenInput, DGenManifest, DGenModOutput, DGenModOutputRole, DGenParam};
use crate::sequencer::{
    KeyboardTrigger, LiveNoteSource, NoteCombineMode, SequencerChainMode, SequencerSlotSnapshot,
};
use std::os::raw::c_void;

struct GraphGuard(engine::HeadlessEngine);
impl Drop for GraphGuard {
    fn drop(&mut self) {
        unsafe {
            self.0.destroy();
        }
    }
}

/// Echoes `in[3]` (trigger) to `out[0]` (`@role trigger`), writes `+7.0` semitones
/// to `out[1]` (`@role note`), `4.0` steps to `out[2]` (`@role duration`), and
/// copies `memory[0]` (param 0) to `out[3]` (`@role mod`).
unsafe extern "C" fn echo_and_param_process(
    inp: *const *const f32,
    out: *const *mut f32,
    nframes: u32,
    memory: *mut c_void,
    _ctx: *const eseq_dgen_abi::DGenProcessContextV1,
    _services: *const eseq_dgen_abi::DGenHostServicesV1,
) {
    let nf = nframes as usize;
    let trig_in = std::slice::from_raw_parts(*inp.add(3), nf);
    let trig_out = std::slice::from_raw_parts_mut(*out.add(0), nf);
    let note_out = std::slice::from_raw_parts_mut(*out.add(1), nf);
    let dur_out = std::slice::from_raw_parts_mut(*out.add(2), nf);
    let mod_out = std::slice::from_raw_parts_mut(*out.add(3), nf);
    let param0 = *(memory as *const f32);
    for i in 0..nf {
        trig_out[i] = if trig_in[i] >= 0.5 { 1.0 } else { 0.0 };
        note_out[i] = 7.0;
        dur_out[i] = 4.0;
        mod_out[i] = param0;
    }
}

/// Delays every incoming `in[3]` trigger impulse by 32 samples and emits it on
/// `out[0]` (`@role trigger`) with `out[1] = 12.0` (`@role note`).
unsafe extern "C" fn delay32_process(
    inp: *const *const f32,
    out: *const *mut f32,
    nframes: u32,
    memory: *mut c_void,
    _ctx: *const eseq_dgen_abi::DGenProcessContextV1,
    _services: *const eseq_dgen_abi::DGenHostServicesV1,
) {
    let nf = nframes as usize;
    let trig_in = std::slice::from_raw_parts(*inp.add(3), nf);
    let trig_out = std::slice::from_raw_parts_mut(*out.add(0), nf);
    let note_out = std::slice::from_raw_parts_mut(*out.add(1), nf);
    let mem = std::slice::from_raw_parts_mut(memory as *mut f32, 64);
    // mem[0] = write cursor; mem[1..33] = 32-sample delay ring
    let mut cursor = (mem[0] as usize) % 32;
    for i in 0..nf {
        let delayed = mem[1 + cursor];
        mem[1 + cursor] = if trig_in[i] >= 0.5 { 1.0 } else { 0.0 };
        cursor = (cursor + 1) % 32;
        trig_out[i] = delayed;
        note_out[i] = 12.0;
    }
    mem[0] = cursor as f32;
}

/// Emits a trigger on frame 0 whenever `in[4]` (clock) advances and `in[0]` (gate) > 0.5.
unsafe extern "C" fn clock_gated_process(
    inp: *const *const f32,
    out: *const *mut f32,
    nframes: u32,
    _memory: *mut c_void,
    _ctx: *const eseq_dgen_abi::DGenProcessContextV1,
    _services: *const eseq_dgen_abi::DGenHostServicesV1,
) {
    let nf = nframes as usize;
    let gate = std::slice::from_raw_parts(*inp.add(0), nf);
    let trig = std::slice::from_raw_parts(*inp.add(3), nf);
    let clock = std::slice::from_raw_parts(*inp.add(4), nf);
    let trig_out = std::slice::from_raw_parts_mut(*out.add(0), nf);
    let mod_out = std::slice::from_raw_parts_mut(*out.add(1), nf);
    for i in 0..nf {
        trig_out[i] = if trig[i] >= 0.5 && gate[i] >= 0.5 { 1.0 } else { 0.0 };
        mod_out[i] = clock[i];
    }
}

fn standard_inputs() -> Vec<DGenInput> {
    vec![
        DGenInput { channel: 0, name: "gate".into() },
        DGenInput { channel: 1, name: "pitch".into() },
        DGenInput { channel: 2, name: "velocity".into() },
        DGenInput { channel: 3, name: "trigger".into() },
        DGenInput { channel: 4, name: "clock".into() },
    ]
}

fn echo_manifest() -> DGenManifest {
    DGenManifest {
        effect_latency_samples: None,
        tail_sleep: None,
        dylib_path: Default::default(),
        asset_base: None,
        version: 3,
        process_abi: "dgen-host-abi-v1".into(),
        total_memory_slots: 4,
        params: vec![DGenParam {
            name: "rate".into(),
            display_name: "rate".into(),
            cell_id: 0,
            cell_span: 1,
            default: 0.25,
            min: 0.0,
            max: 1.0,
            unit: None,
            hidden: false,
            group: None,
            env: None,
            role: None,
            options: None,
        }],
        groups: vec![],
        envelopes: vec![],
        inputs: standard_inputs(),
        modulators: vec![],
        mod_outputs: vec![
            DGenModOutput {
                slot: 1,
                channel: 0,
                name: "trig".into(),
                range: "unipolar".into(),
                role: DGenModOutputRole::Trigger,
            },
            DGenModOutput {
                slot: 2,
                channel: 1,
                name: "note".into(),
                range: "unipolar".into(),
                role: DGenModOutputRole::Note,
            },
            DGenModOutput {
                slot: 3,
                channel: 2,
                name: "dur".into(),
                range: "unipolar".into(),
                role: DGenModOutputRole::Duration,
            },
            DGenModOutput {
                slot: 4,
                channel: 3,
                name: "mod1".into(),
                range: "unipolar".into(),
                role: DGenModOutputRole::Mod,
            },
        ],
        amp_output_channel: None,
        probes: vec![],
        mod_destinations: vec![],
        n_inputs: 5,
        n_outputs: 4,
        tensors: vec![],
        tensor_init_data: vec![],
        voice_cell_id: None,
        binding_shapes: Default::default(),
    }
}

fn delay32_manifest() -> DGenManifest {
    DGenManifest {
        effect_latency_samples: None,
        tail_sleep: None,
        dylib_path: Default::default(),
        asset_base: None,
        version: 3,
        process_abi: "dgen-host-abi-v1".into(),
        total_memory_slots: 64,
        params: vec![],
        groups: vec![],
        envelopes: vec![],
        inputs: standard_inputs(),
        modulators: vec![],
        mod_outputs: vec![
            DGenModOutput {
                slot: 1,
                channel: 0,
                name: "trig".into(),
                range: "unipolar".into(),
                role: DGenModOutputRole::Trigger,
            },
            DGenModOutput {
                slot: 2,
                channel: 1,
                name: "note".into(),
                range: "unipolar".into(),
                role: DGenModOutputRole::Note,
            },
        ],
        amp_output_channel: None,
        probes: vec![],
        mod_destinations: vec![],
        n_inputs: 5,
        n_outputs: 2,
        tensors: vec![],
        tensor_init_data: vec![],
        voice_cell_id: None,
        binding_shapes: Default::default(),
    }
}

fn clock_gated_manifest() -> DGenManifest {
    DGenManifest {
        effect_latency_samples: None,
        tail_sleep: None,
        dylib_path: Default::default(),
        asset_base: None,
        version: 3,
        process_abi: "dgen-host-abi-v1".into(),
        total_memory_slots: 4,
        params: vec![],
        groups: vec![],
        envelopes: vec![],
        inputs: standard_inputs(),
        modulators: vec![],
        mod_outputs: vec![
            DGenModOutput {
                slot: 1,
                channel: 0,
                name: "trig".into(),
                range: "unipolar".into(),
                role: DGenModOutputRole::Trigger,
            },
            DGenModOutput {
                slot: 2,
                channel: 1,
                name: "clk".into(),
                range: "unipolar".into(),
                role: DGenModOutputRole::Mod,
            },
        ],
        amp_output_channel: None,
        probes: vec![],
        mod_destinations: vec![],
        n_inputs: 5,
        n_outputs: 2,
        tensors: vec![],
        tensor_init_data: vec![],
        voice_cell_id: None,
        binding_shapes: Default::default(),
    }
}

struct StageRig {
    _guard: GraphGuard,
    app: crate::app::App,
    data: Box<AudioCallbackData>,
}

impl StageRig {
    fn new() -> Self {
        seq_mod_lanes::clear_all();
        let engine = engine::init_headless_engine(48_000, 2).unwrap();
        let guard = GraphGuard(engine);
        let engine = &guard.0;
        let (tx, rx) = std::sync::mpsc::channel();
        let mut app = crate::app::App::new(
            engine.state.clone(),
            engine.lg_ptr,
            engine.sample_rate,
            engine.buses.clone(),
            engine.master_recorder.clone(),
            tx,
        );
        app.graph_controller().add_blank_sampler_track().unwrap();
        let state = &engine.state;
        state.publish_scheduler_snapshot();
        let data = new_audio_callback_data(
            engine.lg_ptr.0,
            state.clone(),
            48_000,
            2,
            512,
            engine.master_recorder.clone(),
            rx,
            engine.buses.bus_effect_runtime.clone(),
            Arc::new(ScheduledEventQueue::new()),
            Arc::new(AtomicU64::new(0)),
        );
        Self {
            _guard: guard,
            app,
            data,
        }
    }

    fn install_slots(&mut self, slots: Vec<(SequencerSlotSnapshot, DGenManifest, DGenProcessFn)>) {
        let mut snapshots = Vec::new();
        let mut runtimes = Vec::new();
        for (snap, manifest, process_fn) in slots {
            runtimes.push(CompiledSequencerSlotRuntime::from_manifest(
                snap.id, &manifest, process_fn,
            ));
            snapshots.push(snap);
        }
        {
            let mut chains = self.app.state.pattern.sequencer_slots.lock().unwrap();
            chains[0] = snapshots;
        }
        self.app
            .state
            .sequencer_runtime_handoff()
            .publish_track(0, runtimes);
        self.app.state.publish_scheduler_snapshot();
        self.data.state.snapshot_handoff().refresh(
            &mut self.data.scheduler_snapshot,
            &mut self.data.scheduler_snapshot_version,
        );
    }

    fn push_step_event(&mut self, frame_offset: u32, step_idx: usize, transpose: f32) {
        let mut ev = crate::audio::tests::test_block_trigger_with(0, 0, transpose, 0.8);
        if let BlockEventKind::Scheduled(ref mut scheduled) = ev.kind {
            if let ScheduledEventKind::ResolvedTrigger { ref mut step, .. } =
                Arc::make_mut(&mut scheduled.event).kind
            {
                *step = step_idx;
            }
        }
        let seq = self.data.event_seq;
        self.data.event_seq = self.data.event_seq.wrapping_add(1);
        try_push_block_event(&mut self.data, frame_offset, seq, ev.kind);
    }
}

#[test]
fn zero_block_latency_step_to_sequencer_trigger_lands_in_same_block() {
    let mut rig = StageRig::new();
    let manifest = echo_manifest();
    let desc = EffectDescriptor::from_lisp_manifest("echo", &manifest.params, 5, 4, None);
    let slot = SequencerSlotSnapshot::new_dgen("echo".into(), &manifest, desc);
    rig.install_slots(vec![(slot, manifest, echo_and_param_process)]);

    rig.push_step_event(64, 0, 2.0);
    run_sequencer_stage(
        &mut rig.data,
        1,
        512,
        true,
        HostTransportClock {
            bar_phase: 0.0,
            bar_phase_increment: 120.0 / (48_000.0 * 240.0),
        },
    );

    // Transform mode consumed the raw step and emitted SeqTrigger at the EXACT
    // same frame_offset (64) in block 0 — zero-block latency!
    assert_eq!(rig.data.block_events.len(), 1);
    let ev = &rig.data.block_events[0];
    assert_eq!(ev.frame_offset, 64);
    let BlockEventKind::SeqTrigger(trig) = ev.kind else {
        panic!("expected SeqTrigger, got {:?}", ev.kind);
    };
    assert_eq!(trig.track_idx, 0);
    assert_eq!(trig.note_semitones, Some((7.0, NoteCombineMode::Add)));
    assert_eq!(trig.duration_steps, Some(4.0));
}

#[test]
fn sample_exact_plock_sub_slicing_changes_param_at_exact_step_frame() {
    let mut rig = StageRig::new();
    let manifest = echo_manifest();
    let desc = EffectDescriptor::from_lisp_manifest("echo", &manifest.params, 5, 4, None);
    let mut slot = SequencerSlotSnapshot::new_dgen("echo".into(), &manifest, desc);
    slot.params.defaults[0] = 0.25;
    slot.params.plocks.set(4, 0, Some(0.90));
    rig.install_slots(vec![(slot, manifest, echo_and_param_process)]);

    // Step 4 lands at frame 128 inside the 512-sample block.
    rig.push_step_event(128, 4, 0.0);
    run_sequencer_stage(
        &mut rig.data,
        1,
        512,
        true,
        HostTransportClock {
            bar_phase: 0.0,
            bar_phase_increment: 120.0 / (48_000.0 * 240.0),
        },
    );

    let lane = seq_mod_lanes::lane_index(0, 0).unwrap();
    assert!(seq_mod_lanes::lane_active(lane));
    // Frames 0..128 must see default 0.25; frames 128..512 must see p-locked 0.90!
    assert!((seq_mod_lanes::read_sample(lane, 0) - 0.25).abs() < 1e-6);
    assert!((seq_mod_lanes::read_sample(lane, 127) - 0.25).abs() < 1e-6);
    assert!((seq_mod_lanes::read_sample(lane, 128) - 0.90).abs() < 1e-6);
    assert!((seq_mod_lanes::read_sample(lane, 511) - 0.90).abs() < 1e-6);

    // Next block with no step must hold step 4's p-lock (0.90) until the next step arrives!
    rig.data.block_events.clear();
    run_sequencer_stage(
        &mut rig.data,
        1,
        512,
        true,
        HostTransportClock {
            bar_phase: 0.0,
            bar_phase_increment: 120.0 / (48_000.0 * 240.0),
        },
    );
    assert!((seq_mod_lanes::read_sample(lane, 0) - 0.90).abs() < 1e-6);

    // Step 5 (unlocked) lands at frame 200 and snaps param 0 back to default 0.25 at frame 200!
    rig.push_step_event(200, 5, 0.0);
    run_sequencer_stage(
        &mut rig.data,
        1,
        512,
        true,
        HostTransportClock {
            bar_phase: 0.0,
            bar_phase_increment: 120.0 / (48_000.0 * 240.0),
        },
    );
    assert!((seq_mod_lanes::read_sample(lane, 199) - 0.90).abs() < 1e-6);
    assert!((seq_mod_lanes::read_sample(lane, 200) - 0.25).abs() < 1e-6);
}

#[test]
fn two_slot_chaining_runs_both_slots_in_same_block_with_zero_latency() {
    let mut rig = StageRig::new();
    let m0 = echo_manifest();
    let d0 = EffectDescriptor::from_lisp_manifest("echo", &m0.params, 5, 4, None);
    let slot0 = SequencerSlotSnapshot::new_dgen("echo".into(), &m0, d0); // Transform

    let m1 = delay32_manifest();
    let d1 = EffectDescriptor::from_lisp_manifest("delay32", &m1.params, 5, 2, None);
    let mut slot1 = SequencerSlotSnapshot::new_dgen("delay32".into(), &m1, d1);
    slot1.mode = SequencerChainMode::Layer;

    rig.install_slots(vec![
        (slot0, m0, echo_and_param_process),
        (slot1, m1, delay32_process),
    ]);

    rig.push_step_event(64, 0, 0.0);
    run_sequencer_stage(
        &mut rig.data,
        1,
        512,
        true,
        HostTransportClock {
            bar_phase: 0.0,
            bar_phase_increment: 120.0 / (48_000.0 * 240.0),
        },
    );

    assert_eq!(rig.data.block_events.len(), 2);
    assert_eq!(rig.data.block_events[0].frame_offset, 64);
    assert_eq!(rig.data.block_events[1].frame_offset, 96);
    let BlockEventKind::SeqTrigger(first) = rig.data.block_events[0].kind else {
        panic!("expected first SeqTrigger");
    };
    let BlockEventKind::SeqTrigger(second) = rig.data.block_events[1].kind else {
        panic!("expected second SeqTrigger");
    };
    assert_eq!(first.note_semitones, Some((7.0, NoteCombineMode::Add)));
    assert_eq!(second.note_semitones, Some((12.0, NoteCombineMode::Add)));
}

#[test]
fn unclamped_note_roles_support_add_replace_and_track_scale_quantization() {
    let mut rig = StageRig::new();
    // Enable Major FTS scale (index 1) on track 0.
    rig.app.state.pattern.track_params[0].set_fts_scale(1);
    rig.app.state.publish_scheduler_snapshot();
    rig.data.state.snapshot_handoff().refresh(
        &mut rig.data.scheduler_snapshot,
        &mut rig.data.scheduler_snapshot_version,
    );

    let defaults = crate::scheduler::default_mod_trigger(&rig.data.scheduler_snapshot, 0).unwrap();
    let mut base = defaults.resolved;
    base.transpose = 2.0; // D
    let chord = defaults.chord;

    // Add: 2 + 5 = 7 (G, in C Major)
    let (added, _) = apply_seq_overrides(
        &rig.data.scheduler_snapshot,
        SeqTriggerEvent {
            track_idx: 0,
            velocity: Some(0.6),
            duration_steps: Some(2.5),
            note_semitones: Some((5.0, NoteCombineMode::Add)),
            quantize: SequencerPitchQuantize::Semitone,
            gate_controlled: false,
        },
        base,
        chord,
    );
    assert_eq!(added.transpose, 7.0);
    assert_eq!(added.velocity, 0.6);
    assert_eq!(added.duration, 2.5);

    // Replace: +6 (F#) snaps to C Major (F=5 or G=7) rather than staying chromatic.
    let (replaced, _) = apply_seq_overrides(
        &rig.data.scheduler_snapshot,
        SeqTriggerEvent {
            track_idx: 0,
            velocity: None,
            duration_steps: None,
            note_semitones: Some((6.0, NoteCombineMode::Replace)),
            quantize: SequencerPitchQuantize::Semitone,
            gate_controlled: false,
        },
        base,
        chord,
    );
    assert!(
        replaced.transpose == 5.0 || replaced.transpose == 7.0,
        "expected F# (6) quantized into C Major, got {}",
        replaced.transpose
    );
}

#[test]
fn live_keyboard_audition_wakes_sequencer_while_stopped_and_stops_on_release() {
    let mut rig = StageRig::new();
    let manifest = clock_gated_manifest();
    let desc = EffectDescriptor::from_lisp_manifest("clk", &manifest.params, 5, 2, None);
    let slot = SequencerSlotSnapshot::new_dgen("clk".into(), &manifest, desc);
    rig.install_slots(vec![(slot, manifest, clock_gated_process)]);

    // 1. Stopped with no keys held: idle, zero triggers, no active mod lane.
    run_sequencer_stage(
        &mut rig.data,
        1,
        512,
        false,
        HostTransportClock {
            bar_phase: 0.0,
            bar_phase_increment: 0.0,
        },
    );
    assert!(rig.data.block_events.is_empty());
    assert!(!seq_mod_lanes::lane_active(seq_mod_lanes::lane_index(0, 0).unwrap()));

    // 2. Press a live key while stopped: wakes sequencer, emits trigger at frame 0,
    //    and advances local BPM clock!
    let note_on = KeyboardTrigger {
        track: 0,
        transpose: 5.0,
        velocity: 0.75,
        note_off: false,
        source: Some(LiveNoteSource::Key('a')),
        variant: 0,
        generation: 1,
    };
    rig.data.sequencer_stage.record_live_keyboard_note(&note_on);
    run_sequencer_stage(
        &mut rig.data,
        1,
        512,
        false,
        HostTransportClock {
            bar_phase: 0.0,
            bar_phase_increment: 0.0,
        },
    );
    assert_eq!(rig.data.block_events.len(), 1);
    assert_eq!(rig.data.block_events[0].frame_offset, 0);
    let lane = seq_mod_lanes::lane_index(0, 0).unwrap();
    assert!(seq_mod_lanes::lane_active(lane));
    assert!(seq_mod_lanes::read_sample(lane, 511) > seq_mod_lanes::read_sample(lane, 0));

    // 3. Release live key: subsequent block while stopped goes silent/idle.
    rig.data.block_events.clear();
    let note_off = KeyboardTrigger {
        note_off: true,
        ..note_on
    };
    rig.data.sequencer_stage.record_live_keyboard_note(&note_off);
    run_sequencer_stage(
        &mut rig.data,
        1,
        512,
        false,
        HostTransportClock {
            bar_phase: 0.0,
            bar_phase_increment: 0.0,
        },
    );
    rig.data.block_events.clear();
    run_sequencer_stage(
        &mut rig.data,
        1,
        512,
        false,
        HostTransportClock {
            bar_phase: 0.0,
            bar_phase_increment: 0.0,
        },
    );
    assert!(rig.data.block_events.is_empty());
    assert!(!seq_mod_lanes::lane_active(lane));
}

#[test]
fn seq_mod_lanes_feeds_mod_in_clip_in_same_block_with_zero_latency() {
    let mut rig = StageRig::new();
    let manifest = echo_manifest();
    let desc = EffectDescriptor::from_lisp_manifest("echo", &manifest.params, 5, 4, None);
    let mut slot = SequencerSlotSnapshot::new_dgen("echo".into(), &manifest, desc);
    slot.params.defaults[0] = 0.65;
    rig.install_slots(vec![(slot, manifest, echo_and_param_process)]);

    let clip_id = rig.app.graph.track_node_ids[0].mod_in_clip_ids[0];
    let mut out = vec![0.0_f32; 512 * 2];

    // Run sequencer stage then render_chunk in the SAME block!
    run_sequencer_stage(
        &mut rig.data,
        1,
        512,
        true,
        HostTransportClock {
            bar_phase: 0.0,
            bar_phase_increment: 120.0 / (48_000.0 * 240.0),
        },
    );
    render_chunk(&mut rig.data, &mut out);

    // The track's mod_in_clip node (slot 0) is watched and must publish peak
    // level 0.65 in MOD_TAP_STATE_LEVEL right in THIS SAME BLOCK — zero latency!
    let mut state_cells = [0.0_f32; crate::instruments::track_modulator::MOD_IN_CLIP_STATE_SIZE];
    let mut state_size = 0;
    unsafe {
        assert!(get_node_state_into(
            rig.data.lg.0,
            clip_id,
            state_cells.as_mut_ptr().cast(),
            std::mem::size_of_val(&state_cells),
            &mut state_size,
        ));
    }
    let level = state_cells[crate::instruments::track_modulator::MOD_TAP_STATE_LEVEL];
    assert!((level - 0.65).abs() < 1e-5, "expected mod_in_clip level 0.65, got {level}");
}

/// Process function whose visible params live at non-contiguous cell IDs
/// `0` (rate) and `6` (pitch_step), separated by hidden `__mod__*` cells `1..=5`
/// (matching every `@mod true` DGenLisp sequencer device).
unsafe extern "C" fn hidden_gap_param_process(
    inputs: *const *const f32,
    outputs: *const *mut f32,
    frame_count: u32,
    state: *mut std::ffi::c_void,
    _ctx: *const eseq_dgen_abi::DGenProcessContextV1,
    _host: *const eseq_dgen_abi::DGenHostServicesV1,
) {
    let mem = state as *const f32;
    let p0_rate = *mem.add(0);
    let p1_pitch_step = *mem.add(6);
    let in_trig = *inputs.add(3);
    let out_trig = *outputs.add(0);
    let out_note = *outputs.add(1);
    let out_vel = *outputs.add(2);
    let out_mod = *outputs.add(3);
    for i in 0..frame_count as usize {
        *out_trig.add(i) = *in_trig.add(i);
        *out_note.add(i) = p1_pitch_step;
        *out_vel.add(i) = 0.8;
        *out_mod.add(i) = p0_rate;
    }
}

#[test]
fn hidden_mod_params_do_not_shift_visible_param_cell_ids() {
    let mut rig = StageRig::new();
    let mut manifest = echo_manifest();
    manifest.total_memory_slots = 12;
    let make_param = |name: &str, cell_id: usize, default: f32, min: f32, max: f32, hidden: bool| {
        DGenParam {
            name: name.into(),
            display_name: name.into(),
            cell_id,
            cell_span: 1,
            default,
            min,
            max,
            unit: None,
            hidden,
            group: None,
            env: None,
            role: None,
            options: None,
        }
    };
    manifest.params = vec![
        make_param("rate", 0, 0.25, 0.0, 1.0, false),
        make_param("__mod__rate__active", 1, 0.0, 0.0, 1.0, true),
        make_param("__mod__rate__depth__slot1", 2, 0.0, -1.0, 1.0, true),
        make_param("__mod__rate__depth__slot2", 3, 0.0, -1.0, 1.0, true),
        make_param("__mod__rate__depth__slot3", 4, 0.0, -1.0, 1.0, true),
        make_param("__mod__rate__depth__slot4", 5, 0.0, -1.0, 1.0, true),
        make_param("pitch_step", 6, 2.0, -12.0, 12.0, false),
        make_param("__mod__pitch_step__active", 7, 0.0, 0.0, 1.0, true),
    ];

    let desc = EffectDescriptor::from_lisp_manifest("gap", &manifest.params, 5, 4, None);
    let mut slot = SequencerSlotSnapshot::new_dgen("gap".into(), &manifest, desc);
    // Descriptor param index 1 is `pitch_step` (cell_id 6, NOT cell_id 1!).
    slot.params.defaults[1] = 7.0;
    slot.params.plocks.set(4, 1, Some(-5.0));
    rig.install_slots(vec![(slot, manifest, hidden_gap_param_process)]);

    // Step 0 uses live default 7.0; step 4 overrides with p-lock -5.0.
    rig.push_step_event(16, 0, 0.0);
    rig.push_step_event(96, 4, 0.0);

    run_sequencer_stage(
        &mut rig.data,
        1,
        256,
        true,
        HostTransportClock {
            bar_phase: 0.0,
            bar_phase_increment: 120.0 / (48_000.0 * 240.0),
        },
    );

    let seq_events: Vec<(u32, Option<f32>)> = rig
        .data
        .block_events
        .iter()
        .filter_map(|e| match &e.kind {
            BlockEventKind::SeqTrigger(t) => Some((e.frame_offset, t.note_semitones.map(|(st, _)| st))),
            _ => None,
        })
        .collect();
    assert_eq!(seq_events.len(), 2, "expected 2 triggers, got {seq_events:?}");
    assert_eq!(seq_events[0], (16, Some(7.0)), "live default on param 1 must write cell_id 6");
    assert_eq!(seq_events[1], (96, Some(-5.0)), "step p-lock on param 1 must write cell_id 6");
}

#[test]
fn emitted_triggers_publish_visual_note_telemetry_for_slot() {
    let mut rig = StageRig::new();
    let mut drained = Vec::new();
    drain_sequencer_visual_events(&mut drained);
    drained.clear();

    let manifest = echo_manifest();
    let desc = EffectDescriptor::from_lisp_manifest("telemetry-test", &manifest.params, 5, 4, None);
    let slot = SequencerSlotSnapshot::new_dgen("telemetry-test".into(), &manifest, desc);
    let slot_id = slot.id;
    rig.install_slots(vec![(slot, manifest, echo_and_param_process)]);

    // Incoming step at C4 (transpose 0) + echo_seq_process adds +7 semitones => G4 (MIDI 67).
    rig.push_step_event(32, 0, 0.0);
    run_sequencer_stage(
        &mut rig.data,
        1,
        256,
        true,
        HostTransportClock {
            bar_phase: 0.0,
            bar_phase_increment: 120.0 / (48_000.0 * 240.0),
        },
    );

    drain_sequencer_visual_events(&mut drained);
    let slot_events: Vec<_> = drained.into_iter().filter(|e| e.slot_id == slot_id).collect();
    assert_eq!(slot_events.len(), 1, "expected 1 visual event for slot {slot_id}");
    assert!(
        (slot_events[0].midi_note - 67.0).abs() < 0.05,
        "expected G4 (MIDI 67), got {}",
        slot_events[0].midi_note
    );
    assert!(slot_events[0].duration_secs > 0.05);
}

#[test]
fn semitone_quantize_rounds_floats_by_default_and_raw_preserves_microtones() {
    let rig = StageRig::new();
    let mut defaults = crate::scheduler::default_mod_trigger(&rig.data.scheduler_snapshot, 0)
        .expect("default mod trigger");
    defaults.resolved.transpose = 0.0;
    defaults.chord.count = 0;

    let (rounded, _) = apply_seq_overrides(
        &rig.data.scheduler_snapshot,
        SeqTriggerEvent {
            track_idx: 0,
            velocity: None,
            duration_steps: None,
            note_semitones: Some((7.38, NoteCombineMode::Add)),
            quantize: SequencerPitchQuantize::Semitone,
            gate_controlled: false,
        },
        defaults.resolved,
        defaults.chord,
    );
    assert_eq!(rounded.transpose, 7.0);

    let (raw, _) = apply_seq_overrides(
        &rig.data.scheduler_snapshot,
        SeqTriggerEvent {
            track_idx: 0,
            velocity: None,
            duration_steps: None,
            note_semitones: Some((7.38, NoteCombineMode::Add)),
            quantize: SequencerPitchQuantize::Raw,
            gate_controlled: false,
        },
        defaults.resolved,
        defaults.chord,
    );
    assert!((raw.transpose - 7.38).abs() < 1e-5);
}

#[test]
fn chord_tone_mode_indexes_held_chord_across_octaves_as_single_notes() {
    let rig = StageRig::new();
    let mut defaults = crate::scheduler::default_mod_trigger(&rig.data.scheduler_snapshot, 0)
        .expect("default mod trigger");
    // Cmaj7: C4 (0), E4 (4), G4 (7), B4 (11)
    defaults.resolved.transpose = 0.0;
    defaults.chord.count = 4;
    defaults.chord.step_transpose = 0.0;
    defaults.chord.notes[0] = 0.0;
    defaults.chord.notes[1] = 4.0;
    defaults.chord.notes[2] = 7.0;
    defaults.chord.notes[3] = 11.0;

    for (k, expected_transpose) in [
        (0.0, 0.0),   // C4
        (1.0, 4.0),   // E4
        (2.0, 7.0),   // G4
        (3.0, 11.0),  // B4
        (4.0, 12.0),  // C5 (+1 octave)
        (5.0, 16.0),  // E5
        (-1.0, -1.0), // B3 (-1 octave)
        (-2.0, -5.0), // G3
    ] {
        let (res, ch) = apply_seq_overrides(
            &rig.data.scheduler_snapshot,
            SeqTriggerEvent {
                track_idx: 0,
                velocity: None,
                duration_steps: None,
                note_semitones: Some((k, NoteCombineMode::ChordTone)),
                quantize: SequencerPitchQuantize::Semitone,
                gate_controlled: false,
            },
            defaults.resolved,
            defaults.chord,
        );
        assert_eq!(ch.count, 0, "ChordTone must emit a single picked note for k={k}");
        assert!(
            (res.transpose - expected_transpose).abs() < 1e-5,
            "k={k}: expected {expected_transpose}, got {}",
            res.transpose
        );
    }
}

#[test]
fn live_held_polyphonic_chord_takes_priority_over_pattern_latch() {
    let mut rig = StageRig::new();
    let manifest = echo_manifest();
    let desc = EffectDescriptor::from_lisp_manifest("echo", &manifest.params, 5, 4, None);
    let mut slot = SequencerSlotSnapshot::new_dgen("echo".into(), &manifest, desc);
    slot.set_output_route(
        2,
        SequencerOutputTarget::Note {
            mode: NoteCombineMode::ChordTone,
        },
    );
    rig.install_slots(vec![(slot, manifest, echo_and_param_process)]);

    // Simulate a pattern step latching low note (-12 = C3) first.
    rig.push_step_event(0, 0, -12.0);
    run_sequencer_stage(
        &mut rig.data,
        1,
        64,
        true,
        HostTransportClock {
            bar_phase: 0.0,
            bar_phase_increment: 120.0 / (48_000.0 * 240.0),
        },
    );
    assert!(rig.data.sequencer_stage.tracks[0].scheduled_latch.is_some());

    // Now hold a live 3-note chord [D4 (+2), F#4 (+6), A4 (+9)].
    for (ch, tr) in [('a', 2.0), ('s', 6.0), ('d', 9.0)] {
        rig.data.sequencer_stage.record_live_keyboard_note(&KeyboardTrigger {
            track: 0,
            transpose: tr,
            velocity: 0.9,
            note_off: false,
            source: Some(LiveNoteSource::Key(ch)),
            variant: 0,
            generation: 1,
        });
    }
    assert_eq!(rig.data.sequencer_stage.tracks[0].live_held_notes.len(), 3);

    // Build defaults from live held chord and verify ChordTone index 1 picks F#4 (+6),
    // ignoring the pattern's -12 latch!
    let mut defaults = crate::scheduler::default_mod_trigger(&rig.data.scheduler_snapshot, 0)
        .expect("default");
    apply_live_held_notes_to_defaults(
        &rig.data.sequencer_stage.tracks[0].live_held_notes,
        &mut defaults.resolved,
        &mut defaults.chord,
    );
    assert_eq!(defaults.chord.count, 3);
    let (picked, ch) = apply_seq_overrides(
        &rig.data.scheduler_snapshot,
        SeqTriggerEvent {
            track_idx: 0,
            velocity: None,
            duration_steps: None,
            note_semitones: Some((1.0, NoteCombineMode::ChordTone)),
            quantize: SequencerPitchQuantize::Semitone,
            gate_controlled: false,
        },
        defaults.resolved,
        defaults.chord,
    );
    assert_eq!(ch.count, 0);
    assert_eq!(picked.transpose, 6.0);

    // Releasing individual notes removes only those notes from live_held_notes.
    rig.data.sequencer_stage.record_live_keyboard_note(&KeyboardTrigger {
        track: 0,
        transpose: 6.0,
        velocity: 0.0,
        note_off: true,
        source: Some(LiveNoteSource::Key('s')),
        variant: 0,
        generation: 1,
    });
    assert_eq!(rig.data.sequencer_stage.tracks[0].live_held_notes.len(), 2);
}

#[test]
fn reset_mode_honors_play_bar_and_free_for_sequencer_dsp_state() {
    unsafe extern "C" fn counter_process(
        _inputs: *const *const f32,
        outputs: *const *mut f32,
        frame_count: u32,
        state: *mut std::ffi::c_void,
        _ctx: *const eseq_dgen_abi::DGenProcessContextV1,
        _host: *const eseq_dgen_abi::DGenHostServicesV1,
    ) {
        let mem = state as *mut f32;
        let out_mod = *outputs.add(3);
        let mut counter = *mem.add(1);
        for i in 0..frame_count as usize {
            counter += 1.0;
            *out_mod.add(i) = counter;
        }
        *mem.add(1) = counter;
    }

    let mut rig = StageRig::new();
    let manifest = echo_manifest();
    let d_bar = EffectDescriptor::from_lisp_manifest("bar", &manifest.params, 5, 4, None);
    let mut s_bar = SequencerSlotSnapshot::new_dgen("bar".into(), &manifest, d_bar);
    s_bar.reset_mode = SequencerResetMode::Bar;

    let d_free = EffectDescriptor::from_lisp_manifest("free", &manifest.params, 5, 4, None);
    let mut s_free = SequencerSlotSnapshot::new_dgen("free".into(), &manifest, d_free);
    s_free.reset_mode = SequencerResetMode::Free;
    s_free.mode = SequencerChainMode::ModOnly;

    rig.install_slots(vec![
        (s_bar, manifest.clone(), counter_process),
        (s_free, manifest, counter_process),
    ]);

    // Advance one block near end of bar 0.
    run_sequencer_stage(
        &mut rig.data,
        1,
        64,
        true,
        HostTransportClock {
            bar_phase: 0.95,
            bar_phase_increment: 0.0001,
        },
    );
    assert_eq!(rig.data.sequencer_stage.tracks[0].runtimes[0].memory[1], 64.0);
    assert_eq!(rig.data.sequencer_stage.tracks[0].runtimes[1].memory[1], 64.0);

    // Wrap across bar boundary (0.95 -> 0.02): Bar slot resets to 0 then counts 64; Free continues to 128!
    run_sequencer_stage(
        &mut rig.data,
        1,
        64,
        true,
        HostTransportClock {
            bar_phase: 0.02,
            bar_phase_increment: 0.0001,
        },
    );
    assert_eq!(rig.data.sequencer_stage.tracks[0].runtimes[0].memory[1], 64.0);
    assert_eq!(rig.data.sequencer_stage.tracks[0].runtimes[1].memory[1], 128.0);

    // Transport reset resets Bar slot (non-Free), leaves Free slot untouched!
    rig.data
        .sequencer_stage
        .reset_for_transport(&rig.data.scheduler_snapshot);
    assert_eq!(rig.data.sequencer_stage.tracks[0].runtimes[0].memory[1], 0.0);
    assert_eq!(rig.data.sequencer_stage.tracks[0].runtimes[1].memory[1], 128.0);
}
