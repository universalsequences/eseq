    use super::*;
    use crate::audiograph::LiveGraphPtr;
    use crate::macro_engine::{MacroCurve, MacroKind, MacroMapping, MacroParamKey};
    use crate::process::ParamTarget;
    use crate::recorder::MasterRecorder;
    use crate::sequencer::{
        default_empty_effect_chain, PatternSnapshot, ProjectArrangement, SceneEvent,
        SequencerState, TrackOutput, TrackSendSnapshot,
    };
    use crate::app::edit::{try_apply_command, EditOutcome};
    use crate::app::{AppCommand, AudioBuses};
    use std::path::{Path, PathBuf};
    use std::sync::{mpsc, Arc, Mutex};

    fn topology_test_slot(
        instrument_type: InstrumentType,
        engine_id: Option<usize>,
    ) -> RackSlotSnapshot {
        RackSlotSnapshot {
            id: 0,
            instrument_type,
            instrument_run_mode: CustomInstrumentRunMode::Instrument,
            instrument_base_note_offset: 0.0,
            choke_group: None,
            gain: 1.0,
            pan: 0.0,
            mute: false,
            solo: false,
            enabled: true,
            max_polyphony: 4,
            param_plocks: RackSlotParamPlocks::new(),
            instrument_slot: EffectSlotSnapshot::new_default(
                &EffectDescriptor::builtin_sampler(),
                1,
            ),
            effect_slots: RackSlotSnapshot::empty_effect_slots(),
            effect_descriptors: EffectDescriptor::default_full_chain(),
            custom_effect_names: RackSlotSnapshot::empty_effect_names(),
            track_sound_state: TrackSoundState {
                engine_id,
                loaded_preset: None,
                dirty: false,
            },
            sample_id: (instrument_type == InstrumentType::Sampler)
                .then(|| (1, "kick".to_string(), 44_100)),
        }
    }

    fn topology_test_rack() -> RackTrackSnapshot {
        RackTrackSnapshot::new(
            vec![
                topology_test_slot(InstrumentType::Sampler, None),
                topology_test_slot(InstrumentType::Sampler, None),
            ],
            crate::sequencer::default_rack_macros(),
        )
    }

    #[test]
    fn signature_equal_for_identical_snapshots() {
        let first = topology_test_rack();
        let second = first.clone();

        assert_eq!(
            rack_topology_signature(&first),
            rack_topology_signature(&second)
        );
    }

    #[test]
    fn signature_ignores_parameter_fields() {
        let first = topology_test_rack();
        let mut second = first.clone();
        let slot = &mut second.slots[0];
        slot.gain = 0.25;
        slot.pan = -0.5;
        slot.mute = true;
        slot.solo = true;
        slot.max_polyphony = 1;
        slot.sample_id = Some((99, "other-kick".to_string(), 48_000));
        slot.choke_group = Some(2);
        assert!(slot
            .param_plocks
            .set(0, crate::sequencer::RackSlotParam::Gain, 0.75));
        second.macros[0].value = 0.8;

        assert_eq!(
            rack_topology_signature(&first),
            rack_topology_signature(&second)
        );
    }

    #[test]
    fn signature_detects_topology_changes() {
        let base = topology_test_rack();
        let signature = rack_topology_signature(&base);
        let assert_changed = |candidate: &RackTrackSnapshot| {
            assert_ne!(signature, rack_topology_signature(candidate));
        };

        let mut slot_count = base.clone();
        slot_count.slots.pop();
        assert_changed(&slot_count);

        let mut slot_order = RackTrackSnapshot::new(
            vec![
                topology_test_slot(InstrumentType::Sampler, None),
                topology_test_slot(InstrumentType::Custom, Some(7)),
            ],
            crate::sequencer::default_rack_macros(),
        );
        let ordered_signature = rack_topology_signature(&slot_order);
        slot_order.slots.swap(0, 1);
        assert_ne!(ordered_signature, rack_topology_signature(&slot_order));

        let mut instrument_type = base.clone();
        instrument_type.slots[0] = topology_test_slot(InstrumentType::Custom, Some(7));
        assert_changed(&instrument_type);

        let mut engine_id = instrument_type.clone();
        engine_id.slots[0].track_sound_state.engine_id = Some(8);
        assert_ne!(
            rack_topology_signature(&instrument_type),
            rack_topology_signature(&engine_id)
        );

        let mut run_mode = instrument_type.clone();
        run_mode.slots[0].instrument_run_mode = CustomInstrumentRunMode::FreePatch;
        assert_ne!(
            rack_topology_signature(&instrument_type),
            rack_topology_signature(&run_mode)
        );

        let mut fx_node = base.clone();
        fx_node.slots[0].effect_slots[0].node_id = 42;
        assert_changed(&fx_node);

        let mut fx_length = base.clone();
        fx_length.slots[0].effect_slots.pop();
        fx_length.slots[0].effect_descriptors.pop();
        assert_changed(&fx_length);
    }

    unsafe extern "C" fn constant_source_process(
        _inputs: *const *mut f32,
        outputs: *const *mut f32,
        frame_count: std::os::raw::c_int,
        _state: *mut std::os::raw::c_void,
        _buffers: *mut std::os::raw::c_void,
    ) {
        let output = *outputs;
        for frame in 0..frame_count as usize {
            *output.add(frame) = 0.5;
        }
    }

    struct TestLiveGraph {
        ptr: LiveGraphPtr,
        block_size: i32,
        channels: usize,
    }

    struct TestProjectFile(PathBuf);

    impl Drop for TestProjectFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn write_test_wav(path: &Path) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).expect("create test WAV");
        for frame in 0..256 {
            let phase = frame as f32 / 256.0;
            let sample = (phase * std::f32::consts::TAU).sin();
            writer
                .write_sample((sample * i16::MAX as f32) as i16)
                .expect("write test WAV sample");
        }
        writer.finalize().expect("finalize test WAV");
    }

    impl TestLiveGraph {
        fn new(label: &str) -> Self {
            const BLOCK_SIZE: i32 = 64;
            const SAMPLE_RATE: i32 = 44_100;
            const CHANNELS: usize = 2;
            crate::audiograph::initialize_engine_for_test(BLOCK_SIZE, SAMPLE_RATE);
            let label = CString::new(label).expect("test graph label should not contain NUL");
            let ptr = unsafe {
                crate::audiograph::create_live_graph(
                    32,
                    BLOCK_SIZE,
                    label.as_ptr(),
                    CHANNELS as i32,
                )
            };
            assert!(!ptr.is_null(), "test live graph should be created");
            Self {
                ptr: LiveGraphPtr(ptr),
                block_size: BLOCK_SIZE,
                channels: CHANNELS,
            }
        }

        fn add_gain(&self, gain: f32, name: &str) -> i32 {
            add_gain_node_checked(self.ptr.0, gain, name, "test graph gain")
                .expect("test gain node should be queued")
        }

        fn add_constant_source(&self, name: &str) -> i32 {
            let name = CString::new(name).expect("test source name should not contain NUL");
            let node_id = unsafe {
                crate::audiograph::add_node(
                    self.ptr.0,
                    crate::audiograph::NodeVTable {
                        process: Some(constant_source_process),
                        ..crate::audiograph::NodeVTable::default()
                    },
                    0,
                    name.as_ptr(),
                    0,
                    1,
                    std::ptr::null(),
                    0,
                )
            };
            assert!(node_id >= 0, "test source node should be queued");
            node_id
        }

        fn add_voice_modulator(&self, engine_id: usize, voice: usize) -> i32 {
            let name = CString::new(format!("test_modulator_{voice}"))
                .expect("test modulator name should not contain NUL");
            let initial_state =
                crate::instruments::voice_modulator::custom_engine_initial_state(engine_id, voice);
            let node_id = unsafe {
                crate::audiograph::add_node(
                    self.ptr.0,
                    crate::instruments::voice_modulator::voice_modulator_vtable(),
                    crate::instruments::voice_modulator::STATE_SIZE * std::mem::size_of::<f32>(),
                    name.as_ptr(),
                    crate::instruments::voice_modulator::INPUT_COUNT as i32,
                    crate::instruments::voice_modulator::NUM_OUTPUTS as i32,
                    (&initial_state as *const crate::instruments::voice_modulator::VoiceModulatorInitialState)
                        .cast(),
                    std::mem::size_of::<crate::instruments::voice_modulator::VoiceModulatorInitialState>(),
                )
            };
            assert!(node_id >= 0, "test modulator node should be queued");
            node_id
        }

        fn process_block(&self) {
            let mut output = vec![0.0_f32; self.block_size as usize * self.channels];
            unsafe {
                self.ptr
                    .process_next_block(output.as_mut_ptr(), self.block_size);
            }
        }

        fn read_node_state<const N: usize>(&self, node_id: i32) -> Option<[f32; N]> {
            let mut state = [0.0; N];
            let mut state_size = 0;
            let copied = unsafe {
                crate::audiograph::get_node_state_into(
                    self.ptr.0,
                    node_id,
                    state.as_mut_ptr().cast(),
                    std::mem::size_of_val(&state),
                    &mut state_size,
                )
            };
            (copied && state_size == std::mem::size_of_val(&state)).then_some(state)
        }

        fn read_panner_state(
            &self,
            node_id: i32,
        ) -> Option<[f32; crate::effects::stereo_panner::STEREO_PANNER_STATE_SIZE]> {
            self.read_node_state(node_id)
        }
    }

    impl Drop for TestLiveGraph {
        fn drop(&mut self) {
            unsafe { crate::audiograph::destroy_live_graph(self.ptr.0) };
        }
    }

    /// User report 2026-09-02: "retrig ON does nothing". Drive the real path —
    /// a note-on block event into a gatepitch node feeding a voice modulator —
    /// and check the LFO phase restarts at the note.
    #[test]
    fn voice_modulator_retriggers_from_gatepitch_note_on_block_events() {
        use crate::instruments::voice_modulator as vm;
        let graph = TestLiveGraph::new("lfo-retrigger-test");
        let gp_name = CString::new("retrig_gatepitch").unwrap();
        let gp_id = unsafe {
            crate::audiograph::add_node(
                graph.ptr.0,
                crate::effects::gatepitch::gatepitch_vtable(),
                crate::effects::gatepitch::GATEPITCH_STATE_SIZE * std::mem::size_of::<f32>(),
                gp_name.as_ptr(),
                0,
                crate::effects::gatepitch::OUTPUT_COUNT as i32,
                std::ptr::null(),
                0,
            )
        };
        assert!(gp_id >= 0);
        let mod_name = CString::new("retrig_modulator").unwrap();
        let mod_id = unsafe {
            crate::audiograph::add_node(
                graph.ptr.0,
                vm::voice_modulator_vtable(),
                vm::STATE_SIZE * std::mem::size_of::<f32>(),
                mod_name.as_ptr(),
                vm::INPUT_COUNT as i32,
                vm::NUM_OUTPUTS as i32,
                std::ptr::null(),
                0,
            )
        };
        assert!(mod_id >= 0);
        for port in 0..4 {
            unsafe { crate::audiograph::graph_connect(graph.ptr.0, gp_id, port, mod_id, port) };
        }
        unsafe {
            crate::audiograph::params_push_wrapper(
                graph.ptr.0,
                crate::audiograph::ParamMsg {
                    idx: vm::slot_param_idx(0, vm::PARAM_LFO_RETRIGGER) as u64,
                    logical_id: mod_id as u64,
                    fvalue: 1.0,
                },
            );
        }
        graph.process_block();
        assert!(
            unsafe { crate::audiograph::add_node_to_watchlist(graph.ptr.0, mod_id) },
            "modulator should join the watchlist"
        );
        let lfo_phase = |graph: &TestLiveGraph| {
            let state = graph
                .read_node_state::<{ vm::STATE_SIZE }>(mod_id)
                .expect("modulator state");
            state[0] // slot 0, IDX_LFO_PHASE
        };
        for _ in 0..40 {
            graph.process_block();
        }
        let before = lfo_phase(&graph);
        assert!(before > 0.2, "LFO should have advanced freely, got {before}");
        let ok = unsafe {
            crate::audiograph::push_block_event(
                graph.ptr.0,
                crate::audiograph::GraphBlockEvent {
                    logical_id: gp_id as u64,
                    frame_offset: 8,
                    sequence: 0,
                    kind: crate::audiograph::GBE_NOTE_ON,
                    aux_count: 2,
                    aux: {
                        let mut aux = [0.0; crate::audiograph::GBE_AUX_CAP];
                        aux[0] = 440.0;
                        aux[1] = 1.0;
                        aux
                    },
                },
            )
        };
        assert!(ok, "note-on block event should queue");
        // Watchlist snapshots are throttled, so run a few blocks past the note
        // before reading: 5 Hz at 44.1 kHz advances ~0.0073 per block, so a
        // restarted phase is well under 0.1 while a free-running one is ~0.35.
        for _ in 0..8 {
            graph.process_block();
        }
        let after = lfo_phase(&graph);
        assert!(
            after < 0.1,
            "phase should restart at the note-on, got {after} (was {before})"
        );
    }

    #[test]
    fn watchlist_throttle_starts_each_live_graph_with_a_snapshot() {
        let first = TestLiveGraph::new("first-watchlist-throttle-test");
        let second = TestLiveGraph::new("second-watchlist-throttle-test");
        let first_node = first.add_gain(0.25, "first_watched_gain");
        let second_node = second.add_gain(0.75, "second_watched_gain");

        assert!(unsafe {
            crate::audiograph::add_node_to_watchlist(first.ptr.0, first_node)
        });
        assert!(unsafe {
            crate::audiograph::add_node_to_watchlist(second.ptr.0, second_node)
        });
        first.process_block();
        second.process_block();

        for (graph, node_id, expected) in [
            (&first, first_node, 0.25_f32),
            (&second, second_node, 0.75_f32),
        ] {
            let mut state = [0.0_f32; 1];
            let mut state_size = 0;
            assert!(unsafe {
                crate::audiograph::get_node_state_into(
                    graph.ptr.0,
                    node_id,
                    state.as_mut_ptr().cast(),
                    std::mem::size_of_val(&state),
                    &mut state_size,
                )
            });
            assert_eq!(state_size, std::mem::size_of_val(&state));
            assert_eq!(state[0], expected);
        }
    }

    // Accumulate transient event outputs so the watchlist's snapshot cadence
    // cannot hide a one-sample pulse. Continuous inputs retain their last value.
    unsafe extern "C" fn host_input_observer_process(
        inputs: *const *mut f32,
        _outputs: *const *mut f32,
        frame_count: std::os::raw::c_int,
        state: *mut std::os::raw::c_void,
        _buffers: *mut std::os::raw::c_void,
    ) {
        let state = std::slice::from_raw_parts_mut(state.cast::<f32>(), 9);
        for frame in 0..frame_count as usize {
            for channel in 0..9 {
                let value = *(*inputs.add(channel)).add(frame);
                if (1..=3).contains(&channel) {
                    state[channel] += value;
                } else {
                    state[channel] = value;
                }
            }
        }
    }

    #[test]
    fn named_host_inputs_deliver_pressure_and_legato_through_live_graph() {
        use crate::effects::gatepitch as gp;
        let graph = TestLiveGraph::new("host-expression-routing");
        let name = CString::new("expression_gatepitch").unwrap();
        let gp_id = unsafe {
            crate::audiograph::add_node(
                graph.ptr.0, gp::gatepitch_vtable(),
                gp::GATEPITCH_STATE_SIZE * std::mem::size_of::<f32>(),
                name.as_ptr(), 0, gp::OUTPUT_COUNT as i32, std::ptr::null(), 0,
            )
        };
        let name = CString::new("expression_observer").unwrap();
        let observer_id = unsafe {
            crate::audiograph::add_node(
                graph.ptr.0,
                crate::audiograph::NodeVTable {
                    process: Some(host_input_observer_process),
                    ..crate::audiograph::NodeVTable::default()
                },
                9 * std::mem::size_of::<f32>(), name.as_ptr(), 9, 0,
                std::ptr::null(), 0,
            )
        };
        assert!(gp_id >= 0 && observer_id >= 0);
        let mut manifest = test_instrument_manifest();
        // Deliberately reorder the ports: the manifest names, not ordinals,
        // must select the GatePitch outputs (pressure state and output differ).
        manifest.inputs = ["pressure", "legato", "note-on", "trigger", "gate", "pitch", "velocity", "pitch-bend", "mod-wheel"]
            .into_iter().enumerate()
            .map(|(channel, name)| lisp_host::DGenInput { channel, name: name.into() })
            .collect();
        manifest.n_inputs = manifest.inputs.len();
        for route in custom_host_input_routes(&manifest, "expression test").unwrap() {
            let CustomHostInputSource::GatePitch(port) = route.source else {
                panic!("unexpected modulator route");
            };
            unsafe {
                crate::audiograph::graph_connect(graph.ptr.0, gp_id, port, observer_id, route.input_channel);
            }
        }
        graph.process_block();
        assert!(unsafe { crate::audiograph::add_node_to_watchlist(graph.ptr.0, observer_id) });
        for (frame_offset, kind, values) in [
            (8, crate::audiograph::GBE_NOTE_ON, vec![440.0, 0.5, 0.0, 0.25]),
            (24, crate::audiograph::GBE_NOTE_ON, vec![660.0, 0.8, 1.0, 0.25]),
            (40, crate::audiograph::GBE_EXPRESSION, vec![0.75, -0.4, 0.6]),
        ] {
            let mut aux = [0.0; crate::audiograph::GBE_AUX_CAP];
            aux[..values.len()].copy_from_slice(&values);
            assert!(unsafe {
                crate::audiograph::push_block_event(graph.ptr.0, crate::audiograph::GraphBlockEvent {
                    logical_id: gp_id as u64, frame_offset, sequence: frame_offset as u32,
                    kind, aux_count: values.len() as _, aux,
                })
            });
        }
        for _ in 0..8 { graph.process_block(); }
        let observed = graph.read_node_state::<9>(observer_id).expect("expression observer snapshot");
        assert_eq!(observed, [0.75, 1.0, 2.0, 1.0, 1.0, 660.0, 0.8, -0.4, 0.6]);
    }

    struct RouteTargets {
        voice_sum_id: i32,
        voice_sum_r_id: i32,
        track_mod_out_ids: [i32; crate::sequencer::MAX_TRACK_MOD_OUTPUTS],
        track_mod_in_clip_ids: [i32; EXT_MOD_INPUT_COUNT],
    }

    fn test_app(graph: &TestLiveGraph) -> App {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        let (keyboard_tx, _keyboard_rx) = mpsc::channel();
        App::new(
            state,
            graph.ptr,
            44_100,
            AudioBuses {
                bus_l_id: 0,
                bus_r_id: 0,
                default_bus_nodes: Vec::new(),
                bus_effect_runtime: Arc::new(Mutex::new(Arc::new(Vec::new()))),
                reverb_bus_id: 0,
                reverb_node_id: 0,
            },
            Arc::new(MasterRecorder::new(44_100, 2)),
            keyboard_tx,
        )
    }

    fn test_app_with_track_count(graph: &TestLiveGraph, track_count: usize) -> App {
        test_app_from_state(graph, Arc::new(SequencerState::new(
            track_count,
            (0..track_count)
                .map(|_| default_empty_effect_chain())
                .collect(),
        )))
    }

    fn test_app_from_state(graph: &TestLiveGraph, state: Arc<SequencerState>) -> App {
        let (keyboard_tx, _keyboard_rx) = mpsc::channel();
        App::new(
            state,
            graph.ptr,
            44_100,
            AudioBuses {
                bus_l_id: 0,
                bus_r_id: 0,
                default_bus_nodes: Vec::new(),
                bus_effect_runtime: Arc::new(Mutex::new(Arc::new(Vec::new()))),
                reverb_bus_id: 0,
                reverb_node_id: 0,
            },
            Arc::new(MasterRecorder::new(44_100, 2)),
            keyboard_tx,
        )
    }

    #[test]
    fn an_unresolved_sample_path_keeps_slice_edits_instead_of_wiping_them() {
        let graph = TestLiveGraph::new("unresolved-sample-path-keeps-slice-edits");
        let mut app = test_app(&graph);
        app.sampler_paths = vec![None];
        let authored = crate::analysis::sample_path_hash("/samples/kick.wav")
            .expect("path hash for an ordinary sample");
        let edits = crate::analysis::SamplerSliceEdits {
            sample_hash: authored.clone(),
            user_added: vec![4410],
            ..Default::default()
        };
        *app.state.pattern.instrument_slots[0]
            .sampler_slice_edits
            .write()
            .unwrap() = Some(edits.clone());

        // Neither registry knows this buffer yet — the ordinary situation part
        // way through a load. Unknown is not "a different sample": this wipe
        // bypasses undo and is persisted by the next save, so guessing here
        // destroys the markers with no way back.
        app.sync_sampler_path_from_sample(0, 4_242, "not-registered-yet");
        assert_eq!(
            *app.state.pattern.instrument_slots[0]
                .sampler_slice_edits
                .read()
                .unwrap(),
            Some(edits.clone()),
            "an unresolved path must not discard the edits"
        );

        // Resolving to the sample they were authored against also keeps them.
        app.register_loaded_sample_path("kick", 4_242, PathBuf::from("/samples/kick.wav"));
        app.sync_sampler_path_from_sample(0, 4_242, "kick");
        assert_eq!(
            *app.state.pattern.instrument_slots[0]
                .sampler_slice_edits
                .read()
                .unwrap(),
            Some(edits),
        );

        // A positive mismatch still discards, which is the rule this guards.
        app.register_loaded_sample_path("snare", 4_243, PathBuf::from("/samples/snare.wav"));
        app.sync_sampler_path_from_sample(0, 4_243, "snare");
        assert!(
            app.state.pattern.instrument_slots[0]
                .sampler_slice_edits
                .read()
                .unwrap()
                .is_none(),
            "loading a different sample still discards the edits"
        );
    }

    #[test]
    fn amp_output_channel_is_never_routed_as_audio() {
        // eseq-jx37: the `@amp` flag is voice bookkeeping, not signal.
        let mut manifest = test_instrument_manifest();
        manifest.n_outputs = 3;
        manifest.amp_output_channel = Some(2);
        assert_eq!(manifest.audio_output_channels(), vec![0, 1]);
    }

    #[test]
    fn amp_and_probe_output_channels_are_never_routed_as_audio() {
        // eseq-d1xr.2: probe taps are display signal, like the `@amp` flag.
        // Probe 3 is absent from `outputs[]`; the buffers still cover it.
        let manifest = crate::lisp_host::parse_manifest(
            r#"{"processAbi": "dgen-host-abi-v1",
                "outputs": [{"channel": 0, "name": "audio"},
                            {"channel": 1, "name": "amp"},
                            {"channel": 2, "name": "probe"}],
                "ampOutput": {"channel": 1, "name": "amp"},
                "probes": [
                  {"id": "cut", "occurrence": 0, "channel": 2, "view": "scope", "name": null},
                  {"id": "cut", "occurrence": 1, "channel": 3, "view": "number", "name": null}
                ]}"#,
        )
        .expect("manifest parses");
        assert_eq!(manifest.n_outputs, 4);
        assert_eq!(manifest.non_audio_output_channels(), vec![1, 2, 3]);
        assert_eq!(manifest.audio_output_channels(), vec![0]);
    }

    /// eseq-d1xr.4: a project load drops every track effect node through
    /// `clear_all_tracks`. Effect probe tokens (256 at most) and instrument
    /// probe sets live in process-global registries, so that bulk path must
    /// release them like the per-node teardown does, or repeated loads leak
    /// every token.
    #[test]
    fn clear_all_tracks_releases_effect_and_instrument_probes() {
        let manifest = crate::lisp_host::parse_manifest(
            r#"{"processAbi": "dgen-host-abi-v1",
                "outputs": [{"channel": 0}, {"channel": 1}],
                "probes": [{"id": "cut", "occurrence": 0, "channel": 2, "view": "number"}]}"#,
        )
        .expect("manifest parses");
        let graph = TestLiveGraph::new("clear-all-tracks-probes");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add track");

        let effect_node = graph.add_gain(1.0, "probe_effect_stand_in");
        let token = crate::lisp_host::register_effect_probes(&manifest, 0x1234).expect("token");
        crate::lisp_host::bind_effect_probe_node(token, effect_node);
        app.state.pattern.effect_chains[0][crate::effects::BUILTIN_SLOT_COUNT]
            .node_id
            .store(effect_node as u32, Ordering::Relaxed);
        let effect = crate::lisp_host::ProbeInstance::Effect { node_id: effect_node };
        assert_eq!(crate::lisp_host::probe_infos(effect).len(), 1);

        let engine_id = 3;
        crate::lisp_host::publish_dgen_instrument_probes(engine_id, &manifest, 0x1234);
        if app.graph.engine_node_ids.len() <= engine_id {
            app.graph.engine_node_ids.resize_with(engine_id + 1, || None);
        }
        app.graph.engine_node_ids[engine_id] = Some(crate::app::EngineNodeIds {
            synth_ids: Vec::new(),
            synth_inputs: 0,
            synth_outputs: 0,
            audio_output_channels: Vec::new(),
            mod_output_channels: Vec::new(),
            mod_output_names: Vec::new(),
            ext_input_names: Default::default(),
            gatepitch_ids: Vec::new(),
            modulator_ids: Vec::new(),
            route_gain_ids: Vec::new(),
            ext_route_gain_ids: Vec::new(),
        });
        let instrument = crate::lisp_host::ProbeInstance::Instrument { engine_id };
        assert_eq!(crate::lisp_host::probe_infos(instrument).len(), 1);

        app.graph_controller().clear_all_tracks();

        assert!(
            crate::lisp_host::probe_infos(effect).is_empty(),
            "the effect's probe token is released"
        );
        assert!(
            crate::lisp_host::probe_infos(instrument).is_empty(),
            "the engine's probe set is cleared"
        );
        // Every token is free again: a full table can be registered.
        let tokens = (0..crate::lisp_host::MAX_EFFECT_PROBE_INSTANCES)
            .map(|_| crate::lisp_host::register_effect_probes(&manifest, 0x1234))
            .collect::<Option<Vec<_>>>()
            .expect("all tokens available after the reset");
        for token in tokens {
            crate::lisp_host::release_effect_probe_token(token);
        }
    }

    fn test_instrument_manifest() -> DGenManifest {
        DGenManifest {
            effect_latency_samples: None, tail_sleep: None,
            dylib_path: PathBuf::new(),
            asset_base: None,
            version: 1,
            process_abi: String::new(),
            total_memory_slots: 1,
            params: Vec::new(),
            groups: Vec::new(),
            envelopes: Vec::new(),
            inputs: ["gate", "pitch", "velocity", "trigger"]
                .into_iter()
                .enumerate()
                .map(|(channel, name)| lisp_host::DGenInput {
                    channel,
                    name: name.to_string(),
                })
                .collect(),
            modulators: Vec::new(),
            mod_outputs: Vec::new(),
            amp_output_channel: None,
            probes: Vec::new(),
            mod_destinations: Vec::new(),
            n_inputs: 4,
            n_outputs: 1,
            tensors: Vec::new(),
            tensor_init_data: Vec::new(),
            voice_cell_id: None,
            binding_shapes: Default::default(),
        }
    }

    fn install_custom_track_swap_fixture(
        app: &mut App,
        graph: &TestLiveGraph,
        track_count: usize,
        manifest: &DGenManifest,
        lib: &LoadedDGenLib,
    ) {
        {
            let _batch = GraphEditBatchGuard::new(graph.ptr.0);
            app.graph_controller()
                .ensure_custom_engine_runtime(0, "old", manifest, lib)
                .expect("old engine should materialize");
        }
        let (synth_ids, gatepitch_ids, node_id, modulator_node_id) = {
            let engine = app.graph.engine_node_ids[0]
                .as_ref()
                .expect("old engine should exist");
            (
                engine.synth_ids.clone(),
                engine.gatepitch_ids.clone(),
                first_graph_node_identity(&engine.synth_ids),
                first_graph_node_identity(&engine.modulator_ids),
            )
        };
        let descriptor = lisp_host::instrument_descriptor_from_manifest("old", manifest);

        for track in 0..track_count {
            let nodes = TrackNodeIds {
                sampler_ids: Vec::new(),
                pdc_id: 0,
                sampler_gatepitch_ids: Vec::new(),
                sampler_modulator_ids: Vec::new(),
                voice_sum_id: graph.add_gain(1.0, &format!("track_{track}_voice_sum")),
                voice_sum_r_id: graph.add_gain(1.0, &format!("track_{track}_voice_sum_r")),
                pan_id: graph.add_gain(1.0, &format!("track_{track}_pan")),
                filter_id: graph.add_gain(1.0, &format!("track_{track}_filter")),
                delay_id: graph.add_gain(1.0, &format!("track_{track}_delay")),
                send_id: graph.add_gain(1.0, &format!("track_{track}_send")),
                mod_out_ids: std::array::from_fn(|output| {
                    graph.add_gain(1.0, &format!("track_{track}_mod_out_{output}"))
                }),
                mod_in_clip_ids: std::array::from_fn(|input| {
                    graph.add_gain(1.0, &format!("track_{track}_mod_in_{input}"))
                }),
                mod_env_id: graph.add_gain(1.0, &format!("track_{track}_mod_env")),
                bus_send_ids: Vec::new(),
                rack_slots: Vec::new(),
                rack_signature: None,
                applied_output: None,
                audio_player: None,
            };
            {
                let _batch = GraphEditBatchGuard::new(graph.ptr.0);
                app.graph_controller()
                    .connect_engine_to_track(
                        0,
                        track,
                        track,
                        &format!("Track {}", track + 1),
                        nodes.voice_sum_id,
                        nodes.voice_sum_r_id,
                        nodes.mod_out_ids,
                        nodes.mod_in_clip_ids,
                    )
                    .expect("old engine route should connect");
            }
            app.tracks.push(format!("Track {}", track + 1));
            app.track_name_user_authored.push(false);
            app.track_registry
                .allocate()
                .expect("allocate fixture track id");
            app.graph.track_node_ids.push(nodes);
            app.graph.track_buffer_ids.push(-1);
            app.graph.track_sample_rates.push(44_100);
            app.graph.track_voice_lids.push(Vec::new());
            app.graph
                .track_instrument_types
                .push(InstrumentType::Custom);
            app.graph
                .track_instrument_run_modes
                .push(CustomInstrumentRunMode::Instrument);
            app.graph.track_engine_ids.push(Some(0));
            app.graph.track_synth_node_ids.push(synth_ids.clone());
            app.graph
                .track_gatepitch_node_ids
                .push(gatepitch_ids.clone());
            app.graph
                .effect_descriptors
                .push(EffectDescriptor::default_full_chain());
            app.graph.instrument_descriptors.push(descriptor.clone());
            app.graph.record_armed.push(false);
            app.state
                .reset_instrument_slot_all_patterns(
                    track,
                    &descriptor,
                    node_id,
                    modulator_node_id,
                    0,
                    CustomInstrumentRunMode::Instrument,
                )
                .expect("initial instrument state should reset");
        }
        app.sync_scratch_runtime_descriptors();
    }

    fn assert_test_slot_snapshot_eq(actual: &EffectSlotSnapshot, expected: &EffectSlotSnapshot) {
        assert_eq!(actual.node_id, expected.node_id);
        assert_eq!(actual.modulator_node_id, expected.modulator_node_id);
        assert_eq!(actual.num_params, expected.num_params);
        assert_eq!(actual.defaults, expected.defaults);
        assert_eq!(actual.plocks, expected.plocks);
        assert_eq!(actual.plock_param_ids, expected.plock_param_ids);
        assert_eq!(actual.key_locks, expected.key_locks);
        assert_eq!(actual.key_lock_param_ids, expected.key_lock_param_ids);
        assert_eq!(actual.param_node_indices, expected.param_node_indices);
        assert_eq!(actual.param_node_spans, expected.param_node_spans);
        assert_eq!(actual.tensor_params.len(), expected.tensor_params.len());
    }

    fn install_test_engine(app: &mut App, graph: &TestLiveGraph) -> RouteTargets {
        let synth_ids = (0..MAX_VOICES)
            .map(|voice| graph.add_gain(1.0, &format!("test_synth_{voice}")))
            .collect();
        let modulator_ids = (0..MAX_VOICES)
            .map(|voice| graph.add_voice_modulator(0, voice))
            .collect();
        app.graph.engine_node_ids = vec![Some(EngineNodeIds {
            synth_ids,
            synth_inputs: 0,
            synth_outputs: 1,
            audio_output_channels: vec![0],
            mod_output_channels: vec![0],
            mod_output_names: Vec::new(),
            ext_input_names: Default::default(),
            gatepitch_ids: Vec::new(),
            modulator_ids,
            route_gain_ids: (0..crate::sequencer::MAX_SAMPLER_POOLS)
                .map(|_| Vec::new())
                .collect(),
            ext_route_gain_ids: (0..crate::sequencer::MAX_SAMPLER_POOLS)
                .map(|_| Vec::new())
                .collect(),
        })];
        RouteTargets {
            voice_sum_id: graph.add_gain(1.0, "test_voice_sum"),
            voice_sum_r_id: graph.add_gain(1.0, "test_voice_sum_r"),
            track_mod_out_ids: std::array::from_fn(|output| graph.add_gain(1.0, &format!("test_track_mod_out_{output}"))),
            track_mod_in_clip_ids: std::array::from_fn(|input| {
                graph.add_gain(1.0, &format!("test_track_mod_in_{input}"))
            }),
        }
    }

    fn connect_test_engine(app: &mut App, targets: &RouteTargets) -> Result<(), String> {
        app.graph_controller().connect_engine_to_track(
            0,
            0,
            0,
            "Test Track",
            targets.voice_sum_id,
            targets.voice_sum_r_id,
            targets.track_mod_out_ids,
            targets.track_mod_in_clip_ids,
        )
    }

    #[test]
    fn graph_edit_batch_reports_audio_thread_application() {
        let graph = TestLiveGraph::new("graph-edit-application-watermark-test");

        unsafe { crate::audiograph::begin_graph_edit_batch(graph.ptr.0) };
        let serial = unsafe { crate::audiograph::graph_edit_current_batch_serial(graph.ptr.0) };
        assert!(serial > 0, "an open batch should expose its serial");
        graph.add_gain(1.0, "watermark_probe");
        unsafe { crate::audiograph::end_graph_edit_batch(graph.ptr.0) };

        assert!(
            unsafe { crate::audiograph::graph_edit_applied_batch_serial(graph.ptr.0) } < serial,
            "producer commit must not be mistaken for audio-thread application"
        );
        graph.process_block();
        assert!(
            unsafe { crate::audiograph::graph_edit_applied_batch_serial(graph.ptr.0) } >= serial,
            "processing the next block should acknowledge the committed batch"
        );
    }

    #[test]
    fn track_mixer_controls_and_meter_watchlist_use_the_post_fx_fader() {
        let graph = TestLiveGraph::new("post-fx-track-fader-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add first sampler track");
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add soloed sampler track");

        let nodes = app.graph.track_node_ids[0].clone();
        assert!(unsafe {
            crate::audiograph::add_node_to_watchlist(graph.ptr.0, nodes.pan_id)
        });
        let params = &app.state.pattern.track_params[0];
        params.set_volume(0.25);
        params.set_pan(0.4);
        params.set_mute(true);
        app.state.pattern.track_params[1].set_solo(true);
        app.push_track_volume(0);
        app.push_track_pan(0);
        app.push_track_mute(0);
        app.push_track_solo_mutes();
        graph.process_block();

        let fader = graph
            .read_panner_state(nodes.delay_id)
            .expect("the post-FX fader should be watched for mixer metering");
        assert_eq!(
            fader[crate::effects::stereo_panner::STEREO_PANNER_PARAM_VOLUME as usize],
            crate::mixer_volume::fader_to_gain(0.25),
        );
        assert_eq!(
            fader[crate::effects::stereo_panner::STEREO_PANNER_PARAM_MUTE as usize],
            1.0,
        );
        assert_eq!(
            fader[crate::effects::stereo_panner::STEREO_PANNER_PARAM_MUTED_BY_SOLO as usize],
            1.0,
        );

        let pan = graph
            .read_panner_state(nodes.pan_id)
            .expect("explicitly watched pan state");
        assert_eq!(
            pan[crate::effects::stereo_panner::STEREO_PANNER_PARAM_VOLUME as usize],
            1.0,
            "track volume must not drive the pre-FX pan node",
        );
        assert_eq!(
            pan[crate::effects::stereo_panner::STEREO_PANNER_PARAM_PAN as usize],
            0.4,
        );
        assert_eq!(
            pan[crate::effects::stereo_panner::STEREO_PANNER_PARAM_MUTE as usize],
            0.0,
            "mute must remain post-FX so it also silences post-fader sends",
        );
        assert_eq!(
            pan[crate::effects::stereo_panner::STEREO_PANNER_PARAM_MUTED_BY_SOLO as usize],
            0.0,
        );
    }

    /// Automation of the fader, pan and a send reaches their nodes, stays
    /// through a launch or an edit of the track's own values, and gives them
    /// back at its end.
    #[test]
    fn automation_drives_the_mixer_and_gives_it_back() {
        use crate::effects::stereo_panner::{STEREO_PANNER_PARAM_PAN, STEREO_PANNER_PARAM_VOLUME};
        use crate::process::ParamTarget;
        use crate::sequencer::ScenePushPoint;
        let graph = TestLiveGraph::new("mixer-automation-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller().add_blank_sampler_track().expect("add sampler track");
        let bus = app.add_bus_channel("Echo");
        let nodes = app.graph.track_node_ids[0].clone();
        assert!(unsafe { crate::audiograph::add_node_to_watchlist(graph.ptr.0, nodes.pan_id) });
        let params = |app: &App| app.state.pattern.track_params[0].get_volume();
        app.state.pattern.track_params[0].set_volume(0.5);
        app.state.pattern.track_params[0].set_pan(-0.5);
        for (target, value) in [
            (ParamTarget::TrackVolume, 0.25),
            (ParamTarget::TrackPan, 0.75),
            (ParamTarget::BusSend { bus: bus.0 }, 0.8),
        ] {
            let points = vec![ScenePushPoint { beat: 0.0, value }];
            app.automation_write(0, &target, (4.0, 8.0), points).unwrap();
        }
        let missing = ParamTarget::BusSend { bus: 9_999 };
        assert!(app.automation_write(0, &missing, (0.0, 1.0), Vec::new()).is_err());

        let heard = |app: &App| {
            // The send's new edge is wired in over the first few.
            for _ in 0..20 {
                graph.process_block();
            }
            let fader = graph.read_panner_state(nodes.delay_id).expect("fader");
            let pan = graph.read_panner_state(nodes.pan_id).expect("pan");
            (
                fader[STEREO_PANNER_PARAM_VOLUME as usize],
                pan[STEREO_PANNER_PARAM_PAN as usize],
                app.state.pattern.track_params[0].heard_pan(),
            )
        };
        let gain = crate::mixer_volume::fader_to_gain;
        app.push_track_volume(0);
        app.push_track_pan(0);
        assert_eq!(heard(&app), (gain(0.5), -0.5, -0.5));
        app.drive_arrangement_automation(Some(5.0));
        assert_eq!(heard(&app), (gain(0.25), 0.75, 0.75));
        assert_eq!(params(&app), 0.5, "the track's own fader is untouched");
        let send = crate::macro_engine::MacroParamKey::for_bus_send(0, bus);
        assert_eq!(app.macro_engine.effective_value(&send, 0.0), 0.8);
        let edges = app.graph.track_node_ids[0].bus_send_ids.len();
        assert_eq!(edges, 1, "a send with no level of its own has an edge to automate");

        // What a launch pushes.
        app.state.pattern.track_params[0].set_volume(0.9);
        app.state.pattern.track_params[0].set_pan(0.1);
        app.push_track_volume(0);
        app.push_track_pan(0);
        assert_eq!(heard(&app), (gain(0.25), 0.75, 0.75));
        app.drive_arrangement_automation(Some(8.0));
        assert_eq!(heard(&app), (gain(0.9), 0.1, 0.1));
        assert_eq!(app.graph.track_node_ids[0].bus_send_ids.len(), edges, "no rewiring while it plays");
        app.drive_arrangement_automation(None);
    }

    #[test]
    fn track_fader_scales_bus_sends_and_the_bus_meter() {
        let graph = TestLiveGraph::new("post-fader-send-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add sampler track");
        app.graph_controller()
            .ensure_bus_graph_node(BusId::DEFAULT_A, "Bus A");

        let nodes = app.graph.track_node_ids[0].clone();
        let source_l = graph.add_constant_source("post_fader_send_source_l");
        let source_r = graph.add_constant_source("post_fader_send_source_r");
        unsafe {
            crate::audiograph::graph_connect(graph.ptr.0, source_l, 0, nodes.voice_sum_id, 0);
            crate::audiograph::graph_connect(graph.ptr.0, source_r, 0, nodes.voice_sum_r_id, 0);
        }
        app.state.pattern.track_params[0].set_output(TrackOutput::None);
        app.graph_controller().apply_track_output_routing(0);
        app.state.pattern.track_params[0].set_sends(vec![TrackSendSnapshot {
            destination: BusId::DEFAULT_A,
            amount: 1.0,
        }]);
        app.graph_controller().apply_track_bus_sends(0);
        for _ in 0..4 {
            graph.process_block();
        }

        let bus_meter_id = app
            .graph
            .bus_node_ids
            .iter()
            .find(|nodes| nodes.id == BusId::DEFAULT_A)
            .expect("Bus A graph nodes")
            .meter_id;
        let meter_at_unity = graph
            .read_node_state::<{ crate::effects::peak_meter::PEAK_METER_STATE_SIZE }>(bus_meter_id)
            .expect("watched bus meter");
        assert!(
            meter_at_unity[crate::effects::peak_meter::STATE_PEAK_L] > 0.1,
            "the post-fader send should reach the bus at unity; meter={meter_at_unity:?}"
        );

        app.state.pattern.track_params[0].set_volume(0.0);
        app.push_track_volume(0);
        for _ in 0..120 {
            graph.process_block();
        }
        let meter_at_silence = graph
            .read_node_state::<{ crate::effects::peak_meter::PEAK_METER_STATE_SIZE }>(bus_meter_id)
            .expect("watched bus meter after lowering the fader");
        assert!(
            meter_at_silence[crate::effects::peak_meter::STATE_PEAK_L] < 0.001,
            "a -inf track fader must silence its bus sends; meter={meter_at_silence:?}"
        );
    }

    /// Track output is scene-locked: scene 1 routes the track to Bus A while
    /// scene 0 sends it to the mix. Launching a scene must rewire the audio
    /// graph, not just repaint the live `TrackParams` the UI reads.
    #[test]
    fn scene_launch_rewires_the_scene_locked_track_output() {
        use crate::quantized_launch::PatternLaunchTarget;

        let graph = TestLiveGraph::new("scene-locked-track-output-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.state.replace_pattern_repository(
            vec![
                PatternSnapshot::new_default(0, &[]),
                PatternSnapshot::new_default(0, &[]),
            ],
            0,
        );
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add sampler track");
        app.graph_controller()
            .ensure_bus_graph_node(BusId::DEFAULT_A, "Bus A");

        let nodes = app.graph.track_node_ids[0].clone();
        let source_l = graph.add_constant_source("scene_output_source_l");
        let source_r = graph.add_constant_source("scene_output_source_r");
        unsafe {
            crate::audiograph::graph_connect(graph.ptr.0, source_l, 0, nodes.voice_sum_id, 0);
            crate::audiograph::graph_connect(graph.ptr.0, source_r, 0, nodes.voice_sum_r_id, 0);
        }
        let bus_meter_id = app
            .graph
            .bus_node_ids
            .iter()
            .find(|nodes| nodes.id == BusId::DEFAULT_A)
            .expect("Bus A graph nodes")
            .meter_id;
        let bus_peak = |graph: &TestLiveGraph| {
            graph
                .read_node_state::<{ crate::effects::peak_meter::PEAK_METER_STATE_SIZE }>(
                    bus_meter_id,
                )
                .expect("watched bus meter")[crate::effects::peak_meter::STATE_PEAK_L]
        };
        let settle = |graph: &TestLiveGraph| {
            for _ in 0..120 {
                graph.process_block();
            }
        };

        // Author scene 1 as "track 1 -> Bus A", the way the mixer does it:
        // edit the live pattern while the scene is current.
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 1 })
            .expect("launch scene 1");
        app.state.pattern.track_params[0].set_output(TrackOutput::Bus(BusId::DEFAULT_A));
        app.graph_controller().apply_track_output_routing(0);
        settle(&graph);
        assert!(
            bus_peak(&graph) > 0.1,
            "scene 1 routes the track to Bus A; meter={}",
            bus_peak(&graph)
        );

        // Scene 0 still routes to the mix: launching it must take the track
        // off Bus A even though nothing in the graph was edited directly.
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 })
            .expect("launch scene 0");
        assert_eq!(
            app.state.pattern.track_params[0].output(),
            TrackOutput::Mix,
            "scene 0 carries the mix route in its live params",
        );
        settle(&graph);
        assert!(
            bus_peak(&graph) < 0.001,
            "launching the mix-routed scene must disconnect Bus A; meter={}",
            bus_peak(&graph)
        );

        // And back: the scene-locked Bus A route returns with scene 1.
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 1 })
            .expect("relaunch scene 1");
        settle(&graph);
        assert!(
            bus_peak(&graph) > 0.1,
            "relaunching scene 1 must re-route the track to Bus A; meter={}",
            bus_peak(&graph)
        );
    }

    fn assert_imported_kit_clips_use_the_destination_bus(audition: bool) {
        use crate::quantized_launch::PatternLaunchTarget;

        let graph = TestLiveGraph::new("kit-clip-output-routing-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (source_group, source_bus) = app
            .create_drum_rack_recorded(Some("Source rack".to_string()))
            .expect("source rack");
        let source_track = app.graph_controller().add_track(sample).expect("source sample");
        app.assign_rack_pad_track_recorded(source_group, 36, source_track).expect("source pad");
        app.state.with_scenes_mut(|scenes| {
            scenes.new_scene();
        });
        for scene in 0..2 {
            app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene }).expect("source scene");
            app.state.toggle_step_and_clear_plocks(source_track, scene);
        }
        let (kit, warnings) = app.capture_rack_as_kit(
            source_group, "Routing kit", Vec::new(), String::new(), &[0, 1],
        ).expect("capture kit clips");
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(kit.clips.len(), 2);
        for clip in &kit.clips {
            assert!(matches!(clip.pattern.track_params[0].output,
                crate::project::ProjectTrackOutput::Bus { id } if id == source_bus.0));
        }
        let directory = tempfile::tempdir().expect("kit directory");
        let path = directory.path().join("Routing.kit");
        std::fs::write(&path, serde_json::to_vec(&kit).expect("serialize kit")).expect("write kit");

        // Keep the source rack in this project: its bus ID is valid here but
        // belongs to another group, just like importing into an existing song.
        let destination_group = if audition {
            let (group, _) = app.create_drum_rack_recorded(Some("Destination rack".to_string()))
                .expect("destination rack");
            let track = app.graph_controller().add_track(sample).expect("destination sample");
            app.assign_rack_pad_track_recorded(group, 36, track).expect("destination pad");
            assert_eq!(app.load_kit_onto_rack(group, &path).expect("audition kit"), "Routing kit");
            group
        } else {
            let (group, failures) = app.load_kit_as_rack(&path).expect("load kit as new rack");
            assert!(failures.is_empty(), "{failures:?}");
            group
        };
        let destination = app.groups.iter().find(|group| group.id == destination_group)
            .expect("destination group");
        let destination_bus = BusId(destination.bus_id);
        let destination_track = destination.members[0];
        assert_ne!(destination_bus, source_bus);
        app.state.with_scenes(|scenes| {
            let bank = scenes.rack_bank(destination_group).expect("imported clip bank");
            for clip in &bank.clips {
                let lane = scenes.track_pools[destination_track].get(clip.cells[0].expect("clip cell"))
                    .expect("imported lane");
                assert_eq!(lane.track_params.output, TrackOutput::Bus(destination_bus),
                    "every imported clip must belong to the destination bus before its first launch");
            }
        });

        // Drive the actual member signal path and read both bus meters so a
        // correct stored value with a stale audio-graph edge cannot pass.
        let nodes = app.graph.track_node_ids[destination_track].clone();
        let source_l = graph.add_constant_source("kit_routing_source_l");
        let source_r = graph.add_constant_source("kit_routing_source_r");
        unsafe {
            crate::audiograph::graph_connect(graph.ptr.0, source_l, 0, nodes.voice_sum_id, 0);
            crate::audiograph::graph_connect(graph.ptr.0, source_r, 0, nodes.voice_sum_r_id, 0);
        }
        let source_meter = app.graph.bus_node_ids.iter().find(|nodes| nodes.id == source_bus)
            .expect("source bus nodes").meter_id;
        let destination_meter = app.graph.bus_node_ids.iter().find(|nodes| nodes.id == destination_bus)
            .expect("destination bus nodes").meter_id;
        let peak = |meter| {
            graph.read_node_state::<{ crate::effects::peak_meter::PEAK_METER_STATE_SIZE }>(meter)
                .expect("watched bus meter")[crate::effects::peak_meter::STATE_PEAK_L]
        };
        for (index, (clip_id, _, _)) in app.rack_clip_bank(destination_group).into_iter().enumerate() {
            app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: index })
                .expect("destination scene");
            app.set_current_rack_clip_recorded(destination_group, Some(clip_id)).expect("select clip");
            app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: index }).expect("launch clip");
            assert_eq!(app.state.pattern.track_params[destination_track].output(),
                TrackOutput::Bus(destination_bus));
            assert_eq!(app.state.pattern.track_params[source_track].output(),
                TrackOutput::Bus(source_bus), "the existing group's routing stays intact");
            assert!(app.state.pattern.patterns[destination_track].is_active(index),
                "the imported clip still carries its steps");
            for _ in 0..120 {
                graph.process_block();
            }
            assert!(peak(destination_meter) > 0.1, "the imported track reaches its own bus");
            assert!(peak(source_meter) < 0.001, "the imported track must not reach the existing bus");
        }
    }

    #[test]
    fn new_kit_rack_clips_route_audio_to_the_new_bus() {
        assert_imported_kit_clips_use_the_destination_bus(false);
    }

    #[test]
    fn auditioned_kit_clips_route_audio_to_the_selected_rack_bus() {
        assert_imported_kit_clips_use_the_destination_bus(true);
    }

    /// The arrangement path: a song row that recalls a scene is mirrored on
    /// the control thread through `apply_song_row_control`, which must
    /// rewire the scene-locked track output exactly like a live launch.
    #[test]
    fn song_row_mirror_rewires_the_scene_locked_track_output() {
        use crate::app::song_edit::SongRowSpec;
        use crate::sequencer::AudibleSongRowApplied;

        let graph = TestLiveGraph::new("scene-locked-track-output-song-row-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.state.replace_pattern_repository(
            vec![
                PatternSnapshot::new_default(0, &[]),
                PatternSnapshot::new_default(0, &[]),
            ],
            0,
        );
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add sampler track");
        app.graph_controller()
            .ensure_bus_graph_node(BusId::DEFAULT_A, "Bus A");

        let nodes = app.graph.track_node_ids[0].clone();
        let source_l = graph.add_constant_source("song_row_output_source_l");
        let source_r = graph.add_constant_source("song_row_output_source_r");
        unsafe {
            crate::audiograph::graph_connect(graph.ptr.0, source_l, 0, nodes.voice_sum_id, 0);
            crate::audiograph::graph_connect(graph.ptr.0, source_r, 0, nodes.voice_sum_r_id, 0);
        }
        let bus_meter_id = app
            .graph
            .bus_node_ids
            .iter()
            .find(|nodes| nodes.id == BusId::DEFAULT_A)
            .expect("Bus A graph nodes")
            .meter_id;
        let bus_peak = |graph: &TestLiveGraph| {
            graph
                .read_node_state::<{ crate::effects::peak_meter::PEAK_METER_STATE_SIZE }>(
                    bus_meter_id,
                )
                .expect("watched bus meter")[crate::effects::peak_meter::STATE_PEAK_L]
        };
        let settle = |graph: &TestLiveGraph| {
            for _ in 0..120 {
                graph.process_block();
            }
        };

        // Scene 1 routes the track to Bus A; scene 0 keeps the mix. Authored
        // through the state-level launch: a manual `apply_pattern_launch`
        // would latch the scene identity against song rows (takes spec 10).
        let launch_scene = |app: &mut App, scene: usize| {
            app.state
                .launch_scene(
                    scene,
                    app.tracks.len(),
                    &app.graph.track_buffer_ids,
                    &app.graph.track_sample_rates,
                    &app.tracks,
                    &app.graph.track_instrument_types,
                )
                .expect("launch scene");
        };
        launch_scene(&mut app, 1);
        app.state.pattern.track_params[0].set_output(TrackOutput::Bus(BusId::DEFAULT_A));
        app.graph_controller().apply_track_output_routing(0);
        launch_scene(&mut app, 0);
        app.graph_controller().apply_track_output_routing(0);
        settle(&graph);
        assert!(bus_peak(&graph) < 0.001, "scene 0 starts on the mix");

        app.arr_replace_rows(
            vec![
                SongRowSpec { start_beat: 0.0, scene: 0, overrides: Vec::new() },
                SongRowSpec { start_beat: 4.0, scene: 1, overrides: Vec::new() },
                SongRowSpec { start_beat: 8.0, scene: 0, overrides: Vec::new() },
            ],
            16.0,
            false,
        )
        .expect("arr_replace_rows succeeds");
        app.song_transport_play(false).expect("song playback starts");
        let song = app.active_runtime_song.clone().expect("active song");
        let mirror = |app: &mut App, ordinal: usize, beat: f64| {
            app.mirror_song_row_applied(&AudibleSongRowApplied {
                row_id: song.rows[ordinal].id,
                row_ordinal: ordinal,
                effective_beat: beat,
                effective_sample: (beat * 22_050.0) as u64,
                wrapped: false,
            })
            .expect("mirror succeeds");
        };

        mirror(&mut app, 1, 4.0);
        assert_eq!(app.state.current_scene_index(), 1);
        settle(&graph);
        assert!(
            bus_peak(&graph) > 0.1,
            "the scene-1 row must route the track to Bus A; meter={}",
            bus_peak(&graph)
        );

        mirror(&mut app, 2, 8.0);
        assert_eq!(app.state.current_scene_index(), 0);
        settle(&graph);
        assert!(
            bus_peak(&graph) < 0.001,
            "the scene-0 row must take the track off Bus A; meter={}",
            bus_peak(&graph)
        );
        let _ = app.song_transport_stop();
    }

    #[test]
    fn track_gain_mutes_silence_post_fader_sends_and_restore_sustaining_audio() {
        let graph = TestLiveGraph::new("track-gain-mute-send-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add source track");
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add solo control track");
        app.graph_controller()
            .ensure_bus_graph_node(BusId::DEFAULT_A, "Bus A");

        let track_nodes = app.graph.track_node_ids[0].clone();
        let source_l = graph.add_constant_source("gain_mute_source_l");
        let source_r = graph.add_constant_source("gain_mute_source_r");
        unsafe {
            crate::audiograph::graph_connect(graph.ptr.0, source_l, 0, track_nodes.voice_sum_id, 0);
            crate::audiograph::graph_connect(graph.ptr.0, source_r, 0, track_nodes.voice_sum_r_id, 0);
        }
        app.state.pattern.track_params[0].set_output(TrackOutput::None);
        app.graph_controller().apply_track_output_routing(0);
        app.state.pattern.track_params[0].set_sends(vec![TrackSendSnapshot {
            destination: BusId::DEFAULT_A,
            amount: 1.0,
        }]);
        app.graph_controller().apply_track_bus_sends(0);

        let bus_meter_id = app
            .graph
            .bus_node_ids
            .iter()
            .find(|nodes| nodes.id == BusId::DEFAULT_A)
            .expect("Bus A graph nodes")
            .meter_id;
        let bus_peak = || {
            graph
                .read_node_state::<{ crate::effects::peak_meter::PEAK_METER_STATE_SIZE }>(
                    bus_meter_id,
                )
                .expect("watched bus meter")[crate::effects::peak_meter::STATE_PEAK_L]
        };
        let track_peak = || {
            graph
                .read_panner_state(track_nodes.delay_id)
                .expect("watched post-mute track meter")
                [crate::effects::stereo_panner::STATE_PEAK_L]
        };
        let process_blocks = |count| {
            for _ in 0..count {
                graph.process_block();
            }
        };

        process_blocks(4);
        assert!(bus_peak() > 0.1, "the sustaining source should reach its send");
        assert!(track_peak() > 0.1, "the active track meter should show signal");

        app.state.pattern.track_params[0].set_mute(true);
        app.push_track_mute(0);
        process_blocks(120);
        assert!(
            bus_peak() < 0.001,
            "track mute must silence the post-fader send; peak={}",
            bus_peak(),
        );
        assert!(
            track_peak() < 0.001,
            "the post-mute track meter must read silent; peak={}",
            track_peak(),
        );

        app.state.pattern.track_params[0].set_mute(false);
        app.push_track_mute(0);
        process_blocks(4);
        assert!(
            bus_peak() > 0.1,
            "unmuting must reveal the already-sustaining source without a new trigger"
        );

        app.state.pattern.track_params[1].set_solo(true);
        app.push_track_solo_mutes();
        process_blocks(120);
        assert!(
            bus_peak() < 0.001,
            "muted-by-solo must silence the post-fader send; peak={}",
            bus_peak(),
        );
        assert!(
            track_peak() < 0.001,
            "the solo-muted track meter must read silent; peak={}",
            track_peak(),
        );

        app.state.pattern.track_params[1].set_solo(false);
        app.push_track_solo_mutes();
        process_blocks(4);
        assert!(
            bus_peak() > 0.1,
            "clearing solo must reveal the already-sustaining source without a new trigger"
        );
    }

    #[test]
    fn track_and_bus_fx_chains_terminate_at_their_post_fx_faders() {
        let graph = TestLiveGraph::new("post-fx-chain-host-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add sampler track");
        app.graph_controller()
            .ensure_bus_graph_node(BusId::DEFAULT_A, "Bus A");

        let track_nodes = &app.graph.track_node_ids[0];
        let track_host = app
            .fx_chain_host(FxChainLocator::Track(0))
            .expect("track FX host");
        assert_eq!(track_host.predecessor.node_id, track_nodes.pan_id);
        assert_eq!(
            track_host.successor,
            ChainSuccessor::StereoNode(StereoEndpoint {
                node_id: track_nodes.delay_id,
                channels: 2,
            }),
        );

        let bus_nodes = app
            .graph
            .bus_node_ids
            .iter()
            .find(|nodes| nodes.id == BusId::DEFAULT_A)
            .expect("Bus A graph nodes");
        let bus_host = app
            .fx_chain_host(FxChainLocator::Bus(BusId::DEFAULT_A))
            .expect("bus FX host");
        assert_eq!(bus_host.predecessor.node_id, bus_nodes.gate_id);
        assert_eq!(
            bus_host.successor,
            ChainSuccessor::StereoNode(StereoEndpoint {
                node_id: bus_nodes.volume_id,
                channels: 2,
            }),
        );
        graph.process_block();
    }

    #[test]
    fn track_registration_and_deletion_keep_stable_registry_aligned() {
        let graph = TestLiveGraph::new("stable-track-registry-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add first sampler track");
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add second sampler track");

        let first = app.track_registry.id_at(0).expect("first stable id");
        let second = app.track_registry.id_at(1).expect("second stable id");
        assert_ne!(first, second);
        assert_eq!(app.track_registry.index_of(second), Some(1));

        app.graph_controller()
            .delete_track(0)
            .expect("delete first track");
        assert_eq!(app.track_registry.ids(), &[second]);
        assert_eq!(app.track_registry.index_of(second), Some(0));
        assert_eq!(app.track_registry.len(), app.tracks.len());
        graph.process_block();
    }

    #[test]
    fn sampler_track_added_to_existing_scenes_keeps_its_instrument_descriptor() {
        let graph = TestLiveGraph::new("sampler-track-existing-scenes-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.state.replace_pattern_repository(
            vec![
                PatternSnapshot::new_default(0, &[]),
                PatternSnapshot::new_default(0, &[]),
            ],
            0,
        );

        let track = app
            .graph_controller()
            .add_blank_sampler_track()
            .expect("add sampler track to the existing scenes");
        let sampler_descriptor = EffectDescriptor::builtin_sampler();
        let expected_param_count = sampler_descriptor.params.len();
        let enabled_param = sampler_descriptor
            .params
            .iter()
            .position(|param| param.name == "enabled")
            .expect("sampler enabled parameter");
        let expected_node_id = app.state.pattern.instrument_slots[track]
            .node_id
            .load(Ordering::Relaxed);
        let expected_modulator_node_id = app.state.pattern.instrument_slots[track]
            .modulator_node_id
            .load(Ordering::Relaxed);

        assert!(matches!(
            try_apply_command(
                &mut app,
                AppCommand::SetInstrumentParam {
                    track,
                    param_idx: 0,
                    value: 25.0,
                },
            ),
            Ok(EditOutcome::Applied(_))
        ));

        let sample_ids = app
            .state
            .launch_scene(
                1,
                app.tracks.len(),
                &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates,
                &app.tracks,
                &app.graph.track_instrument_types,
            )
            .expect("switch to the other existing scene");

        let slot = &app.state.pattern.instrument_slots[track];
        assert_eq!(
            slot.num_params.load(Ordering::Relaxed) as usize,
            expected_param_count,
        );
        assert_eq!(slot.node_id.load(Ordering::Relaxed), expected_node_id);
        assert_eq!(
            slot.modulator_node_id.load(Ordering::Relaxed),
            expected_modulator_node_id,
        );
        assert_eq!(slot.defaults.get(enabled_param), 1.0);
        // The other scene eagerly materialized its own pattern for the new
        // track, and registration seeded the track's loaded sample onto it.
        assert_eq!(sample_ids[track].0, app.graph.track_buffer_ids[track]);
        assert!(matches!(
            try_apply_command(
                &mut app,
                AppCommand::SetInstrumentParam {
                    track,
                    param_idx: 0,
                    value: 50.0,
                },
            ),
            Ok(EditOutcome::Applied(_))
        ));
        graph.process_block();
    }

    #[test]
    fn sampler_tracks_added_to_committed_arrangement_extend_and_stamp_their_lanes() {
        let graph = TestLiveGraph::new("sampler-track-arrangement-lane-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.state.replace_pattern_repository(
            vec![
                PatternSnapshot::new_default(0, &[]),
                PatternSnapshot::new_default(0, &[]),
            ],
            0,
        );
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add first sampler track");
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("add second sampler track");

        let mut arrangement = ProjectArrangement::new(2, 16.0);
        arrangement.scene_lane = vec![
            SceneEvent {
                start_beat: 0.0,
                scene: 0,
            },
            SceneEvent {
                start_beat: 4.0,
                scene: 1,
            },
            SceneEvent {
                start_beat: 8.0,
                scene: 0,
            },
        ];
        app.state
            .set_committed_arrangement(Some(arrangement))
            .expect("install the two-track arrangement");

        let added = app
            .graph_controller()
            .add_blank_sampler_track()
            .expect("add third sampler track to the arrangement");
        let added_again = app
            .graph_controller()
            .add_blank_sampler_track()
            .expect("add fourth sampler track to the arrangement");
        assert_eq!(added, 2);
        assert_eq!(added_again, 3);
        let arrangement = app.state.committed_arrangement().expect("arrangement");
        assert_eq!(arrangement.track_lanes.len(), 4);
        for track in [added, added_again] {
            assert_eq!(
                arrangement.track_lanes[track]
                    .iter()
                    .map(|clip| (clip.start_beat, clip.end_beat))
                    .collect::<Vec<_>>(),
                vec![(0.0, 4.0), (4.0, 8.0), (8.0, 16.0)]
            );
        }
        assert!(
            app.state.committed_song().is_some(),
            "track registration recompiles the arrangement"
        );
        graph.process_block();
    }

    #[test]
    fn rack_macro_name_editing_accepts_empty_and_untrimmed_text() {
        let graph = TestLiveGraph::new("rack-macro-name-editing-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller().add_empty_layer_rack_track().unwrap();
        let id = crate::sequencer::RackMacroId::from_index(0).unwrap();
        let before = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .as_ref().unwrap().macros[0].clone();
        // Select-all + Backspace, replacement typing (including a space),
        // and individual Backspaces all publish on-change values verbatim.
        for text in ["", "M", "Ma", "Macro", "Macro ", "Macro Q", "M", ""] {
            let name = crate::sequencer::RackMacroField::Name(text.to_string());
            app.apply_rack_macro_edit(0, id, name).expect("rename the macro");
            let actual = app.state.pattern.rack_tracks.lock().unwrap()[0]
                .as_ref().unwrap().macros[0].clone();
            let mut expected = before.clone();
            expected.name = text.to_string();
            assert_eq!(actual, expected);
        }
    }

    /// Rack clips, their per-scene pointers and their rack-owned overrides
    /// survive a project save/load (rack-clips spec §3), and a rack with no
    /// clips comes back legacy.
    #[test]
    fn rack_clip_assignment_history_preserves_live_edits_and_stable_scene_identity() {
        use crate::app::{edit, history::{EditPatch, HistoryReplay}};
        use crate::quantized_launch::PatternLaunchTarget;
        let engine = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let mut app = App::new(engine.state, engine.lg_ptr, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        let (group, _) = app.create_drum_rack_recorded(Some("Clips".into())).unwrap();
        let track = app.graph_controller().add_track(Path::new("../../content/impulses/lexicon-300-rich-plate.wav")).unwrap();
        app.assign_rack_pad_track_recorded(group, 36, track).unwrap();
        app.state.with_scenes_mut(|scenes| { scenes.new_scene(); });
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 }).unwrap();
        app.state.toggle_step_and_clear_plocks(track, 0);
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 1 }).unwrap();
        app.state.toggle_step_and_clear_plocks(track, 3);
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 }).unwrap();
        app.convert_rack_to_clips_recorded(group).unwrap();
        let original_scene = app.state.current_scene_id().unwrap();
        let clips = app.rack_clip_bank(group);
        assert_eq!(clips.len(), 2);
        let (a, b) = (clips[0].0, clips[1].0);
        app.history = Default::default();
        app.state.toggle_step_and_clear_plocks(track, 5);
        app.set_current_rack_clip_recorded(group, Some(b)).unwrap();
        assert_eq!(app.history.undo_len(), 1);
        assert!(matches!(app.history.next_undo_patch(), Some(EditPatch::RackClipAssignment(_))));
        assert!(app.history.retained_bytes() < 128);
        app.state.with_scenes(|scenes| {
            assert_eq!(scenes.live_rack_clips, vec![(group, Some(a))], "assignment does not bypass quantized playback");
            let pattern = scenes.rack_bank(group).unwrap().clip(a).unwrap().cells[0].unwrap();
            assert_ne!(scenes.track_pools[track].get(pattern).unwrap().track_bits[0] & (1 << 5), 0);
        });
        app.set_current_rack_clip_recorded(group, Some(b)).unwrap();
        assert_eq!(app.history.undo_len(), 1, "relaunching the same clip adds no edit");
        assert!(app.set_current_rack_clip_recorded(group, Some(u64::MAX)).is_err());
        assert_eq!(app.history.undo_len(), 1);
        let before_version = app.state.scheduler_snapshot_version();
        app.apply_manual_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 }).unwrap();
        assert_eq!(app.state.scheduler_snapshot_version(), before_version + 1,
            "publish only the complete launch, after bindings and override pins");
        assert!(matches!(edit::undo(&mut app), HistoryReplay::Applied(_)));
        app.state.with_scenes(|scenes| {
            assert_eq!(scenes.current_rack_clip(group), Some(a));
            assert_eq!(scenes.live_rack_clips, vec![(group, Some(a))]);
        });
        assert!(matches!(edit::redo(&mut app), HistoryReplay::Applied(_)));
        assert_eq!(app.state.with_scenes(|scenes| scenes.current_rack_clip(group)), Some(b));

        // Undo after navigating and reordering addresses the recorded scene,
        // and leaves the newly selected scene's audible clip alone.
        app.apply_pattern_launch(&PatternLaunchTarget::Scene { scene: 1 }).unwrap();
        let selected = app.state.current_scene_id();
        app.state.reorder_scene(0, 1).unwrap();
        assert!(matches!(edit::undo(&mut app), HistoryReplay::Applied(_)));
        assert_eq!(app.state.current_scene_id(), selected);
        app.state.with_scenes(|scenes| {
            let index = scenes.scene_index(original_scene).unwrap();
            assert_eq!(scenes.scene_rack_clip(index, group), Some(a));
            assert_eq!(scenes.current_rack_clip(group), Some(b));
            assert_eq!(scenes.live_rack_clips, vec![(group, Some(b))]);
        });
    }

    #[test]
    fn dropping_a_sample_on_an_empty_pad_of_a_clip_bearing_rack_adds_a_member_with_a_cell() {
        let engine = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let lg = engine.lg_ptr;
        let mut app = App::new(engine.state, lg, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Break".to_string()))
            .expect("drum rack");
        let kick = app.graph_controller().add_track(sample).expect("kick");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("pad");
        app.state.launch_scene(
            0,
            app.tracks.len(),
            &app.graph.track_buffer_ids,
            &app.graph.track_sample_rates,
            &app.tracks,
            &app.graph.track_instrument_types,
        );
        app.state.toggle_step_and_clear_plocks(kick, 0);
        app.convert_rack_to_clips_recorded(group_id).expect("convert");
        let idx = app.graph_controller().add_track(sample).expect("new track");
        app.attach_track_to_group(idx, group_id, Some(38)).expect("attach to pad");
        // The joining member has a cell in the clip the current scene plays
        // (its own scene pattern, adopted), so the history capture that
        // commits the new track finds an effective pattern.
        app.commit_created_track(idx, "Add sample track").expect("commit");
        let members = app.groups.iter().find(|g| g.id == group_id).unwrap().members.clone();
        assert_eq!(members, vec![kick, idx]);
        app.state.with_scenes(|scenes| {
            assert!(scenes.effective_pattern_id(idx).is_some(), "new member has an effective pattern");
            let clip = scenes.current_rack_clip(group_id).expect("scene 0 plays a clip");
            let bank = scenes.rack_bank(group_id).expect("bank");
            assert_eq!(bank.clip(clip).unwrap().cells.len(), 2);
            assert!(bank.clip(clip).unwrap().cells[1].is_some());
            assert!(scenes.scenes[0].cells[idx].is_none(), "scene cell moved into the clip");
        });
    }

    #[test]
    fn a_sample_dropped_on_a_kit_pad_lands_in_the_playing_clip_only() {
        let engine = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let lg = engine.lg_ptr;
        let mut app = App::new(engine.state, lg, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let other = std::fs::read_dir("../../content/impulses/king-tubby")
            .expect("king-tubby impulses")
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .find(|path| path.extension().is_some_and(|ext| ext == "wav"))
            .expect("a second wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Break".to_string()))
            .expect("drum rack");
        let kick = app.graph_controller().add_track(sample).expect("kick");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("pad");
        app.state.with_scenes_mut(|scenes| { scenes.new_scene(); });
        let relaunch = |app: &App, scene: usize| {
            app.state.launch_scene(scene, app.tracks.len(), &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates, &app.tracks, &app.graph.track_instrument_types);
        };
        relaunch(&app, 0);
        app.state.toggle_step_and_clear_plocks(kick, 0);
        relaunch(&app, 1);
        app.state.toggle_step_and_clear_plocks(kick, 3);
        relaunch(&app, 0);
        app.convert_rack_to_clips_recorded(group_id).expect("convert");
        let name = format!("kit-pad-sample-{}", std::process::id());
        let (path, _) = app.save_rack_as_kit(group_id, &name, true, &[0, 1]).expect("save kit");

        // A kit pad loads as a single-layer rack container whose sample lives
        // in each pattern's rack slot snapshot.
        let engine2 = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let mut app2 = App::new(engine2.state, engine2.lg_ptr, engine2.sample_rate,
            engine2.buses, engine2.master_recorder, engine2.keyboard_tx);
        let (gid2, _) = app2.load_kit_as_rack(&path).expect("load kit");
        let _ = std::fs::remove_file(&path);
        let pad = app2.groups.iter().find(|g| g.id == gid2).unwrap().members[0];
        assert_eq!(app2.graph.track_instrument_types[pad], InstrumentType::Rack);
        let clips: Vec<crate::sequencer::RackClipId> = app2.state.with_scenes(|scenes| {
            scenes.rack_bank(gid2).unwrap().clips.iter().map(|clip| clip.id).collect()
        });
        assert_eq!(clips.len(), 2);
        app2.state.with_scenes_mut(|scenes| {
            scenes.set_scene_rack_clip(0, gid2, Some(clips[0]));
        });
        relaunch(&app2, 0);
        let slot_sample = |app: &App, clip: crate::sequencer::RackClipId| -> String {
            app.state.with_scenes(|scenes| {
                let bank = scenes.rack_bank(gid2).unwrap();
                let id = bank.clip(clip).unwrap().cells[0].unwrap();
                let data = scenes.track_pools[pad].get(id).unwrap();
                data.rack_track.as_ref().unwrap().slots[0].sample_id.as_ref().unwrap().1.clone()
            })
        };
        let original = slot_sample(&app2, clips[0]);
        assert_eq!(slot_sample(&app2, clips[1]), original);

        // The same slot replacement a sample drop on the pad now performs.
        app2.apply_recorded_rack_slot_source_replacement(pad, 0, "Replace rack sample", |app| {
            app.graph_controller().replace_rack_slot_with_sampler(pad, 0, &other)
        })
        .expect("replace the playing clip's sample");
        let replaced = slot_sample(&app2, clips[0]);
        assert_ne!(replaced, original, "the playing clip took the new sample");
        assert_eq!(slot_sample(&app2, clips[1]), original, "the other clip kept its sample");
    }

    #[test]
    fn a_kit_pad_sample_dropped_in_scene_two_stays_out_of_scene_one() {
        let engine = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let mut app = App::new(engine.state, engine.lg_ptr, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let other = std::fs::read_dir("../../content/impulses/king-tubby")
            .expect("king-tubby impulses")
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .find(|path| path.extension().is_some_and(|ext| ext == "wav"))
            .expect("a second wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Break".to_string()))
            .expect("drum rack");
        let kick = app.graph_controller().add_track(sample).expect("kick");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("pad");
        app.state.with_scenes_mut(|scenes| { scenes.new_scene(); });
        let relaunch = |app: &App, scene: usize| {
            app.state.launch_scene(scene, app.tracks.len(), &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates, &app.tracks, &app.graph.track_instrument_types);
        };
        relaunch(&app, 0);
        app.state.toggle_step_and_clear_plocks(kick, 0);
        relaunch(&app, 1);
        app.state.toggle_step_and_clear_plocks(kick, 3);
        relaunch(&app, 0);
        app.convert_rack_to_clips_recorded(group_id).expect("convert");
        let name = format!("kit-pad-scene-sample-{}", std::process::id());
        let (path, _) = app.save_rack_as_kit(group_id, &name, true, &[0, 1]).expect("save kit");

        let engine2 = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let mut app2 = App::new(engine2.state, engine2.lg_ptr, engine2.sample_rate,
            engine2.buses, engine2.master_recorder, engine2.keyboard_tx);
        let (gid2, _) = app2.load_kit_as_rack(&path).expect("load kit");
        let _ = std::fs::remove_file(&path);
        let pad = app2.groups.iter().find(|g| g.id == gid2).unwrap().members[0];
        let clips: Vec<crate::sequencer::RackClipId> = app2.state.with_scenes(|scenes| {
            scenes.rack_bank(gid2).unwrap().clips.iter().map(|clip| clip.id).collect()
        });
        app2.state.with_scenes_mut(|scenes| {
            while scenes.scene_count() < 2 { scenes.new_scene(); }
            scenes.set_scene_rack_clip(0, gid2, Some(clips[0]));
            scenes.set_scene_rack_clip(1, gid2, Some(clips[1]));
        });
        let pool_sample = |app: &App, clip: crate::sequencer::RackClipId| -> String {
            app.state.with_scenes(|scenes| {
                let bank = scenes.rack_bank(gid2).unwrap();
                let id = bank.clip(clip).unwrap().cells[0].unwrap();
                let data = scenes.track_pools[pad].get(id).unwrap();
                data.rack_track.as_ref().unwrap().slots[0].sample_id.as_ref().unwrap().1.clone()
            })
        };
        let live_sample = |app: &App| -> String {
            app.state.live_rack_track_snapshot(pad).unwrap().slots[0]
                .sample_id.as_ref().unwrap().1.clone()
        };
        relaunch(&app2, 0);
        let original = live_sample(&app2);
        relaunch(&app2, 1);
        assert_eq!(live_sample(&app2), original);

        // Scene 2: drop a different sample on the pad.
        app2.apply_recorded_rack_slot_source_replacement(pad, 0, "Replace rack sample", |app| {
            app.graph_controller().replace_rack_slot_with_sampler(pad, 0, &other)
        })
        .expect("replace scene two's sample");
        let replaced = live_sample(&app2);
        assert_ne!(replaced, original);
        assert_eq!(pool_sample(&app2, clips[0]), original, "pool: scene one untouched after drop");

        // Back to scene 1, then round-trip once more.
        relaunch(&app2, 0);
        assert_eq!(live_sample(&app2), original, "live: scene one plays its own sample");
        assert_eq!(pool_sample(&app2, clips[1]), replaced, "pool: scene two kept the drop");
        relaunch(&app2, 1);
        assert_eq!(live_sample(&app2), replaced);
        relaunch(&app2, 0);
        assert_eq!(live_sample(&app2), original, "live: scene one after a round trip");
        assert_eq!(pool_sample(&app2, clips[0]), original);

        // Save with scene 2 live, so the track layout records the dropped
        // sample, then reload: each clip must come back with its own sample,
        // not the one that was live at save time.
        relaunch(&app2, 1);
        let project_name = format!("__test-rack-slot-scene-samples-{}", std::process::id());
        let captured = app2.capture_project(&project_name).expect("capture");
        let project_path = crate::project::save_project(&project_name, &captured).expect("save");
        let _cleanup = TestProjectFile(project_path.clone());
        let engine3 = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let mut app3 = App::new(engine3.state, engine3.lg_ptr, engine3.sample_rate,
            engine3.buses, engine3.master_recorder, engine3.keyboard_tx);
        app3.queue_project_load_from_path(&project_name, &project_path).expect("queue load");
        while app3.has_pending_project_load() {
            app3.advance_pending_project_load().expect("advance load");
        }
        let reloaded = |scene: usize| -> (i32, String) {
            app3.state.with_scenes(|scenes| {
                let id = scenes.composed_scene_cell(scene, pad).expect("clip cell");
                let data = scenes.track_pools[pad].get(id).unwrap();
                let (buffer, name, _) =
                    data.rack_track.as_ref().unwrap().slots[0].sample_id.clone().unwrap();
                (buffer, name)
            })
        };
        let (scene_one_buffer, scene_one_name) = reloaded(0);
        let (scene_two_buffer, scene_two_name) = reloaded(1);
        assert_eq!(scene_one_name, original, "reload: scene one keeps its sample");
        assert_eq!(scene_two_name, replaced, "reload: scene two keeps the drop");
        assert_ne!(scene_one_buffer, scene_two_buffer, "reload: each scene plays its own buffer");
    }

    #[test]
    fn dropping_a_sample_on_an_empty_pad_while_the_rack_is_silent_mints_a_clip() {
        let engine = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let lg = engine.lg_ptr;
        let mut app = App::new(engine.state, lg, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Break".to_string()))
            .expect("drum rack");
        let kick = app.graph_controller().add_track(sample).expect("kick");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("pad");
        app.state.launch_scene(0, app.tracks.len(), &app.graph.track_buffer_ids,
            &app.graph.track_sample_rates, &app.tracks, &app.graph.track_instrument_types);
        app.state.toggle_step_and_clear_plocks(kick, 0);
        app.convert_rack_to_clips_recorded(group_id).expect("convert");
        // The scene the user is in leaves the rack silent.
        app.state.with_scenes_mut(|scenes| {
            scenes.set_scene_rack_clip(0, group_id, None);
            scenes.adopt_live_rack_clips();
        });
        let idx = app.graph_controller().add_track(sample).expect("new track");
        app.attach_track_to_group(idx, group_id, Some(38)).expect("attach to pad");
        if let Err(e) = app.commit_created_track(idx, "Add sample track") { panic!("COMMIT ERROR: {e}"); }
        app.state.with_scenes(|scenes| {
            assert!(scenes.effective_pattern_id(idx).is_some(), "new member has an effective pattern");
            let clip = scenes.current_rack_clip(group_id).expect("the drop minted a clip for this scene");
            let bank = scenes.rack_bank(group_id).expect("bank");
            let cells = &bank.clip(clip).unwrap().cells;
            assert!(cells[1].is_some(), "the new member's cell");
            assert!(cells[0].is_none(), "the existing member stays silent in the minted clip");
        });
    }

    #[test]
    fn a_plain_track_can_still_be_added_next_to_a_clip_bearing_rack_after_a_new_scene() {
        let engine = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let lg = engine.lg_ptr;
        let mut app = App::new(engine.state, lg, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Break".to_string()))
            .expect("drum rack");
        let kick = app.graph_controller().add_track(sample).expect("kick");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("pad");
        let relaunch = |app: &App, scene: usize| {
            app.state.launch_scene(scene, app.tracks.len(), &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates, &app.tracks, &app.graph.track_instrument_types);
        };
        relaunch(&app, 0);
        app.state.toggle_step_and_clear_plocks(kick, 0);
        app.convert_rack_to_clips_recorded(group_id).expect("convert");
        let new_scene = app.state.with_scenes_mut(|scenes| scenes.new_scene());
        relaunch(&app, new_scene);
        for scene in [new_scene, 0] {
            relaunch(&app, scene);
            let idx = app.graph_controller().add_track(sample).expect("plain track");
            if let Err(e) = app.commit_created_track(idx, "Add sample track") {
                panic!("scene {scene}: COMMIT ERROR: {e}");
            }
            let idx2 = app.graph_controller().add_track(sample).expect("pad track");
            app.attach_track_to_group(idx2, group_id, None).expect("attach");
            if let Err(e) = app.commit_created_track(idx2, "Add sample track") {
                panic!("scene {scene}: PAD COMMIT ERROR: {e}");
            }
        }
    }

    /// A device record that disagrees with the chain the patterns rebuild
    /// (a live lane that never saved back) must not make the project
    /// unopenable: the record is dropped and everything else loads.
    #[test]
    fn a_stale_midi_instance_record_does_not_refuse_the_project() {
        let engine = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let lg = engine.lg_ptr;
        let mut app = App::new(engine.state, lg, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Break".to_string()))
            .expect("drum rack");
        let kick = app.graph_controller().add_track(sample).expect("kick");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("pad");
        app.state.launch_scene(0, app.tracks.len(), &app.graph.track_buffer_ids,
            &app.graph.track_sample_rates, &app.tracks, &app.graph.track_instrument_types);
        app.state.toggle_step_and_clear_plocks(kick, 0);
        app.convert_rack_to_clips_recorded(group_id).expect("convert");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let name = format!("__test-stale-midi-record-{}-{nonce}", std::process::id());
        let mut project = app.capture_project(&name).unwrap();
        let kick_id = app.track_registry.id_at(kick).unwrap().0;
        let chain = project.device_instances.midi_effects.iter_mut()
            .find(|chain| chain.track_id == kick_id).expect("kick MIDI record");
        assert!(chain.instances.is_empty());
        chain.instances.push(crate::project::ProjectMidiEffectInstance {
            id: 424242,
            name: "transpose-range".into(),
        });
        let _cleanup = TestProjectFile(crate::project::save_project(&name, &project).unwrap());
        app.queue_project_load_named(&name).unwrap();
        for _ in 0..200 {
            if app.editor.pending_project_load.is_none() { break; }
            app.advance_pending_project_load().expect("a stale record is dropped, not fatal");
            unsafe { crate::audiograph::prepare_graph_for_render(lg.0); }
        }
        assert!(app.editor.pending_project_load.is_none(), "project load should finish");
        assert!(app.groups.iter().any(|g| g.id == group_id && g.rack.is_some()), "the rack came back");
        assert!(!app.rack_is_legacy(group_id), "with its clips");
        drop(app);
        unsafe { crate::audiograph::destroy_live_graph(lg.0); }
    }

    #[test]
    fn unnamed_rack_clips_show_their_position_and_bulk_rename_numbers_them() {
        let engine = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let lg = engine.lg_ptr;
        let mut app = App::new(engine.state, lg, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Break".to_string()))
            .expect("drum rack");
        let kick = app.graph_controller().add_track(sample).expect("kick");
        app.assign_rack_pad_track_recorded(group_id, 36, kick).expect("pad");
        app.state.with_scenes_mut(|scenes| {
            scenes.new_scene();
        });
        app.state.launch_scene(
            0,
            app.tracks.len(),
            &app.graph.track_buffer_ids,
            &app.graph.track_sample_rates,
            &app.tracks,
            &app.graph.track_instrument_types,
        );
        app.state.toggle_step_and_clear_plocks(kick, 0);
        app.convert_rack_to_clips_recorded(group_id).expect("convert");
        app.save_rack_clip_as_recorded(group_id, "").expect("first unnamed clip");
        app.save_rack_clip_as_recorded(group_id, "  ").expect("second unnamed clip");
        app.save_rack_clip_as_recorded(group_id, "Fill").expect("named clip");
        let labels = |app: &App| -> Vec<String> {
            app.state.with_scenes(|scenes| {
                let bank = scenes.rack_bank(group_id).expect("bank");
                bank.clips.iter().map(|clip| bank.clip_label(clip.id).unwrap()).collect()
            })
        };
        // Converted and unnamed clips stay blank and show their bank
        // position, never a copied scene name; an explicit name is kept.
        assert_eq!(labels(&app), vec!["Clip 1", "Clip 2", "Clip 3", "Clip 4", "Fill"]);

        // Bulk rename numbers the whole bank in one undo entry.
        app.rename_rack_clips_in_order_recorded(group_id, "Break").expect("bulk rename");
        assert_eq!(labels(&app), vec!["Break 1", "Break 2", "Break 3", "Break 4", "Break 5"]);
        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(labels(&app), vec!["Clip 1", "Clip 2", "Clip 3", "Clip 4", "Fill"]);
    }

    #[test]
    fn rack_clips_and_scene_pointers_survive_project_save_and_load() {
        let engine = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let lg = engine.lg_ptr;
        let mut app = App::new(engine.state, lg, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        let sample = std::path::Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let (group_id, _) = app
            .create_drum_rack_recorded(Some("Break".to_string()))
            .expect("drum rack");
        let kick = app.graph_controller().add_track(sample).expect("kick");
        let snare = app.graph_controller().add_track(sample).expect("snare");
        for (note, track) in [(36, kick), (38, snare)] {
            app.assign_rack_pad_track_recorded(group_id, note, track).expect("pad");
        }
        app.state.with_scenes_mut(|scenes| {
            scenes.new_scene();
        });
        let relaunch = |app: &App, scene: usize| {
            app.state.launch_scene(
                scene,
                app.tracks.len(),
                &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates,
                &app.tracks,
                &app.graph.track_instrument_types,
            );
        };
        relaunch(&app, 0);
        for track in [kick, snare] {
            app.state.toggle_step_and_clear_plocks(track, 0);
        }
        relaunch(&app, 1);
        for track in [kick, snare] {
            app.state.toggle_step_and_clear_plocks(track, 3);
        }
        relaunch(&app, 0);
        app.convert_rack_to_clips_recorded(group_id).expect("convert");
        // A rack-owned override rides in the active clip.
        app.state
            .edit_current_graph_overrides(|graphs| {
                graphs.push(crate::graph::ProjectGraphOverrides {
                    sequencer_id: 4242,
                    sequencer_name: "brk".into(),
                    owner_rack: Some(group_id),
                    ..Default::default()
                });
                Ok(())
            })
            .expect("seed rack override");

        let bank_before = app.rack_clip_bank(group_id);
        assert_eq!(bank_before.len(), 2);
        let member_bits = |app: &App| -> Vec<Vec<u64>> {
            app.state.with_scenes(|scenes| {
                (0..scenes.scenes.len())
                    .map(|scene_idx| {
                        let snapshot = scenes.scene_snapshot(scene_idx).expect("snapshot");
                        [kick, snare]
                            .into_iter()
                            .map(|track| {
                                snapshot.track_pattern_data(track).expect("lane").track_bits[0]
                            })
                            .collect()
                    })
                    .collect()
            })
        };
        let bits_before = member_bits(&app);
        assert_eq!(bits_before, vec![vec![0b0001, 0b0001], vec![0b1000, 0b1000]]);

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let name = format!("__test-rack-clips-{}-{nonce}", std::process::id());
        let project = app.capture_project(&name).unwrap();
        let rack = project.groups.iter().find(|g| g.id == group_id)
            .and_then(|g| g.rack.as_ref()).expect("rack config");
        assert_eq!(rack.clips.len(), 2, "the bank serializes onto the rack config");
        assert_eq!(project.scene_rack_clips.len(), 2, "one pointer list per scene");
        let _cleanup = TestProjectFile(crate::project::save_project(&name, &project).unwrap());
        app.queue_project_load_named(&name).unwrap();
        for _ in 0..200 {
            if app.editor.pending_project_load.is_none() {
                break;
            }
            app.advance_pending_project_load().unwrap();
            unsafe { crate::audiograph::prepare_graph_for_render(lg.0); }
        }
        assert!(app.editor.pending_project_load.is_none(), "project load should finish");

        let bank_after = app.rack_clip_bank(group_id);
        assert_eq!(
            bank_after.iter().map(|(id, name, _)| (*id, name.clone())).collect::<Vec<_>>(),
            bank_before.iter().map(|(id, name, _)| (*id, name.clone())).collect::<Vec<_>>(),
        );
        assert!(!app.rack_is_legacy(group_id));
        assert_eq!(member_bits(&app), bits_before, "every scene plays what it played");
        assert!(
            app.state.current_graph_overrides().iter().any(|g| g.sequencer_id == 4242
                && g.owner_rack == Some(group_id)),
            "the clip's rack-owned override came back"
        );
        drop(app);
        unsafe { crate::audiograph::destroy_live_graph(lg.0); }
    }

    #[test]
    fn rack_macro_names_survive_project_save_and_load() {
        let engine = crate::audio::engine::init_headless_engine(48_000, 2).unwrap();
        let lg = engine.lg_ptr;
        let mut app = App::new(engine.state, lg, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        app.graph_controller().add_empty_layer_rack_track().unwrap();
        let macros = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .as_ref().unwrap().macros.clone();
        for rack_macro in &macros {
            let name = if rack_macro.id.index() == 0 {
                String::new()
            } else {
                format!("Tone {}", rack_macro.id.index())
            };
            let name = crate::sequencer::RackMacroField::Name(name);
            app.apply_rack_macro_edit(0, rack_macro.id, name).expect("rename the macro");
        }
        let expected = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .as_ref().unwrap().macros.clone();
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let name = format!("__test-rack-macro-names-{}-{nonce}", std::process::id());
        let project = app.capture_project(&name).unwrap();
        let _cleanup = TestProjectFile(crate::project::save_project(&name, &project).unwrap());
        app.queue_project_load_named(&name).unwrap();
        for _ in 0..100 {
            if app.editor.pending_project_load.is_none() {
                break;
            }
            app.advance_pending_project_load().unwrap();
            unsafe { crate::audiograph::prepare_graph_for_render(lg.0); }
        }
        assert!(app.editor.pending_project_load.is_none(), "project load should finish");
        let restored = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .as_ref().unwrap().macros.clone();
        assert_eq!(restored, expected);
        let resaved = app.capture_project(&name).unwrap();
        assert_eq!(
            serde_json::to_value(&resaved.patterns[0].rack_tracks[0].as_ref().unwrap().macros).unwrap(),
            serde_json::to_value(&project.patterns[0].rack_tracks[0].as_ref().unwrap().macros).unwrap(),
        );
        drop(app);
        unsafe { crate::audiograph::destroy_live_graph(lg.0); }
    }

    #[test]
    fn rack_track_custom_name_survives_project_save_and_load() {
        let graph = TestLiveGraph::new("rack-track-name-project-roundtrip-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_empty_layer_rack_track()
            .expect("add rack track");
        app.apply_recorded_track_name(0, "Aurora Layers")
            .expect("rack rename should be recorded");

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should follow the Unix epoch")
            .as_nanos();
        let project_name = format!(
            "__test-rack-track-name-roundtrip-{}-{nonce}",
            std::process::id()
        );
        let project = app
            .capture_project(&project_name)
            .expect("rack project should capture");
        assert_eq!(project.tracks[0].name.as_deref(), Some("Aurora Layers"));
        assert!(project.tracks[0].name_user_authored);
        let project_path = crate::project::save_project(&project_name, &project)
            .expect("rack project should save");
        let _cleanup = TestProjectFile(project_path);

        app.queue_project_load_named(&project_name)
            .expect("rack project should queue");
        app.advance_pending_project_load()
            .expect("existing project should clear");
        app.advance_pending_project_load()
            .expect("rack project track should load");

        assert_eq!(app.tracks, vec!["Aurora Layers"]);
        assert_eq!(app.track_name_user_authored, vec![true]);
        app.editor.pending_project_load = None;

        let legacy_project_name = format!("{project_name}-without-name");
        let mut legacy_project = project;
        legacy_project.tracks[0].name = None;
        let legacy_project_path =
            crate::project::save_project(&legacy_project_name, &legacy_project)
                .expect("legacy rack project should save");
        let _legacy_cleanup = TestProjectFile(legacy_project_path);
        app.queue_project_load_named(&legacy_project_name)
            .expect("legacy rack project should queue");
        app.advance_pending_project_load()
            .expect("named rack project should clear");
        app.advance_pending_project_load()
            .expect("legacy rack project track should load");

        assert_eq!(app.tracks, vec!["Layer Rack"]);
        app.editor.pending_project_load = None;
        graph.process_block();
    }

    #[test]
    fn loading_arranged_project_over_another_clears_old_arrangement_before_tracks() {
        let graph = TestLiveGraph::new("arranged-project-reload-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_modulator_track()
            .expect("add first source-project track");
        app.graph_controller()
            .add_modulator_track()
            .expect("add second source-project track");
        app.state
            .set_committed_arrangement(Some(ProjectArrangement::new(2, 16.0)))
            .expect("install source-project arrangement");

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should follow the Unix epoch")
            .as_nanos();
        let project_name = format!(
            "__test-arranged-project-reload-{}-{nonce}",
            std::process::id()
        );
        let captured = app
            .capture_project(&project_name)
            .expect("arranged target project should capture");
        let project_path = crate::project::save_project(&project_name, &captured)
            .expect("arranged target project should save");
        let _cleanup = TestProjectFile(project_path);

        app.queue_project_load_named(&project_name)
            .expect("arranged target project should queue");
        for _ in 0..3 {
            app.advance_pending_project_load()
                .expect("target tracks should rebuild after clearing the old arrangement");
        }

        assert_eq!(app.tracks.len(), 2);
        assert!(app.state.committed_arrangement().is_none());
        assert!(app.state.committed_song().is_none());
        assert!(
            app.has_pending_project_load(),
            "the target arrangement is installed later, during finalization"
        );
        app.editor.pending_project_load = None;
        graph.process_block();
    }

    #[test]
    fn project_load_reuses_one_sample_buffer_across_tracks_patterns_and_take_chunks() {
        let graph = TestLiveGraph::new("project-sample-pool-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should follow the Unix epoch")
            .as_nanos();
        let sample_path = std::env::temp_dir().join(format!(
            "eseq-project-sample-pool-{}-{nonce}.wav",
            std::process::id()
        ));
        write_test_wav(&sample_path);
        let _sample_cleanup = TestProjectFile(sample_path.clone());

        app.graph_controller()
            .add_track(&sample_path)
            .expect("add first source-project sampler track");
        app.graph_controller()
            .add_track(&sample_path)
            .expect("add second source-project sampler track");

        let project_name = format!(
            "__test-project-sample-pool-{}-{nonce}",
            std::process::id()
        );
        let mut project = app
            .capture_project(&project_name)
            .expect("sample-pool project should capture");
        project.patterns.push(project.patterns[0].clone());
        let mut take_chunk = project.patterns[0].clone();
        take_chunk.sample_paths[1] = None;
        take_chunk.sample_names[1].clear();
        project.take_pools = vec![
            crate::project::ProjectTrackTakePool {
                takes: vec![crate::project::ProjectTake {
                    id: 0,
                    name: "Take 1".to_string(),
                    total_len_steps: 64,
                    chunks: vec![take_chunk],
                }],
                next_take_id: 1,
            },
            crate::project::ProjectTrackTakePool::default(),
        ];
        let project_path = crate::project::save_project(&project_name, &project)
            .expect("sample-pool project should save");
        let _project_cleanup = TestProjectFile(project_path);

        app.queue_project_load_named(&project_name)
            .expect("sample-pool project should queue");
        for _ in 0..64 {
            if app
                .editor
                .pending_project_load
                .as_ref()
                .is_some_and(|pending| pending.built_patterns.len() == 2)
            {
                break;
            }
            app.advance_pending_project_load()
                .expect("sample-pool project should build its patterns");
        }
        let pending = app
            .editor
            .pending_project_load
            .as_ref()
            .expect("project should remain pending before finalization");
        assert_eq!(
            pending.sample_assets.len(),
            1,
            "all track and pattern references should share one loaded asset"
        );
        let shared_buffer_id = app.graph.track_buffer_ids[0];
        assert_eq!(app.graph.track_buffer_ids[1], shared_buffer_id);
        let snapshots = pending.built_patterns.clone();
        assert_eq!(snapshots.len(), 2);
        for snapshot in &snapshots {
            assert_eq!(snapshot.sample_ids[0].0, shared_buffer_id);
            assert_eq!(snapshot.sample_ids[1].0, shared_buffer_id);
        }

        let take_chunk = pending.project.take_pools[0].takes[0].chunks[0].clone();
        let mut sample_assets = {
            let pending = app
                .editor
                .pending_project_load
                .as_mut()
                .expect("project should remain pending for take conversion");
            std::mem::take(&mut pending.sample_assets)
        };
        let (take_snapshot, _, fallback_count) = app
            .project_pattern_into_snapshot(take_chunk, &mut sample_assets)
            .expect("take chunk should reuse the pending project asset pool");
        assert_eq!(fallback_count, 0);
        assert_eq!(sample_assets.len(), 1);
        assert_eq!(take_snapshot.sample_ids[0].0, shared_buffer_id);
        assert_eq!(
            take_snapshot.sample_ids[1].0, -1,
            "an empty non-owning take lane should remain unbound"
        );
        assert!(
            app.sample_buffer_path_registry
                .values()
                .all(|path| path == &sample_path),
            "an empty non-owning take lane must not load an arbitrary fallback WAV"
        );
        app.editor.pending_project_load = None;
        graph.process_block();
    }

    #[test]
    fn pattern_with_a_moved_sample_loads_unbound_instead_of_aborting_the_project() {
        let graph = TestLiveGraph::new("project-missing-sample-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should follow the Unix epoch")
            .as_nanos();
        let sample_path = std::env::temp_dir().join(format!(
            "eseq-project-missing-sample-{}-{nonce}.wav",
            std::process::id()
        ));
        write_test_wav(&sample_path);
        let _sample_cleanup = TestProjectFile(sample_path.clone());
        app.graph_controller()
            .add_track(&sample_path)
            .expect("add sampler track");

        let project = app
            .capture_project("__test-project-missing-sample")
            .expect("project should capture");
        let mut pattern = project.patterns[0].clone();
        // The saved reference points at an asset the user has since moved:
        // neither the path nor the name resolves anywhere.
        pattern.sample_paths[0] = Some(
            std::env::temp_dir()
                .join(format!("eseq-moved-away-{nonce}.wav"))
                .to_string_lossy()
                .into_owned(),
        );
        pattern.sample_names[0] = format!("eseq-moved-away-{nonce}");

        let mut sample_assets = std::collections::HashMap::new();
        let (snapshot, _, fallback_count) = app
            .project_pattern_into_snapshot(pattern, &mut sample_assets)
            .expect("a moved sample must not abort the load");
        assert_eq!(
            snapshot.sample_ids[0].0, -1,
            "the unresolvable lane should be left unbound"
        );
        assert_eq!(
            fallback_count, 1,
            "the unresolvable lane should be reported as a fallback sample"
        );
        graph.process_block();
    }

    #[test]
    fn pattern_slice_edits_are_validated_against_the_patterns_own_sample() {
        let graph = TestLiveGraph::new("pattern-slice-edit-sample-identity-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should follow the Unix epoch")
            .as_nanos();
        let bound_path = std::env::temp_dir().join(format!(
            "eseq-slice-identity-bound-{}-{nonce}.wav",
            std::process::id()
        ));
        let other_path = std::env::temp_dir().join(format!(
            "eseq-slice-identity-other-{}-{nonce}.wav",
            std::process::id()
        ));
        write_test_wav(&bound_path);
        write_test_wav(&other_path);
        let _bound_cleanup = TestProjectFile(bound_path.clone());
        let _other_cleanup = TestProjectFile(other_path.clone());
        app.graph_controller()
            .add_track(&bound_path)
            .expect("add sampler track");

        let project = app
            .capture_project("__test-pattern-slice-identity")
            .expect("project should capture");
        let mut pattern = project.patterns[0].clone();

        // A second scene on the same track holds a *different* sample, with
        // markers authored against it. Validating those against whatever is
        // bound to the live track right now — still the first sample — drops
        // them wholesale.
        let other_hash = crate::analysis::sample_path_hash(&other_path.to_string_lossy())
            .expect("path hash for the pattern's own sample");
        pattern.sample_paths[0] = Some(other_path.to_string_lossy().into_owned());
        pattern.instrument_slots[0].sampler_slice_edits =
            Some(crate::analysis::SamplerSliceEdits {
                sample_hash: other_hash.clone(),
                user_added: vec![4410],
                ..Default::default()
            });
        assert_ne!(
            app.sampler_path_for_track(0),
            Some(other_path.clone()),
            "the live track must still be bound to the other sample for this to mean anything"
        );

        let mut sample_assets = std::collections::HashMap::new();
        let (snapshot, _, _) = app
            .project_pattern_into_snapshot(pattern, &mut sample_assets)
            .expect("pattern should convert");

        let edits = snapshot.instrument_slots[0]
            .sampler_slice_edits
            .clone()
            .expect("edits authored against the pattern's own sample must survive");
        assert_eq!(edits.sample_hash, other_hash);
        assert_eq!(edits.user_added, vec![4410]);
        graph.process_block();
    }

    #[test]
    fn new_project_clears_in_flight_take_recording_and_transport_mode() {
        let graph = TestLiveGraph::new("new-project-capture-reset-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_modulator_track()
            .expect("add source-project track");
        app.song_transport_mode = crate::app::song_transport::SongTransportMode::ArrangementCapture;
        app.take_recording = Some(crate::app::take_recording::TakeRecordingSession::new(
            0.0,
            app.tracks.len(),
        ));

        app.start_new_project();

        assert!(
            app.take_recording.is_none(),
            "an in-flight take recording must not survive a project reset"
        );
        assert!(app.song_capture_take.is_none());
        assert!(app.active_runtime_song.is_none());
        assert_eq!(app.active_song_start_beat, None);
        assert_eq!(app.song_mirrored_row, None);
        assert_eq!(
            app.song_transport_mode,
            crate::app::song_transport::SongTransportMode::Stopped
        );
        graph.process_block();
    }

    #[test]
    fn new_project_clears_arrangement_state_before_removing_tracks() {
        let graph = TestLiveGraph::new("new-project-arrangement-reset-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_modulator_track()
            .expect("add source-project track");
        app.state
            .set_committed_arrangement(Some(ProjectArrangement::new(1, 16.0)))
            .expect("install source-project arrangement");

        app.start_new_project();

        assert_eq!(app.graph.track_instrument_types, vec![InstrumentType::Empty; 2]);
        assert_eq!(app.ui.cursor_track, 0);
        assert_empty_track(&app, 0);
        assert_empty_track(&app, 1);
        // The old project's arrangement is gone; the new project starts on
        // the EMPTY arrangement (empty-arrangement spec 4.3), never on
        // "no arrangement".
        let arrangement = app
            .state
            .committed_arrangement()
            .expect("new projects start with the empty arrangement");
        assert!(arrangement.is_empty());
        assert!(app.state.committed_song().is_some());
        graph.process_block();
    }

    #[test]
    fn default_project_seeds_fully_wet_bus_effects_on_startup_and_reset() {
        let graph = TestLiveGraph::new("default-project-bus-effects-test");
        let mut app = test_app_with_track_count(&graph, 0);
        // The audio engine supplies these nodes before startup initialization.
        for bus in app.buses.clone() {
            app.graph_controller().ensure_bus_graph_node(bus.id, &bus.name);
        }
        app.initialize_default_project().expect("initialize startup project");

        for reset in [false, true] {
            if reset {
                app.start_new_project();
            }
            assert_eq!(app.tracks.len(), 2);
            assert_empty_track(&app, 0);
            assert_empty_track(&app, 1);
            for (id, name, wet_name) in [
                (BusId::DEFAULT_A, "Reverb", "mix"),
                (BusId::DEFAULT_B, "Str8 Delay", "wet"),
            ] {
                let bus = app.buses.iter().find(|bus| bus.id == id).unwrap();
                assert_eq!(bus.effect_slots.iter().filter(|slot| slot.node_id != 0).count(), 1);
                let desc = &bus.effect_descriptors[0];
                assert_eq!(desc.name, name);
                let wet = desc.params.iter().position(|param| param.name == wet_name).unwrap();
                assert_eq!(bus.effect_slots[0].defaults[wet], 1.0);
                let runtime = app.graph.bus_effect_runtime.lock().unwrap();
                let bus_runtime = runtime.iter().find(|bus| bus.id == id).unwrap();
                assert_eq!(bus_runtime.effect_slots[0].defaults[wet], 1.0);
                if id == BusId::DEFAULT_A {
                    let mode = desc.params.iter().position(|param| param.name == "mode").unwrap();
                    assert_eq!(bus.effect_slots[0].defaults[mode], crate::effects::reverb::MODE_PLATE);
                    assert_eq!(bus_runtime.effect_slots[0].defaults[mode], crate::effects::reverb::MODE_PLATE);
                }
            }
            let mix = app.buses.iter().find(|bus| bus.id == BusId::MIX).unwrap();
            assert!(mix.effect_slots.iter().all(|slot| slot.node_id == 0));
            graph.process_block();
        }
    }

    fn assert_empty_track(app: &App, track: usize) {
        assert_eq!(app.graph.track_instrument_types[track], InstrumentType::Empty);
        assert_eq!(app.graph.track_engine_ids[track], None);
        assert_eq!(app.graph.track_buffer_ids[track], -1);
        assert!(app.graph.track_voice_lids[track].is_empty());
        assert!(app.graph.track_synth_node_ids[track].is_empty());
        assert!(app.graph.track_node_ids[track].sampler_ids.is_empty());
        assert!(app.graph.instrument_descriptors[track].params.is_empty());
        let snapshot = app.state.latest_scheduler_snapshot();
        assert_eq!(snapshot.tracks[track].instrument_type, InstrumentType::Empty);
        assert!(snapshot.tracks[track].instrument_descriptor.params.is_empty());
        assert_eq!(app.state.runtime.voice_counts.load(track, Ordering::Acquire), 0);
        assert_eq!(app.state.runtime.sampler_lids[track].load(Ordering::Acquire), 0);
        assert_eq!(app.state.runtime.track_engine_ids[track].load(Ordering::Acquire), u32::MAX);
        assert_eq!(app.state.runtime.instrument_type_flags[track].load(Ordering::Acquire),
            InstrumentType::Empty.runtime_flag());
        let slot = &app.state.pattern.instrument_slots[track];
        assert_eq!(slot.node_id.load(Ordering::Acquire), 0);
        assert_eq!(slot.modulator_node_id.load(Ordering::Acquire), 0);
        for pattern in app.state.export_pattern_repository() {
            assert_eq!(pattern.instrument_types[track], InstrumentType::Empty);
            assert_eq!(pattern.track_sound_states[track].engine_id, None);
            assert_eq!(pattern.instrument_slots[track].node_id, 0);
        }
    }

    /// eseq-53y7: the scene-independent lane roster and the per-pattern lane
    /// values it carries both survive a real project save/reopen.
    #[test]
    fn track_lane_roster_and_its_lane_values_survive_a_project_reopen() {
        let engine = crate::audio::engine::init_headless_engine(44_100, 2).unwrap();
        struct HeadlessGuard(LiveGraphPtr);
        impl Drop for HeadlessGuard {
            fn drop(&mut self) {
                unsafe {
                    crate::audiograph::engine_stop_workers();
                    crate::audiograph::destroy_live_graph(self.0.0);
                }
            }
        }
        let _guard = HeadlessGuard(engine.lg_ptr);
        let mut app = App::new(engine.state, engine.lg_ptr, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        let process_block = || {
            let mut output = [0.0_f32; 1024];
            unsafe { engine.lg_ptr.process_next_block(output.as_mut_ptr(), 512); }
        };
        app.start_new_project();

        let id = app
            .state
            .add_track_roster_slot(1, "lane-grab")
            .expect("roster slot added to track 2");
        assert!(app.state.set_process_lane_value(1, id, "value", 3, 0.75));

        let name = format!("__test-lane-roster-{}", std::process::id());
        let project = app.capture_project(&name).unwrap();
        assert_eq!(
            project.track_lane_rosters[1][0].instance_name,
            "grab 2",
            "the roster is saved per track, outside pattern data"
        );
        assert!(project.track_lane_rosters[0].is_empty());
        let path = crate::project::save_project(&name, &project).unwrap();
        let _cleanup = TestProjectFile(path.clone());

        app.queue_project_load_from_path(&name, &path).unwrap();
        for _ in 0..100 {
            if !app.has_pending_project_load() { break; }
            app.advance_pending_project_load().unwrap();
            process_block();
        }
        assert!(!app.has_pending_project_load());

        let roster = app.state.track_lane_roster(1).expect("track 2 roster");
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].instance_id, id);
        assert_eq!(roster[0].class_name, "lane-grab");
        assert!(app.state.track_lane_roster(0).expect("track 1 roster").is_empty());
        let slot = app
            .state
            .track_process_chain(1)
            .expect("track 2 process chain")
            .slots
            .iter()
            .find(|slot| slot.instance_id == id)
            .cloned()
            .expect("the reopened chain holds the roster slot");
        assert_eq!(slot.lanes["value"].values, vec![0.0, 0.0, 0.0, 0.75]);
        process_block();
    }

    #[test]
    fn empty_track_creation_edit_save_reopen_and_history() {
        let engine = crate::audio::engine::init_headless_engine(44_100, 2).unwrap();
        struct HeadlessGuard(LiveGraphPtr);
        impl Drop for HeadlessGuard {
            fn drop(&mut self) {
                unsafe {
                    crate::audiograph::engine_stop_workers();
                    crate::audiograph::destroy_live_graph(self.0.0);
                }
            }
        }
        let _guard = HeadlessGuard(engine.lg_ptr);
        let mut app = App::new(engine.state, engine.lg_ptr, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        let process_block = || {
            let mut output = [0.0_f32; 1024];
            unsafe { engine.lg_ptr.process_next_block(output.as_mut_ptr(), 512); }
            assert!(output.iter().all(|sample| *sample == 0.0), "empty tracks must be silent");
        };
        app.start_new_project();
        assert_eq!(app.tracks.len(), 2);
        assert_empty_track(&app, 0);
        assert_empty_track(&app, 1);
        let track = app.graph_controller().add_empty_track().unwrap();
        let id = app.track_registry.id_at(track).unwrap();
        app.commit_created_track(track, "Add empty track").unwrap();
        assert_empty_track(&app, track);
        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.tracks.len(), 2);
        assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.track_registry.id_at(track), Some(id));
        assert_empty_track(&app, track);

        app.state.pattern.patterns[track].set_step_active(7, true);
        app.state.publish_scheduler_snapshot();
        let name = format!("__test-empty-track-{}", std::process::id());
        let mut project = app.capture_project(&name).unwrap();
        let automatic_name = app.tracks[0].clone();
        project.tracks[0].name = Some("Legacy automatic name".to_string());
        project.tracks[track].name = Some("Authored name".to_string());
        project.tracks[track].name_user_authored = true;
        assert!(matches!(project.tracks[track].kind, crate::project::ProjectTrackKind::Empty));
        let path = crate::project::save_project(&name, &project).unwrap();
        let _cleanup = TestProjectFile(path.clone());
        app.queue_project_load_from_path(&name, &path).unwrap();
        for _ in 0..100 {
            if !app.has_pending_project_load() { break; }
            app.advance_pending_project_load().unwrap();
            process_block();
        }
        assert!(!app.has_pending_project_load());
        assert_eq!(app.tracks[0], automatic_name);
        assert_eq!(Some(&app.tracks[track]), project.tracks[track].name.as_ref());
        assert!(app.track_name_user_authored[track]);
        assert_eq!(app.track_registry.id_at(track), Some(id));
        assert_empty_track(&app, track);
        assert!(app.state.pattern.patterns[track].is_active(7));
        process_block();

        app.delete_track_recorded(track).unwrap();
        assert_eq!(app.track_registry.index_of(id), None);
        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.track_registry.id_at(track), Some(id));
        assert_empty_track(&app, track);
        assert!(app.state.pattern.patterns[track].is_active(7));

        // Exercise real DSP and routing, not just the test library's silent
        // callback. Free patches run while the transport is playing.
        app.state.transport.playing.store(true, Ordering::Release);
        let source = "(def gate (in 1 @name gate)) (out (+ 0.1 (* 0.1 gate)) 1 @name audio)";
        let compiled = lisp_host::compile_and_load_instrument(source, 44_100).unwrap();
        app.swap_track_to_compiled_saved_instrument_sync(
            track, "empty-track-signal", source, CustomInstrumentRunMode::FreePatch, compiled,
        ).unwrap();
        let render_peak = || {
            let mut output = [0.0_f32; 1024];
            unsafe { engine.lg_ptr.process_next_block(output.as_mut_ptr(), 512); }
            assert!(output.iter().all(|sample| sample.is_finite()));
            output.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
        };
        for _ in 0..4 { render_peak(); }
        let peak = render_peak();
        assert!(peak > 0.01, "loaded device must reach the master output: peak={peak}");
        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_empty_track(&app, track);
        for _ in 0..4 { render_peak(); }
        assert_eq!(render_peak(), 0.0, "undo must disconnect the device");
        assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        for _ in 0..4 { render_peak(); }
        assert!(render_peak() > 0.01, "redo must restore playable routing");
    }

    /// eseq-5e9f: a patch that reads `(ext 1)` hears its track's ext 1 input
    /// raw. The DSP reads the slot directly, with no depth lane leasing it, so
    /// the claim is what keeps the slot running.
    #[test]
    fn ext_op_patch_hears_a_cable_on_its_ext_input() {
        let engine = crate::audio::engine::init_headless_engine(44_100, 2).unwrap();
        struct HeadlessGuard(LiveGraphPtr);
        impl Drop for HeadlessGuard {
            fn drop(&mut self) {
                unsafe {
                    crate::audiograph::engine_stop_workers();
                    crate::audiograph::destroy_live_graph(self.0.0);
                }
            }
        }
        let _guard = HeadlessGuard(engine.lg_ptr);
        let mut app = App::new(engine.state, engine.lg_ptr, engine.sample_rate,
            engine.buses, engine.master_recorder, engine.keyboard_tx);
        app.start_new_project();
        app.state.transport.playing.store(true, Ordering::Release);

        let source = "(out 0 1 @name audio) (out 0.5 2 @name level @modulator 1)";
        let compiled = lisp_host::compile_and_load_instrument(source, 44_100).unwrap();
        app.swap_track_to_compiled_saved_instrument_sync(
            0, "ext-op-source", source, CustomInstrumentRunMode::FreePatch, compiled,
        ).unwrap();
        let vca = "(def mod1 (in 6 @name mod1 @modulator 1)) (out (* 0.4 (ext 1)) 1 @name audio)";
        let compiled = lisp_host::compile_and_load_instrument(vca, 44_100).unwrap();
        assert_eq!(compiled.manifest.modulators[0].ext, Some(1));
        app.swap_track_to_compiled_saved_instrument_sync(
            1, "ext-op-vca", vca, CustomInstrumentRunMode::FreePatch, compiled,
        ).unwrap();
        app.graph_controller()
            .set_mod_route_to_destination(0, 0, ModDestination::Track(1), 0)
            .unwrap();

        let render_peak = || {
            let mut output = [0.0_f32; 1024];
            unsafe { engine.lg_ptr.process_next_block(output.as_mut_ptr(), 512); }
            output.iter().fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
        };
        for _ in 0..8 { render_peak(); }
        let peak = render_peak();
        assert!(peak > 0.05, "the cable's level reaches the VCA's output: peak={peak}");

        // Without the claim nothing leases the slot, so it renders off.
        let vca_engine = app.graph.track_engine_ids[1].unwrap();
        crate::instruments::voice_modulator::set_custom_engine_ext_claims(vca_engine, []);
        for _ in 0..8 { render_peak(); }
        assert!(render_peak() < peak * 0.01, "the claim is what keeps the slot running");
    }

    /// eseq-63j4.4: a coding agent edits a user instrument's dsp.lisp while it
    /// plays on a track; "Reload Instrument From Disk" recompiles it in place.
    #[test]
    fn reload_custom_instrument_from_disk_recompiles_the_running_engine() {
        let graph = TestLiveGraph::new("reload-instrument-from-disk");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller().add_empty_track().unwrap();
        assert!(
            app.reload_custom_instrument_from_disk(0).is_err(),
            "an empty track has no instrument to reload"
        );

        let root = crate::app_paths::app_paths().user_instruments_dir();
        std::fs::create_dir_all(&root).unwrap();
        let dir = tempfile::Builder::new().prefix("eseq-reload-probe-").tempdir_in(&root).unwrap();
        let dsp = dir.path().join("dsp.lisp");
        std::fs::write(&dsp, "(param tone @min 0 @max 1)\n(out (* 0.1 tone) 1)").unwrap();
        let name = format!("user:{}/", dir.path().file_name().unwrap().to_str().unwrap());
        let source = lisp_host::load_instrument_source(&name).unwrap();
        let compiled = lisp_host::compile_and_load_instrument(&source, 44_100).unwrap();
        app.swap_track_to_compiled_saved_instrument_sync(
            0, &name, &source, CustomInstrumentRunMode::Instrument, compiled,
        ).unwrap();
        let param_names = |app: &App| -> Vec<String> {
            app.graph.instrument_descriptors[0].params.iter().map(|param| param.name.clone()).collect()
        };
        assert!(!param_names(&app).contains(&"body".to_string()));

        let edited = "(param tone @min 0 @max 1)\n(param body @min 0 @max 1)\n(out (* tone body) 1)";
        std::fs::write(&dsp, edited).unwrap();
        assert_eq!(app.reload_custom_instrument_from_disk(0).unwrap(), name);
        let names = param_names(&app);
        assert!(names.contains(&"tone".to_string()) && names.contains(&"body".to_string()), "{names:?}");
        let engine_id = app.graph.track_engine_ids[0].unwrap();
        assert_eq!(app.editor.engine_registry.get(engine_id).unwrap().source, edited);

        std::fs::write(&dsp, "(this does not compile").unwrap();
        assert!(app.reload_custom_instrument_from_disk(0).is_err());
        assert_eq!(
            app.editor.engine_registry.get(engine_id).unwrap().source, edited,
            "a broken edit keeps the running engine"
        );
    }

    #[test]
    fn empty_track_device_load_undo_redo_preserves_identity_pattern_and_effects() {
        let graph = TestLiveGraph::new("empty-track-device-history");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller().add_empty_track().unwrap();
        let id = app.track_registry.id_at(0).unwrap();
        let pan_id = app.graph.track_node_ids[0].pan_id;
        let effect = app.add_builtin_effect_sync(0, "compressor").unwrap();
        let effect_node = app.state.pattern.effect_chains[0][effect].node_id.load(Ordering::Acquire);
        app.state.pattern.patterns[0].set_step_active(7, true);
        app.state.publish_scheduler_snapshot();

        app.swap_track_to_compiled_saved_instrument_sync(
            0, "empty-test-device", "(out 0)", CustomInstrumentRunMode::Instrument,
            lisp_host::CompileResult {
                manifest: test_instrument_manifest(),
                lib: lisp_host::test_loaded_dgen_lib(),
                lease: None,
            },
        ).unwrap();
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Custom);
        assert!(app.graph.track_engine_ids[0].is_some());
        graph.process_block();
        for _ in 0..2 {
            assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
            assert_empty_track(&app, 0);
            graph.process_block();
            assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
            assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Custom);
            graph.process_block();
        }
        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_empty_track(&app, 0);

        let buffer = crate::instruments::sampler::create_silent_buffer(graph.ptr.0).unwrap();
        app.apply_recorded_instrument_binding_mutation(0, "Load sampler", |app| {
            app.graph_controller().replace_unvoiced_track_with_sampler(0, buffer, 44_100, "sample")
        }).unwrap();
        assert_eq!(app.graph.track_node_ids[0].sampler_ids.len(), MAX_VOICES);
        graph.process_block();
        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_empty_track(&app, 0);
        graph.process_block();
        assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Sampler);
        assert_eq!(app.graph.track_node_ids[0].sampler_ids.len(), MAX_VOICES);
        assert_eq!(app.graph.track_node_ids[0].pan_id, pan_id);
        assert_eq!(app.track_registry.id_at(0), Some(id));
        assert!(app.state.pattern.patterns[0].is_active(7));
        assert_eq!(app.state.pattern.effect_chains[0][effect].node_id.load(Ordering::Acquire), effect_node);
        graph.process_block();
    }

    #[test]
    fn empty_track_sound_container_undo_redo() {
        let graph = TestLiveGraph::new("empty-track-sound-history");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller().add_empty_track().unwrap();
        let id = app.track_registry.id_at(0).unwrap();
        let buffer = crate::instruments::sampler::create_silent_buffer(graph.ptr.0).unwrap();
        let mut slot = topology_test_slot(InstrumentType::Sampler, None);
        slot.sample_id = Some((buffer, "sample".to_string(), 44_100));
        let rack = RackTrackSnapshot::new(vec![slot], crate::sequencer::default_rack_macros());
        app.apply_recorded_instrument_binding_mutation(0, "Load Sound", |app| {
            app.graph_controller().replace_track_instrument_container_with_rack(0, rack, "Sound")
        }).unwrap();
        for _ in 0..2 {
            assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Rack);
            assert_eq!(app.graph.track_node_ids[0].rack_slots.len(), 1);
            graph.process_block();
            assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
            assert_empty_track(&app, 0);
            graph.process_block();
            assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        }
        assert_eq!(app.track_registry.id_at(0), Some(id));
        graph.process_block();
    }

    #[test]
    fn empty_track_failed_device_load_keeps_no_device() {
        let graph = TestLiveGraph::new("empty-track-failed-load");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller().add_empty_track().unwrap();
        let pan_id = app.graph.track_node_ids[0].pan_id;
        let buffer = crate::instruments::sampler::create_silent_buffer(graph.ptr.0).unwrap();
        set_test_graph_build_failure_after(4);
        let error = app.graph_controller()
            .replace_unvoiced_track_with_sampler(0, buffer, 44_100, "sample").unwrap_err();
        assert!(error.contains("injected graph node allocation failure"), "{error}");
        assert_empty_track(&app, 0);
        set_test_graph_build_failure_after(4);
        let error = app.graph_controller().replace_track_with_custom_instrument(
            0, "test", 0, &test_instrument_manifest(), &lisp_host::test_loaded_dgen_lib(),
            CustomInstrumentRunMode::Instrument,
        ).unwrap_err();
        assert!(error.contains("injected graph node allocation failure"), "{error}");
        assert_empty_track(&app, 0);
        assert_eq!(app.graph.track_node_ids[0].pan_id, pan_id);
        graph.process_block();
    }

    #[test]
    fn recorded_sampler_track_creation_undoes_and_redoes_with_stable_identity() {
        let graph = TestLiveGraph::new("track-creation-history-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("seed sampler track");
        let created = app.graph_controller()
            .add_blank_sampler_track()
            .expect("create sampler track");
        let created_id = app.track_registry.id_at(created).expect("created stable id");
        app.commit_created_track(created, "Add sampler track")
            .expect("record creation");

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.tracks.len(), 1);
        assert_eq!(app.track_registry.index_of(created_id), None);

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.tracks.len(), 2);
        assert_eq!(app.track_registry.index_of(created_id), Some(1));
        assert_eq!(
            app.graph.track_instrument_types[1],
            InstrumentType::Sampler
        );
        graph.process_block();
    }

    #[test]
    fn recorded_modulator_track_creation_round_trips() {
        let graph = TestLiveGraph::new("modulator-track-creation-history-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller().add_blank_sampler_track().unwrap();
        let created = app.graph_controller().add_modulator_track().unwrap();
        let created_id = app.track_registry.id_at(created).unwrap();
        app.commit_created_track(created, "Add modulator track").unwrap();

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.track_registry.index_of(created_id), Some(1));
        assert_eq!(app.graph.track_instrument_types[1], InstrumentType::Modulator);
        assert_ne!(app.state.runtime.modulator_lids[1].load(Ordering::Acquire), 0);
        graph.process_block();
    }

    #[test]
    fn recorded_middle_track_deletion_restores_order_identity_and_pattern_lane() {
        let graph = TestLiveGraph::new("track-deletion-history-test");
        let mut app = test_app_with_track_count(&graph, 0);
        for _ in 0..3 {
            app.graph_controller().add_blank_sampler_track()
                .expect("seed sampler track");
        }
        app.tracks[0] = "First".to_string();
        app.tracks[1] = "Deleted".to_string();
        app.tracks[2] = "Last".to_string();
        app.state.pattern.patterns[1].set_step_active(7, true);
        let effect_slot = app.add_builtin_effect_sync(1, "OTT")
            .expect("add retained track effect");
        let compressor_slot = app.add_builtin_effect_sync(0, "compressor")
            .expect("add sidechain compressor");
        let sidechain_param = app.graph.effect_descriptors[0][compressor_slot].params.iter()
            .position(|param| matches!(
                param.host_control,
                Some(crate::effects::HostControl::FxSidechain { .. })
            )).expect("compressor sidechain parameter");
        app.state.pattern.effect_chains[0][compressor_slot]
            .defaults.set(sidechain_param, 2.0);
        app.groups.push(crate::project::ProjectTrackGroup {
            id: 9,
            name: "All tracks".to_string(),
            color: [0.2, 0.3, 0.4],
            collapsed: false,
            members: vec![0, 1, 2],
            bus_id: crate::sequencer::DEFAULT_BUS_A_ID,
            rack: None,
            rack_members: Vec::new(),
        });
        let ids = app.track_registry.ids().to_vec();

        app.delete_track_recorded(1).expect("delete middle track");
        assert_eq!(app.tracks, ["First", "Last"]);
        assert_eq!(app.track_registry.ids(), &[ids[0], ids[2]]);
        assert_eq!(app.groups[0].members, [0, 1]);
        assert_eq!(
            app.state.pattern.effect_chains[0][compressor_slot]
                .defaults.get(sidechain_param).to_bits(),
            1.0f32.to_bits(),
        );

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.tracks, ["First", "Deleted", "Last"]);
        assert_eq!(app.track_registry.ids(), ids.as_slice());
        assert_eq!(app.groups[0].members, [0, 1, 2]);
        assert!(app.state.pattern.patterns[1].is_active(7));
        assert_eq!(app.graph.effect_descriptors[1][effect_slot].name, "OTT");
        assert_ne!(
            app.state.pattern.effect_chains[1][effect_slot]
                .node_id.load(Ordering::Relaxed),
            0,
        );
        assert_eq!(
            app.state.pattern.effect_chains[0][compressor_slot]
                .defaults.get(sidechain_param).to_bits(),
            2.0f32.to_bits(),
        );

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.tracks, ["First", "Last"]);
        assert_eq!(app.track_registry.ids(), &[ids[0], ids[2]]);
        graph.process_block();
    }

    #[test]
    fn recorded_multi_track_deletion_is_descending_atomic_and_restores_group() {
        let graph = TestLiveGraph::new("multi-track-deletion-history-test");
        let mut app = test_app_with_track_count(&graph, 0);
        for _ in 0..4 {
            app.graph_controller().add_blank_sampler_track()
                .expect("seed sampler track");
        }
        app.tracks = vec![
            "First".to_string(),
            "Second".to_string(),
            "Third".to_string(),
            "Fourth".to_string(),
        ];
        app.state.pattern.patterns[1].set_step_active(5, true);
        app.state.pattern.patterns[3].set_step_active(11, true);
        app.add_builtin_effect_sync(3, "OTT").expect("track effect");
        let bus = app.group_tracks_recorded(vec![1, 2, 3]).expect("plain group");
        let group_id = app.groups.iter().find(|group| group.bus_id == bus.0)
            .expect("created group").id;
        let ids = app.track_registry.ids().to_vec();
        let history_before = app.history.undo_len();

        app.delete_tracks_recorded(vec![3, 1]).expect("delete selected tracks");
        assert_eq!(app.tracks, ["First", "Third"]);
        assert_eq!(app.track_registry.ids(), &[ids[0], ids[2]]);
        assert!(app.groups.iter().all(|group| group.id != group_id));
        assert_eq!(app.history.undo_len(), history_before + 1);

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.tracks, ["First", "Second", "Third", "Fourth"]);
        assert_eq!(app.track_registry.ids(), ids.as_slice());
        assert!(app.state.pattern.patterns[1].is_active(5));
        assert!(app.state.pattern.patterns[3].is_active(11));
        assert_eq!(app.graph.effect_descriptors[3][0].name, "OTT");
        assert_eq!(
            app.groups.iter().find(|group| group.id == group_id)
                .expect("group restored").members,
            [1, 2, 3]
        );
        graph.process_block();
    }

    #[test]
    fn recorded_multi_track_deletion_refuses_every_track() {
        let graph = TestLiveGraph::new("multi-track-last-track-guard-test");
        let mut app = test_app_with_track_count(&graph, 0);
        for _ in 0..3 {
            app.graph_controller().add_blank_sampler_track()
                .expect("seed sampler track");
        }
        let ids = app.track_registry.ids().to_vec();
        let history_before = app.history.undo_len();

        let error = app.delete_tracks_recorded(vec![0, 1, 2])
            .expect_err("deleting every track must be refused");
        assert!(error.contains("Cannot delete all remaining tracks"));
        assert_eq!(app.track_registry.ids(), ids.as_slice());
        assert_eq!(app.history.undo_len(), history_before);
    }

    #[test]
    fn recorded_rack_track_deletion_restores_slot_effect_graph() {
        let graph = TestLiveGraph::new("rack-track-deletion-history-test");
        let mut app = test_app_with_track_count(&graph, 0);
        for _ in 0..3 {
            app.graph_controller().add_blank_sampler_track()
                .expect("seed sampler track");
        }
        app.graph_controller().group_track_to_instrument_rack(1)
            .expect("build rack track");
        app.add_builtin_rack_slot_effect_sync(1, 0, "OTT")
            .expect("add rack slot effect");
        let rack_id = app.track_registry.id_at(1).unwrap();

        app.delete_track_recorded(1).expect("delete rack track");
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.track_registry.index_of(rack_id), Some(1));
        assert_eq!(app.graph.track_instrument_types[1], InstrumentType::Rack);
        let rack = app.state.pattern.rack_tracks.lock().unwrap()[1]
            .clone().expect("rack state restored");
        assert_eq!(rack.slots.len(), 1);
        assert_eq!(rack.slots[0].effect_descriptors[0].name, "OTT");
        assert_ne!(rack.slots[0].effect_slots[0].node_id, 0);
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.track_registry.index_of(rack_id), None);
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_instrument_types[1], InstrumentType::Rack);
        assert_eq!(
            app.state.pattern.rack_tracks.lock().unwrap()[1]
                .as_ref().unwrap().slots[0].effect_descriptors[0].name,
            "OTT",
        );
        graph.process_block();
    }

    #[test]
    fn recorded_custom_track_deletion_rebuilds_engine_route_at_original_index() {
        let graph = TestLiveGraph::new("custom-track-deletion-history-test");
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller().add_blank_sampler_track().unwrap();
        let engine_id = app.editor.engine_registry.upsert(EngineDescriptor {
            name: "history-engine".to_string(),
            source: "history-engine.lisp".to_string(),
            manifest: manifest.clone(),
            lib_index: 0,
            shared_runtime: true,
        });
        app.graph_controller().add_custom_track(
            "history-engine",
            engine_id,
            &manifest,
            &lib,
            CustomInstrumentRunMode::Instrument,
        ).expect("add custom track");
        app.editor.instrument_libs.push(lib);
        app.graph_controller().add_blank_sampler_track().unwrap();
        let custom_id = app.track_registry.id_at(1).unwrap();

        app.delete_track_recorded(1).expect("delete custom track");
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.track_registry.index_of(custom_id), Some(1));
        assert_eq!(app.graph.track_instrument_types[1], InstrumentType::Custom);
        assert_eq!(app.graph.track_engine_ids[1], Some(engine_id));
        let engine = app.graph.engine_node_ids[engine_id].as_ref()
            .expect("engine runtime restored");
        assert_eq!(engine.route_gain_ids[1].len(), MAX_VOICES);
        assert!(engine.route_gain_ids[1].iter().all(|route| route[0] > 0 && route[1] > 0));
        graph.process_block();
    }

    #[test]
    fn free_patch_idle_route_stays_closed_while_transport_is_stopped() {
        assert_eq!(free_patch_idle_route_value(2, 2, false), 0.0);
        assert_eq!(free_patch_idle_route_value(1, 2, false), 0.0);
    }

    #[test]
    fn free_patch_idle_route_opens_only_target_track_while_transport_is_playing() {
        assert_eq!(free_patch_idle_route_value(2, 2, true), 1.0);
        assert_eq!(free_patch_idle_route_value(1, 2, true), 0.0);
    }

    #[test]
    fn ensure_custom_engine_runtime_rolls_back_before_runtime_publication() {
        let graph = TestLiveGraph::new("engine-materialization-rollback-test");
        let mut app = test_app(&graph);
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        set_test_graph_build_failure_after(4);

        let error = {
            let _batch = GraphEditBatchGuard::new(graph.ptr.0);
            app.graph_controller()
                .ensure_custom_engine_runtime(0, "test", &manifest, &lib)
                .expect_err("injected engine materialization failure should be returned")
        };
        assert!(error.contains("injected graph node allocation failure"));
        assert_eq!(app.graph.engine_node_ids.len(), 1);
        assert!(app.graph.engine_node_ids[0].is_none());
        assert_eq!(
            app.state.runtime.engine_voice_counts.load(0, Ordering::Acquire),
            0
        );
        for voice in 0..MAX_VOICES {
            assert_eq!(
                app.state.runtime.engine_voice_lids[0][voice].load(Ordering::Acquire),
                0
            );
            assert_eq!(
                app.state.runtime.engine_synth_node_ids[0][voice].load(Ordering::Acquire),
                0
            );
            assert_eq!(
                app.state.runtime.engine_modulator_node_ids[0][voice].load(Ordering::Acquire),
                0
            );
        }

        let created_nodes = take_test_graph_build_node_ids();
        let rolled_back_nodes = take_test_graph_build_rollback_node_ids();
        assert_eq!(created_nodes.len(), 4);
        assert_eq!(
            rolled_back_nodes,
            created_nodes.iter().rev().copied().collect::<Vec<_>>()
        );
        let created_connections = take_test_graph_build_connections();
        assert!(!created_connections.is_empty());
        assert_eq!(
            take_test_graph_build_rollback_connections(),
            created_connections
                .iter()
                .rev()
                .copied()
                .collect::<Vec<_>>()
        );

        for &node_id in &created_nodes {
            assert!(unsafe { crate::audiograph::add_node_to_watchlist(graph.ptr.0, node_id) });
        }
        graph.process_block();
        for node_id in created_nodes {
            let mut state = [0.0_f32; 1];
            let mut state_size = 0;
            assert!(!unsafe {
                crate::audiograph::get_node_state_into(
                    graph.ptr.0,
                    node_id,
                    state.as_mut_ptr().cast(),
                    std::mem::size_of_val(&state),
                    &mut state_size,
                )
            });
            assert_eq!(state_size, 0);
        }
    }

    #[test]
    fn ensure_custom_engine_runtime_publishes_only_complete_voice_pool() {
        let graph = TestLiveGraph::new("engine-materialization-commit-test");
        let mut app = test_app(&graph);
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        begin_test_graph_build_capture();

        {
            let _batch = GraphEditBatchGuard::new(graph.ptr.0);
            app.graph_controller()
                .ensure_custom_engine_runtime(0, "test", &manifest, &lib)
                .expect("engine materialization should succeed");
        }

        let engine = app.graph.engine_node_ids[0]
            .as_ref()
            .expect("complete engine should be published");
        assert_eq!(engine.gatepitch_ids.len(), MAX_VOICES);
        assert_eq!(engine.modulator_ids.len(), MAX_VOICES);
        assert_eq!(engine.synth_ids.len(), MAX_VOICES);
        // The allocatable pool is the dylib's compiled voice count: voices past
        // it would alias the last compiled voice's scratch in the shared image.
        assert_eq!(
            app.state.runtime.engine_voice_counts.load(0, Ordering::Acquire),
            lisp_host::DGEN_INSTRUMENT_VOICES as u32
        );
        for voice in 0..MAX_VOICES {
            assert_eq!(
                app.state.runtime.engine_voice_lids[0][voice].load(Ordering::Acquire),
                engine.gatepitch_ids[voice] as u64
            );
            assert_eq!(
                app.state.runtime.engine_synth_node_ids[0][voice].load(Ordering::Acquire),
                engine.synth_ids[voice] as u32
            );
            assert_eq!(
                app.state.runtime.engine_modulator_node_ids[0][voice].load(Ordering::Acquire),
                engine.modulator_ids[voice] as u32
            );
        }
        assert_eq!(take_test_graph_build_node_ids().len(), MAX_VOICES * 3);
        assert!(take_test_graph_build_rollback_node_ids().is_empty());
        assert!(take_test_graph_build_rollback_connections().is_empty());
        graph.process_block();
    }

    #[test]
    fn swap_custom_track_rebinds_only_the_target_and_collects_unreferenced_runtime() {
        let graph = TestLiveGraph::new("custom-track-swap-test");
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 2);
        install_custom_track_swap_fixture(&mut app, &graph, 2, &manifest, &lib);
        let track_zero_sum = app.graph.track_node_ids[0].voice_sum_id;
        let track_one_slot_before =
            EffectSlotSnapshot::capture(&app.state.pattern.instrument_slots[1]);
        let macro_id = app
            .macro_engine
            .create_macro("swap cleanup", MacroKind::Mapped)
            .expect("macro id");
        app.macro_engine
            .add_mapping(
                macro_id,
                MacroMapping::new_resolved(
                    0,
                    ParamTarget::InstrumentParam {
                        param: "old tone".to_string(),
                        param_id: None,
                    },
                    Some(0),
                    0.0,
                    1.0,
                    MacroCurve::Linear,
                )
                .expect("instrument mapping"),
            )
            .expect("instrument mapping should attach");
        app.macro_engine
            .add_mapping(
                macro_id,
                MacroMapping::new_resolved(
                    0,
                    ParamTarget::EffectParam {
                        slot: 0,
                        effect: "filter".to_string(),
                        param: "enabled".to_string(),
                        param_id: None,
                    },
                    Some(0),
                    0.2,
                    0.8,
                    MacroCurve::Linear,
                )
                .expect("effect mapping"),
            )
            .expect("effect mapping should attach");
        app.macro_engine.set_value(macro_id, 0.5);
        app.state
            .publish_macro_overrides(app.macro_engine.override_snapshot());

        let summary = app
            .graph_controller()
            .swap_custom_track_instrument(
                0,
                "new",
                1,
                &manifest,
                &lib,
                CustomInstrumentRunMode::Instrument,
            )
            .expect("first track should swap to the new engine");
        // The scene pattern + the track-sound carrier (track-sound spec
        // §2.1) both reset with the track.
        assert_eq!(summary.patterns_reset, 2);
        assert_eq!(app.graph.track_engine_ids, vec![Some(1), Some(0)]);
        assert_eq!(app.graph.track_node_ids[0].voice_sum_id, track_zero_sum);
        assert_eq!(
            app.tracks[0], "new",
            "track name should follow the replacement instrument"
        );
        let macro_mappings = &app
            .macro_engine
            .macro_definition(macro_id)
            .expect("macro should survive the swap")
            .mappings;
        assert_eq!(macro_mappings.len(), 1);
        assert!(matches!(
            &macro_mappings[0].target,
            ParamTarget::EffectParam { .. }
        ));
        assert_eq!(
            app.macro_engine
                .override_value(&MacroParamKey::Instrument { track: 0, param: 0 }),
            None
        );
        assert!(app
            .macro_engine
            .override_value(&MacroParamKey::Effect {
                track: 0,
                slot: 0,
                param: 0,
            })
            .is_some_and(|value| (value - 0.5).abs() < 1.0e-6));
        let old_engine = app.graph.engine_node_ids[0]
            .as_ref()
            .expect("shared old engine must remain for track 2");
        assert!(old_engine.route_gain_ids[0].is_empty());
        assert_eq!(old_engine.route_gain_ids[1].len(), MAX_VOICES);
        let new_engine = app.graph.engine_node_ids[1]
            .as_ref()
            .expect("new engine should be materialized");
        assert_eq!(new_engine.route_gain_ids[0].len(), MAX_VOICES);
        assert!(new_engine.route_gain_ids[1].is_empty());
        assert_test_slot_snapshot_eq(
            &EffectSlotSnapshot::capture(&app.state.pattern.instrument_slots[1]),
            &track_one_slot_before,
        );
        assert_eq!(
            app.state.runtime.track_engine_ids[1].load(Ordering::Acquire),
            0
        );

        app.apply_recorded_track_name(1, "Pinned Lead")
            .expect("rename should be recorded");
        app.graph_controller()
            .swap_custom_track_instrument(
                1,
                "new",
                1,
                &manifest,
                &lib,
                CustomInstrumentRunMode::Instrument,
            )
            .expect("second track should swap to the already materialized engine");
        assert_eq!(app.graph.track_engine_ids, vec![Some(1), Some(1)]);
        assert_eq!(app.tracks[1], "Pinned Lead");
        assert!(
            app.graph.engine_node_ids[0].is_none(),
            "unreferenced old graph runtime should be collected"
        );
        let new_engine = app.graph.engine_node_ids[1]
            .as_ref()
            .expect("new engine should remain live");
        assert_eq!(new_engine.route_gain_ids[0].len(), MAX_VOICES);
        assert_eq!(new_engine.route_gain_ids[1].len(), MAX_VOICES);
        graph.process_block();
    }

    #[test]
    fn sampler_track_converts_to_custom_instrument_without_replacing_its_shell() {
        let graph = TestLiveGraph::new("sampler-to-custom-conversion-test");
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("blank sampler track should be created");
        let voice_sum_id = app.graph.track_node_ids[0].voice_sum_id;
        let voice_sum_r_id = app.graph.track_node_ids[0].voice_sum_r_id;
        let sampler_ids = app.graph.track_node_ids[0].sampler_ids.clone();

        let summary = app
            .graph_controller()
            .replace_track_with_custom_instrument(
                0,
                "new",
                0,
                &manifest,
                &lib,
                CustomInstrumentRunMode::Instrument,
            )
            .expect("sampler track should convert to a custom instrument");

        // Scene pattern + track-sound carrier.
        assert_eq!(summary.patterns_reset, 2);
        assert_eq!(app.tracks, vec!["new".to_string()]);
        assert_eq!(
            app.graph.track_instrument_types,
            vec![InstrumentType::Custom]
        );
        assert_eq!(app.graph.track_engine_ids, vec![Some(0)]);
        assert_eq!(app.graph.track_node_ids[0].voice_sum_id, voice_sum_id);
        assert_eq!(app.graph.track_node_ids[0].voice_sum_r_id, voice_sum_r_id);
        assert!(app.graph.track_node_ids[0].sampler_ids.is_empty());
        assert!(app.graph.track_voice_lids[0].is_empty());
        assert_eq!(app.graph.track_buffer_ids[0], -1);
        assert_eq!(app.state.runtime.voice_counts.load(0, Ordering::Acquire), 0);
        assert!(sampler_ids
            .iter()
            .all(|node_id| { !app.graph.track_node_ids[0].sampler_ids.contains(node_id) }));
        let engine = app.graph.engine_node_ids[0]
            .as_ref()
            .expect("new custom engine should remain live");
        assert_eq!(engine.route_gain_ids[0].len(), MAX_VOICES);
        assert_eq!(
            app.state.export_pattern_repository()[0].sample_ids[0],
            (-1, String::new(), 44_100)
        );
        graph.process_block();
    }

    #[test]
    fn grouping_sampler_track_moves_insert_chain_into_rack_slot_without_replacing_shell() {
        let graph = TestLiveGraph::new("sampler-group-to-rack-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("blank sampler track should be created");
        let voice_sum_id = app.graph.track_node_ids[0].voice_sum_id;
        let voice_sum_r_id = app.graph.track_node_ids[0].voice_sum_r_id;
        let pan_id = app.graph.track_node_ids[0].pan_id;
        let delay_id = app.graph.track_node_ids[0].delay_id;
        let effect_slot = app
            .add_builtin_effect_sync(0, "OTT")
            .expect("OTT should be inserted on the flat track");
        let effect_node = app.state.pattern.effect_chains[0][effect_slot]
            .node_id
            .load(Ordering::Relaxed);
        assert_ne!(effect_node, 0);

        app.graph_controller()
            .group_track_to_instrument_rack(0)
            .expect("flat sampler should group to a one-slot rack");

        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Rack);
        assert_eq!(app.graph.track_node_ids[0].voice_sum_id, voice_sum_id);
        assert_eq!(app.graph.track_node_ids[0].voice_sum_r_id, voice_sum_r_id);
        assert_eq!(app.graph.track_node_ids[0].pan_id, pan_id);
        assert_eq!(app.graph.track_node_ids[0].delay_id, delay_id);
        assert_eq!(app.graph.track_node_ids[0].rack_slots.len(), 1);
        assert_eq!(
            app.state.pattern.effect_chains[0][effect_slot]
                .node_id
                .load(Ordering::Relaxed),
            0,
            "track-level insert chain should be empty after grouping"
        );
        let rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state should be published");
        assert_eq!(rack.slots.len(), 1);
        assert_eq!(rack.slots[0].effect_slots[effect_slot].node_id, effect_node);
        assert_eq!(rack.slots[0].effect_descriptors[effect_slot].name, "OTT");
        graph.process_block();
    }

    #[test]
    fn grouping_sampler_track_is_undoable_with_its_insert_chain() {
        let graph = TestLiveGraph::new("sampler-group-to-rack-history-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("blank sampler track should be created");
        app.tracks[0] = "Original".to_string();
        let effect_slot = app
            .add_builtin_effect_sync(0, "OTT")
            .expect("OTT should be inserted on the flat track");
        app.state.pattern.effect_chains[0][effect_slot]
            .defaults
            .set(0, 0.63);

        app.group_track_to_instrument_rack_recorded(0)
            .expect("grouping should enter history");

        assert_eq!(app.history.undo_len(), 1);
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Rack);
        let grouped = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("grouped rack state");
        assert_eq!(grouped.slots[0].effect_descriptors[effect_slot].name, "OTT");
        assert_eq!(grouped.slots[0].effect_slots[effect_slot].defaults[0], 0.63);

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Sampler);
        assert_eq!(app.tracks[0], "Original");
        assert!(app.state.pattern.rack_tracks.lock().unwrap()[0].is_none());
        assert_eq!(app.graph.effect_descriptors[0][effect_slot].name, "OTT");
        assert_ne!(
            app.state.pattern.effect_chains[0][effect_slot]
                .node_id
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(
            app.state.pattern.effect_chains[0][effect_slot]
                .defaults
                .get(0),
            0.63
        );

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Rack);
        let regrouped = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("regrouped rack state");
        assert_eq!(regrouped.slots[0].effect_descriptors[effect_slot].name, "OTT");
        assert_eq!(regrouped.slots[0].effect_slots[effect_slot].defaults[0], 0.63);
        graph.process_block();
    }

    #[test]
    fn rack_rebuild_defers_old_sampler_nodes_until_forced_reap() {
        let graph = TestLiveGraph::new("rack-deferred-sampler-teardown-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("blank sampler track should be created");
        app.graph_controller()
            .group_track_to_instrument_rack(0)
            .expect("flat sampler should group to a rack");

        let old_sampler_id = app.graph.track_node_ids[0].rack_slots[0].sampler_ids[0];
        assert!(unsafe { crate::audiograph::add_node_to_watchlist(graph.ptr.0, old_sampler_id) });
        graph.process_block();
        let mut sampler_state = vec![0.0_f32; crate::instruments::sampler::SAMPLER_STATE_SIZE];
        let mut state_size = 0;
        assert!(unsafe {
            crate::audiograph::get_node_state_into(
                graph.ptr.0,
                old_sampler_id,
                sampler_state.as_mut_ptr().cast(),
                sampler_state.len() * std::mem::size_of::<f32>(),
                &mut state_size,
            )
        });

        let mut rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state should exist");
        rack.slots.push(rack.slots[0].clone());
        app.graph_controller()
            .rebuild_rack_slot_graph(0, &mut rack)
            .expect("rack topology should rebuild");
        assert_eq!(app.graph.deferred_rack_teardowns.len(), 1);
        assert_ne!(
            app.graph.track_node_ids[0].rack_slots[0].sampler_ids[0],
            old_sampler_id
        );

        graph.process_block();
        state_size = 0;
        assert!(unsafe {
            crate::audiograph::get_node_state_into(
                graph.ptr.0,
                old_sampler_id,
                sampler_state.as_mut_ptr().cast(),
                sampler_state.len() * std::mem::size_of::<f32>(),
                &mut state_size,
            )
        });

        app.graph_controller().force_reap_all_rack_teardowns();
        assert!(app.graph.deferred_rack_teardowns.is_empty());
        graph.process_block();
        state_size = 0;
        assert!(!unsafe {
            crate::audiograph::get_node_state_into(
                graph.ptr.0,
                old_sampler_id,
                sampler_state.as_mut_ptr().cast(),
                sampler_state.len() * std::mem::size_of::<f32>(),
                &mut state_size,
            )
        });
        assert_eq!(state_size, 0);
    }

    #[test]
    fn adding_sampler_rack_slot_refreshes_live_topology_signature() {
        let graph = TestLiveGraph::new("rack-append-signature-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample.to_path_buf()])
            .expect("one-slot rack should load");
        app.apply_recorded_rack_slot_add(0, "Add rack sample", |app| {
            app.graph_controller().add_sampler_slot_to_rack(0, sample)
        })
            .expect("second sampler slot should append");

        let rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state should remain published");
        assert_eq!(rack.slots.len(), 2);
        assert_eq!(
            app.graph.track_node_ids[0].rack_signature,
            Some(rack_topology_signature(&rack))
        );
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.state.pattern.rack_tracks.lock().unwrap()[0]
                .as_ref()
                .unwrap()
                .slots
                .len(),
            1
        );
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.state.pattern.rack_tracks.lock().unwrap()[0]
                .as_ref()
                .unwrap()
                .slots
                .len(),
            2
        );
        graph.process_block();
    }

    fn assert_published_epochs_are_live(app: &App, context: &str) {
        let snapshot = app.state.latest_scheduler_snapshot();
        assert_eq!(
            snapshot.transport.pattern_epoch,
            app.state.transport.pattern_epoch.load(Ordering::Relaxed),
            "{context} published a stale pattern epoch; the audio callback drops every event stamped with it, silencing all tracks"
        );
        assert_eq!(
            snapshot.transport.topology_epoch,
            app.state.transport.topology_epoch.load(Ordering::Relaxed),
            "{context} published a stale topology epoch"
        );
    }

    fn assert_event_compatible_topology_publish(
        app: &App,
        pattern_epoch_before: u64,
        topology_epoch_before: u64,
        context: &str,
    ) {
        let snapshot = app.state.latest_scheduler_snapshot();
        assert_eq!(snapshot.transport.pattern_epoch, pattern_epoch_before, "{context}");
        assert_eq!(snapshot.transport.topology_epoch, topology_epoch_before + 1, "{context}");
        assert_published_epochs_are_live(app, context);
    }

    #[test]
    fn mixed_track_additions_publish_one_additive_topology_without_pattern_epoch_churn() {
        let graph = TestLiveGraph::new("additive-track-topology-publish-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.state.transport.playing.store(true, Ordering::Relaxed);
        app.state.publish_scheduler_snapshot();

        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let engine_id = app.editor.engine_registry.upsert(EngineDescriptor {
            name: "additive-custom".to_string(),
            source: "additive-custom.lisp".to_string(),
            manifest: manifest.clone(),
            lib_index: 0,
            shared_runtime: true,
        });

        for add in 0..3 {
            let kind = match add {
                0 => "custom instrument",
                1 => "rack",
                2 => "sampler",
                _ => unreachable!(),
            };
            let pattern_epoch_before = app.state.transport.pattern_epoch.load(Ordering::Relaxed);
            let topology_epoch_before = app.state.transport.topology_epoch.load(Ordering::Relaxed);
            match add {
                0 => {
                    app.graph_controller()
                        .add_custom_track(
                            "additive-custom",
                            engine_id,
                            &manifest,
                            &lib,
                            CustomInstrumentRunMode::Instrument,
                        )
                        .expect("custom track should append");
                }
                1 => {
                    app.graph_controller()
                        .add_empty_layer_rack_track()
                        .expect("rack track should append");
                }
                2 => {
                    app.graph_controller()
                        .add_blank_sampler_track()
                        .expect("sampler track should append");
                }
                _ => unreachable!(),
            }
            let snapshot = app.state.latest_scheduler_snapshot();
            assert_eq!(snapshot.transport.num_tracks, app.tracks.len(), "{kind}");
            assert_eq!(
                snapshot.transport.pattern_epoch, pattern_epoch_before,
                "{kind} invalidated events already queued for existing tracks"
            );
            assert_eq!(
                snapshot.transport.topology_epoch,
                topology_epoch_before + 1,
                "{kind} did not publish exactly one topology revision"
            );
            assert_published_epochs_are_live(&app, kind);
        }
        graph.process_block();
    }

    #[test]
    fn rack_slot_edits_preserve_queued_event_epochs() {
        let graph = TestLiveGraph::new("rack-slot-epoch-publish-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample.to_path_buf()])
            .expect("one-slot rack should load");
        app.state.transport.playing.store(true, Ordering::Relaxed);
        app.state.publish_scheduler_snapshot();

        let mut pattern_epoch_before = app.state.transport.pattern_epoch.load(Ordering::Relaxed);
        let mut topology_epoch_before = app.state.transport.topology_epoch.load(Ordering::Relaxed);
        app.apply_recorded_rack_slot_add(0, "Add rack sample", |app| {
            app.graph_controller().add_sampler_slot_to_rack(0, sample)
        })
        .expect("second sampler slot should append");
        assert_event_compatible_topology_publish(
            &app,
            pattern_epoch_before,
            topology_epoch_before,
            "rack slot append",
        );

        // The drag-drop audition path: dropping a sample onto an occupied
        // rack slot replaces that layer's source.
        pattern_epoch_before = app.state.transport.pattern_epoch.load(Ordering::Relaxed);
        topology_epoch_before = app.state.transport.topology_epoch.load(Ordering::Relaxed);
        app.apply_recorded_rack_slot_source_replacement(
            0,
            1,
            "Replace rack sample",
            |app| {
                app.graph_controller()
                    .replace_rack_slot_with_sampler(0, 1, sample)
            },
        )
        .expect("rack slot should take the dropped sample");
        assert_event_compatible_topology_publish(
            &app,
            pattern_epoch_before,
            topology_epoch_before,
            "rack slot sample replacement",
        );

        pattern_epoch_before = app.state.transport.pattern_epoch.load(Ordering::Relaxed);
        topology_epoch_before = app.state.transport.topology_epoch.load(Ordering::Relaxed);
        app.graph_controller()
            .delete_rack_slot(0, 1)
            .expect("rack slot should delete cleanly");
        assert_event_compatible_topology_publish(
            &app,
            pattern_epoch_before,
            topology_epoch_before,
            "rack slot delete",
        );

        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let engine_id = app.editor.engine_registry.upsert(EngineDescriptor {
            name: "rack-append-custom".to_string(),
            source: "rack-append-custom.lisp".to_string(),
            manifest: manifest.clone(),
            lib_index: 0,
            shared_runtime: true,
        });
        pattern_epoch_before = app.state.transport.pattern_epoch.load(Ordering::Relaxed);
        topology_epoch_before = app.state.transport.topology_epoch.load(Ordering::Relaxed);
        app.graph_controller()
            .add_custom_slot_to_rack(
                0,
                "rack-append-custom",
                engine_id,
                &manifest,
                &lib,
                CustomInstrumentRunMode::Instrument,
            )
            .expect("custom rack slot should append");
        assert_event_compatible_topology_publish(
            &app,
            pattern_epoch_before,
            topology_epoch_before,
            "custom rack slot append",
        );
        graph.process_block();
    }

    #[test]
    fn same_engine_rack_rebuild_replaces_only_the_rack_route_generation() {
        let graph = TestLiveGraph::new("rack-deferred-engine-route-test");
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 0);
        let engine_id = app.editor.engine_registry.upsert(EngineDescriptor {
            name: "deferred-engine".to_string(),
            source: "deferred-engine.lisp".to_string(),
            manifest: manifest.clone(),
            lib_index: 0,
            shared_runtime: true,
        });
        app.graph_controller()
            .add_custom_track(
                "deferred-engine",
                engine_id,
                &manifest,
                &lib,
                CustomInstrumentRunMode::Instrument,
            )
            .expect("custom track should be created");
        app.editor.instrument_libs.push(lib);
        app.graph_controller()
            .group_track_to_instrument_rack(0)
            .expect("custom track should group to a rack");

        let route_idx = rack_slot_pool_index(0, 0).expect("rack route identity");
        let old_routes = app.graph.engine_node_ids[engine_id]
            .as_ref()
            .expect("engine runtime should exist")
            .route_gain_ids[route_idx]
            .clone();
        let mut rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state should exist");
        rack.slots[0].instrument_run_mode = CustomInstrumentRunMode::FreePatch;
        app.graph_controller()
            .rebuild_rack_slot_graph(0, &mut rack)
            .expect("changed rack topology should rebuild");

        assert_eq!(app.graph.deferred_rack_teardowns.len(), 1);
        let reused_routes = app.graph.engine_node_ids[engine_id]
            .as_ref()
            .expect("engine runtime should remain live")
            .route_gain_ids[route_idx]
            .clone();
        assert_ne!(reused_routes, old_routes);
        assert_eq!(app.graph.deferred_rack_teardowns[0].engine_routes.len(), 1);
        assert_eq!(
            lisp_host::get_dgen_engine_enabled_voices(engine_id),
            1,
            "a reused live engine must not be retired"
        );

        app.graph_controller().force_reap_all_rack_teardowns();
        graph.process_block();
        assert!(app.graph.engine_node_ids[engine_id].is_some());
        assert_eq!(
            app.graph.engine_node_ids[engine_id]
                .as_ref()
                .expect("replacement engine runtime should survive")
                .route_gain_ids[route_idx],
            reused_routes
        );
    }

    #[test]
    fn flat_track_and_rack_slot_share_one_custom_engine_with_distinct_routes() {
        let graph = TestLiveGraph::new("shared-flat-and-rack-engine-test");
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 0);
        let engine_id = app.editor.engine_registry.upsert(EngineDescriptor {
            name: "shared-engine".to_string(),
            source: "shared-engine.lisp".to_string(),
            manifest: manifest.clone(),
            lib_index: 0,
            shared_runtime: true,
        });
        app.editor
            .instrument_libs
            .push(lisp_host::test_loaded_dgen_lib());
        app.graph_controller()
            .add_custom_track(
                "shared-engine",
                engine_id,
                &manifest,
                &lib,
                CustomInstrumentRunMode::Instrument,
            )
            .expect("flat custom track should be created");
        let rack_track = app
            .graph_controller()
            .add_empty_layer_rack_track()
            .expect("rack track should be created");
        app.graph_controller()
            .add_custom_slot_to_rack(
                rack_track,
                "shared-engine",
                engine_id,
                &manifest,
                &lib,
                CustomInstrumentRunMode::Instrument,
            )
            .expect("rack slot should consume the existing engine");
        app.apply_recorded_rack_slot_add(rack_track, "Add rack instrument", |app| {
            app.graph_controller().add_custom_slot_to_rack(
                rack_track,
                "shared-engine",
                engine_id,
                &manifest,
                &lib,
                CustomInstrumentRunMode::Instrument,
            )
        })
            .expect("a second rack slot should also consume the existing engine");

        let rack_route = rack_slot_pool_index(rack_track, 0).expect("rack route identity");
        let second_rack_route =
            rack_slot_pool_index(rack_track, 1).expect("second rack route identity");
        let engine = app.graph.engine_node_ids[engine_id]
            .as_ref()
            .expect("shared engine runtime should exist");
        assert_eq!(engine.route_gain_ids[0].len(), MAX_VOICES);
        assert_eq!(engine.route_gain_ids[rack_route].len(), MAX_VOICES);
        assert_eq!(engine.route_gain_ids[second_rack_route].len(), MAX_VOICES);
        assert_eq!(
            app.state.runtime.rack_engine_route_engine_ids[rack_route].load(Ordering::Acquire),
            engine_id as u32
        );
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.state.pattern.rack_tracks.lock().unwrap()[rack_track]
                .as_ref()
                .unwrap()
                .slots
                .len(),
            1
        );
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.state.pattern.rack_tracks.lock().unwrap()[rack_track]
                .as_ref()
                .unwrap()
                .slots
                .len(),
            2
        );
        assert_eq!(
            app.graph
                .engine_node_ids
                .iter()
                .filter(|engine| engine.is_some())
                .count(),
            1,
            "rack routing must not create a second DSP engine"
        );
        graph.process_block();
    }

    #[test]
    fn rack_custom_source_replacement_replays_retained_engines() {
        let graph = TestLiveGraph::new("rack-custom-source-history-test");
        let manifest = test_instrument_manifest();
        let first_lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 0);
        for (index, name) in ["first", "second"].into_iter().enumerate() {
            let engine_id = app.editor.engine_registry.upsert(EngineDescriptor {
                name: name.to_string(),
                source: format!("{name}.lisp"),
                manifest: manifest.clone(),
                lib_index: index,
                shared_runtime: true,
            });
            assert_eq!(engine_id, index);
            app.editor
                .instrument_libs
                .push(lisp_host::test_loaded_dgen_lib());
        }
        let rack_track = app
            .graph_controller()
            .add_empty_layer_rack_track()
            .unwrap();
        app.graph_controller()
            .add_custom_slot_to_rack(
                rack_track,
                "first",
                0,
                &manifest,
                &first_lib,
                CustomInstrumentRunMode::Instrument,
            )
            .unwrap();

        app.apply_recorded_rack_slot_source_replacement(
            rack_track,
            0,
            "Replace rack instrument",
            |app| {
                app.graph_controller().replace_rack_slot_with_custom(
                    rack_track,
                    0,
                    "second",
                    1,
                    &manifest,
                    CustomInstrumentRunMode::Instrument,
                )
            },
        )
        .unwrap();
        assert_eq!(
            app.state.pattern.rack_tracks.lock().unwrap()[rack_track]
                .as_ref()
                .unwrap()
                .slots[0]
                .track_sound_state
                .engine_id,
            Some(1)
        );
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.state.pattern.rack_tracks.lock().unwrap()[rack_track]
                .as_ref()
                .unwrap()
                .slots[0]
                .track_sound_state
                .engine_id,
            Some(0)
        );
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.state.pattern.rack_tracks.lock().unwrap()[rack_track]
                .as_ref()
                .unwrap()
                .slots[0]
                .track_sound_state
                .engine_id,
            Some(1)
        );
        graph.process_block();
    }

    #[test]
    fn rack_teardown_queue_is_bounded_and_reaps_due_generations() {
        let graph = TestLiveGraph::new("rack-deferred-queue-test");
        let mut app = test_app_with_track_count(&graph, 0);
        for track_idx in 0..=MAX_DEFERRED_RACK_TEARDOWNS {
            app.graph_controller()
                .enqueue_deferred_rack_teardown(DeferredRackTeardown {
                    slots: Vec::new(),
                    engine_routes: Vec::new(),
                    track_idx,
                    due_at: Instant::now() + RACK_TEARDOWN_TAIL,
                });
        }
        app.graph_controller().reap_excess_rack_teardowns();
        assert_eq!(
            app.graph.deferred_rack_teardowns.len(),
            MAX_DEFERRED_RACK_TEARDOWNS
        );
        assert_eq!(app.graph.deferred_rack_teardowns[0].track_idx, 1);

        for teardown in &mut app.graph.deferred_rack_teardowns {
            teardown.due_at = Instant::now();
        }
        app.graph_controller().reap_due_rack_teardowns();
        assert!(app.graph.deferred_rack_teardowns.is_empty());
    }

    #[test]
    fn grouping_custom_track_preserves_instrument_engine_state_and_insert_fx() {
        let graph = TestLiveGraph::new("custom-group-to-rack-test");
        let mut manifest = test_instrument_manifest();
        manifest.params.push(crate::lisp_host::DGenParam {
            name: "tone".to_string(),
            display_name: "tone".to_string(),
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
        });
        let lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 0);
        let engine_id = app.editor.engine_registry.upsert(EngineDescriptor {
            name: "test-synth".to_string(),
            source: "test-synth.lisp".to_string(),
            manifest: manifest.clone(),
            lib_index: 0,
            shared_runtime: true,
        });
        app.graph_controller()
            .add_custom_track(
                "test-synth",
                engine_id,
                &manifest,
                &lib,
                CustomInstrumentRunMode::Instrument,
            )
            .expect("custom track should be created");
        let effect_slot = app
            .add_builtin_effect_sync(0, "OTT")
            .expect("custom track should accept OTT");
        app.state.pattern.instrument_slots[0].defaults.set(0, 0.73);
        app.state.pattern.effect_chains[0][effect_slot]
            .defaults
            .set(0, 0.63);
        let instrument_before = EffectSlotSnapshot::capture(&app.state.pattern.instrument_slots[0]);
        let effect_node = app.state.pattern.effect_chains[0][effect_slot]
            .node_id
            .load(Ordering::Relaxed);
        let engine_routes_before = app.graph.engine_node_ids[engine_id]
            .as_ref()
            .expect("custom engine runtime")
            .route_gain_ids[0]
            .clone();

        app.graph_controller()
            .group_track_to_instrument_rack(0)
            .expect("custom track should group without losing its instrument");

        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Rack);
        assert_eq!(app.graph.track_engine_ids[0], None);
        assert_eq!(
            app.graph.track_node_ids[0].rack_slots[0].engine_id,
            Some(engine_id)
        );
        let rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state should be published");
        assert_eq!(rack.slots.len(), 1);
        assert_eq!(rack.slots[0].instrument_type, InstrumentType::Custom);
        assert_eq!(rack.slots[0].track_sound_state.engine_id, Some(engine_id));
        assert_eq!(
            rack.slots[0].instrument_slot.node_id,
            instrument_before.node_id
        );
        assert_eq!(rack.slots[0].instrument_slot.defaults[0], 0.73);
        assert_eq!(rack.slots[0].effect_slots[effect_slot].node_id, effect_node);
        assert_eq!(rack.slots[0].effect_descriptors[effect_slot].name, "OTT");
        let stored_patterns = app.state.export_pattern_repository();
        assert!(stored_patterns.iter().all(|pattern| {
            pattern
                .rack_tracks
                .first()
                .and_then(Option::as_ref)
                .and_then(|rack| rack.slots.first())
                .is_some_and(|slot| {
                    slot.instrument_type == InstrumentType::Custom
                        && slot.track_sound_state.engine_id == Some(engine_id)
                })
        }));
        let stored_slot = &stored_patterns[0].rack_tracks[0]
            .as_ref()
            .expect("stored rack")
            .slots[0];
        assert_eq!(stored_slot.instrument_slot.defaults[0], 0.73);
        assert_eq!(stored_slot.effect_slots[effect_slot].defaults[0], 0.63);
        let rack_route = rack_slot_pool_index(0, 0).expect("rack route identity");
        assert_eq!(
            app.graph.engine_node_ids[engine_id]
                .as_ref()
                .expect("custom engine should remain live")
                .route_gain_ids[rack_route],
            engine_routes_before,
            "grouping should move the existing engine route instead of rebuilding it"
        );
        assert!(app.graph.engine_node_ids[engine_id]
            .as_ref()
            .expect("custom engine should remain live")
            .route_gain_ids[0]
            .is_empty());
        assert!(app
            .rack_slot_instrument_descriptor(&rack.slots[0])
            .is_some());
        graph.process_block();
    }

    #[test]
    fn replacing_expanded_rack_instrument_preserves_slot_fx_and_defers_old_engine() {
        let graph = TestLiveGraph::new("rack-slot-instrument-replacement-test");
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 0);
        let engine_id = app.editor.engine_registry.upsert(EngineDescriptor {
            name: "test-synth".to_string(),
            source: "test-synth.lisp".to_string(),
            manifest: manifest.clone(),
            lib_index: 0,
            shared_runtime: true,
        });
        app.editor
            .instrument_libs
            .push(lisp_host::test_loaded_dgen_lib());
        app.graph_controller()
            .add_custom_track(
                "test-synth",
                engine_id,
                &manifest,
                &lib,
                CustomInstrumentRunMode::Instrument,
            )
            .expect("custom track should be created");
        app.graph_controller()
            .group_track_to_instrument_rack(0)
            .expect("custom track should group");
        let effect_slot = app
            .add_builtin_rack_slot_effect_sync(0, 0, "OTT")
            .expect("rack slot should accept OTT");
        let effect_node = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .as_ref()
            .expect("rack state")
            .slots[0]
            .effect_slots[effect_slot]
            .node_id;
        let old_slot_pan_id = app.graph.track_node_ids[0].rack_slots[0].slot_pan_id;

        app.apply_recorded_rack_slot_source_replacement(
            0,
            0,
            "Replace rack sample",
            |app| app.graph_controller().replace_rack_slot_with_sampler(
                0,
                0,
                Path::new("../../content/impulses/lexicon-300-rich-plate.wav"),
            ),
        )
            .expect("expanded rack instrument should be replaceable");

        let rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state should remain published");
        assert_eq!(rack.slots.len(), 1, "replacement must not append a layer");
        assert_eq!(rack.slots[0].instrument_type, InstrumentType::Sampler);
        assert_eq!(rack.slots[0].effect_slots[effect_slot].node_id, effect_node);
        assert_eq!(rack.slots[0].effect_descriptors[effect_slot].name, "OTT");
        assert_eq!(app.graph.track_node_ids[0].rack_slots.len(), 1);
        assert_eq!(app.graph.track_node_ids[0].rack_slots[0].engine_id, None);
        assert!(
            app.graph.engine_node_ids[engine_id].is_some(),
            "the replaced instrument runtime must survive for the release tail"
        );
        assert_eq!(
            lisp_host::get_dgen_engine_enabled_voices(engine_id),
            0,
            "an unreferenced deferred engine must stop consuming DSP"
        );
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let undone = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .unwrap();
        assert_eq!(undone.slots[0].instrument_type, InstrumentType::Custom);
        assert_eq!(undone.slots[0].effect_slots[effect_slot].node_id, effect_node);
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let redone = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .unwrap();
        assert_eq!(redone.slots[0].instrument_type, InstrumentType::Sampler);
        assert_eq!(redone.slots[0].effect_slots[effect_slot].node_id, effect_node);
        graph.process_block();
        let mut old_panner_state =
            vec![0.0_f32; crate::effects::stereo_panner::STEREO_PANNER_STATE_SIZE];
        let mut old_panner_state_size = 0;
        assert!(unsafe {
            crate::audiograph::get_node_state_into(
                graph.ptr.0,
                old_slot_pan_id,
                old_panner_state.as_mut_ptr().cast(),
                old_panner_state.len() * std::mem::size_of::<f32>(),
                &mut old_panner_state_size,
            )
        });
        assert_eq!(
            old_panner_state[crate::effects::stereo_panner::STEREO_PANNER_PARAM_MUTE as usize],
            1.0,
            "the outgoing custom slot must stop carrying future shared-engine audio"
        );
        app.graph_controller().force_reap_all_rack_teardowns();
        graph.process_block();
        assert!(
            app.graph.engine_node_ids[engine_id].is_none(),
            "the replaced instrument runtime should retire when its tail is reaped"
        );
    }

    #[test]
    fn rack_preset_save_load_and_sound_promotion_preserve_slot_fx() {
        let graph = TestLiveGraph::new("rack-preset-promotion-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample.to_path_buf()])
            .expect("rack sample should load");
        app.add_builtin_rack_slot_effect_sync(0, 0, "OTT")
            .expect("rack slot should accept OTT");
        let preset_name = format!("rack-preset-test-{}", std::process::id());
        let preset_path = app
            .save_rack_preset(0, &preset_name, true)
            .expect("rack preset should save");
        let _preset_guard = TestProjectFile(preset_path);

        app.delete_rack_slot_effect_slot(0, 0, 0)
            .expect("live rack effect should be removable");
        app.load_rack_preset_onto_track(0, &preset_name)
            .expect("rack preset should restore");
        let restored = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("restored rack state");
        assert_eq!(restored.slots[0].effect_descriptors[0].name, "OTT");
        assert_ne!(restored.slots[0].effect_slots[0].node_id, 0);

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let undone = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone().expect("pre-preset rack state should be restored");
        assert_eq!(undone.slots[0].effect_slots[0].node_id, 0);
        assert_eq!(undone.slots[0].custom_effect_names[0], None);

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let redone = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone().expect("rack preset should be restored on redo");
        assert_eq!(redone.slots[0].effect_descriptors[0].name, "OTT");
        assert_ne!(redone.slots[0].effect_slots[0].node_id, 0);

        let sound_path = app
            .promote_preset_to_sound(0, &preset_name)
            .expect("rack preset should promote to Sound");
        let _sound_guard = TestProjectFile(sound_path.clone());
        let sound = crate::project::load_sound_preset(&sound_path)
            .expect("promoted Sound should be readable");
        assert_eq!(
            sound.rack.slots[0].custom_effects[0].as_deref(),
            Some("builtin:OTT")
        );
        graph.process_block();
    }

    /// eseq-zck: a DGenLisp-hosted builtin (Filter Table) in a rack-slot
    /// chain used to be saved under its bare name, indistinguishable from a
    /// saved custom effect, so the preset failed to reload. Both builtin
    /// families must round-trip, and a pre-fix file with the bare name must
    /// still load.
    #[test]
    fn rack_preset_round_trips_dgen_hosted_builtins() {
        let graph = TestLiveGraph::new("rack-preset-dgen-builtin-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample.to_path_buf()])
            .expect("rack sample should load");
        app.add_builtin_rack_slot_effect_sync(0, 0, crate::effects::filter_table::NAME)
            .expect("rack slot should accept Filter Table");
        app.add_builtin_rack_slot_effect_sync(0, 0, "OTT")
            .expect("rack slot should accept OTT");

        let live = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("live rack state");
        assert_eq!(
            live.slots[0].custom_effect_names[0].as_deref(),
            Some("builtin:Filter Table"),
            "a DGenLisp builtin must be qualified in live rack-slot state"
        );

        let preset_name = format!("rack-dgen-builtin-test-{}", std::process::id());
        let preset_path = app
            .save_rack_preset(0, &preset_name, true)
            .expect("rack preset should save");
        let _preset_guard = TestProjectFile(preset_path);
        let sound_path = app
            .promote_preset_to_sound(0, &preset_name)
            .expect("rack preset should promote to Sound");
        let _sound_guard = TestProjectFile(sound_path.clone());
        let sound = crate::project::load_sound_preset(&sound_path)
            .expect("promoted Sound should be readable");
        assert_eq!(
            sound.rack.slots[0].custom_effects[0].as_deref(),
            Some("builtin:Filter Table")
        );
        assert_eq!(
            sound.rack.slots[0].custom_effects[1].as_deref(),
            Some("builtin:OTT")
        );
        let live_params = live.slots[0].effect_slots[0].num_params;
        assert_eq!(
            sound.rack.slots[0].effect_slots[0].num_params, live_params,
            "the saved param table must match the live descriptor"
        );

        app.delete_rack_slot_effect_slot(0, 0, 1)
            .expect("live rack effect should be removable");
        app.delete_rack_slot_effect_slot(0, 0, 0)
            .expect("live rack effect should be removable");
        app.load_rack_preset_onto_track(0, &preset_name)
            .expect("rack preset should restore");
        let restored = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("restored rack state");
        assert_eq!(
            restored.slots[0].effect_descriptors[0].name,
            crate::effects::filter_table::NAME
        );
        assert_eq!(restored.slots[0].effect_descriptors[1].name, "OTT");
        assert_ne!(restored.slots[0].effect_slots[0].node_id, 0);
        assert_ne!(restored.slots[0].effect_slots[1].node_id, 0);

        // A file written before the fix stores the bare name; it must still
        // resolve to the builtin rather than a missing custom effect.
        let mut legacy = crate::project::load_rack_preset(&preset_name)
            .expect("rack preset should be readable");
        legacy.rack.slots[0].custom_effects[0] =
            Some(crate::effects::filter_table::NAME.to_string());
        let legacy_name = format!("{preset_name}-legacy");
        let legacy_path =
            crate::project::save_rack_preset(&legacy_name, &legacy).expect("legacy preset write");
        let _legacy_guard = TestProjectFile(legacy_path);
        app.load_rack_preset_onto_track(0, &legacy_name)
            .expect("a pre-fix rack preset must still load");
        let repaired = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("repaired rack state");
        assert_eq!(
            repaired.slots[0].effect_descriptors[0].name,
            crate::effects::filter_table::NAME
        );
        assert_ne!(repaired.slots[0].effect_slots[0].node_id, 0);
        graph.process_block();
    }

    #[test]
    fn deleting_rack_slot_with_fx_removes_chain_state_and_lease_host() {
        let graph = TestLiveGraph::new("delete-rack-slot-fx-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample.to_path_buf()])
            .expect("rack sample should load");
        app.add_builtin_rack_slot_effect_sync(0, 0, "OTT")
            .expect("rack slot should accept OTT");
        assert!(app
            .editor
            .effect_chain_leases
            .contains_host(FxChainLocator::RackSlot { track: 0, slot: 0 }));

        app.graph_controller()
            .delete_rack_slot(0, 0)
            .expect("rack slot with FX should delete cleanly");

        let rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack container should remain");
        assert!(rack.slots.is_empty());
        assert!(app.graph.track_node_ids[0].rack_slots.is_empty());
        assert!(!app
            .editor
            .effect_chain_leases
            .contains_host(FxChainLocator::RackSlot { track: 0, slot: 0 }));
        graph.process_block();
    }

    /// eseq-u2h: effect-authoring previews compile out of a draft temp dir
    /// under a name the effects library has never seen. The recorded apply
    /// used to re-read the source from the library by name and surfaced a
    /// bare "No such file or directory (os error 2)" in the patch editor;
    /// the session now hands the compiled source over explicitly.
    #[test]
    fn draft_effect_recorded_apply_never_reads_the_effects_library() {
        let graph = TestLiveGraph::new("draft-effect-recorded-apply-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("track for the draft effect");
        let draft_name = "eseq-u2h-test-draft/";
        assert!(
            !crate::lisp_host::effect_source_path(draft_name).exists(),
            "the draft name must not resolve to an effects-library file"
        );
        let source = crate::lisp_host::EFFECT_TEMPLATE;
        let sample_rate = app.graph.sample_rate;
        let compile = |app: &App| {
            app.editor
                .dylib_cache
                .acquire(
                    crate::lisp_host::DGenCompileKind::Effect,
                    crate::lisp_host::DGenSourceOrigin::Draft,
                    source,
                    sample_rate,
                    None,
                )
                .expect("draft effect template should compile")
        };
        let slot = app.next_free_custom_slot().expect("free custom slot");

        // Seed the slot the way enter-new-effect-editor does: sync apply plus
        // explicit draft-source retention (no library file exists to fall
        // back on).
        let seeded = compile(&app);
        app.apply_compiled_effect_to_slot_sync(seeded, draft_name, slot, 0)
            .expect("draft effect should seed its slot");
        app.retain_compiled_effect_source_for_track_slot(
            0,
            slot,
            draft_name,
            source,
            None,
            crate::lisp_host::DGenSourceOrigin::Draft,
        )
        .expect("draft source retention should not require a library file");

        // The preview writeback: a recorded apply carrying the compiled
        // source must succeed even though the name has no on-disk source.
        let previewed = compile(&app);
        app.apply_compiled_effect_to_slot_recorded_with_source(
            previewed,
            draft_name,
            slot,
            0,
            source,
            None,
            crate::lisp_host::DGenSourceOrigin::Draft,
        )
        .expect("recorded draft apply must not read the effects library");

        // The legacy name-based path still fails for a library-less draft
        // name, but now says which path it expected instead of a bare
        // os-error string.
        let error = app
            .retained_effect_source_for_name(draft_name)
            .expect_err("a library-less name cannot be retained by name");
        assert!(
            error.contains("Failed to read effect source"),
            "missing-source diagnostics should carry context: {error}"
        );
        graph.process_block();
    }

    #[test]
    fn recorded_rack_slot_delete_undoes_with_identity_fx_and_macro_state() {
        let graph = TestLiveGraph::new("recorded-delete-rack-slot-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample.to_path_buf(), sample.to_path_buf()])
            .expect("rack samples should load");
        app.add_builtin_rack_slot_effect_sync(0, 0, "OTT")
            .expect("rack slot should accept OTT");
        let track_id = app.track_registry.id_at(0).expect("stable track id");
        let deleted_id = app.device_registry.rack_slot(track_id, 0);

        app.apply_recorded_instrument_binding_mutation(0, "Delete rack layer", |app| {
            app.graph_controller().delete_rack_slot(0, 0)
        })
        .expect("rack deletion should record");
        assert_eq!(
            app.state.pattern.rack_tracks.lock().unwrap()[0]
                .as_ref().expect("rack state").slots.len(),
            1
        );

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let restored = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone().expect("rack should restore");
        assert_eq!(restored.slots.len(), 2);
        assert_eq!(restored.slots[0].effect_descriptors[0].name, "OTT");
        assert_eq!(app.device_registry.rack_slot(track_id, 0), deleted_id);

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(
            app.state.pattern.rack_tracks.lock().unwrap()[0]
                .as_ref().expect("rack state").slots.len(),
            1
        );
        graph.process_block();
    }

    #[test]
    fn recorded_scene_creation_redo_restores_the_same_track_pattern_identity() {
        let graph = TestLiveGraph::new("recorded-scene-create-test");
        let mut app = test_app_with_track_count(&graph, 1);
        let created_scene = app.apply_recorded_scene_structure_mutation(
            "Create scene",
            |app| {
                let source_scene = app.state.current_scene_index();
                let new_scene = app.state.clone_pattern(
                    app.tracks.len(),
                    &app.graph.track_buffer_ids,
                    &app.graph.track_sample_rates,
                    &app.tracks,
                    &app.graph.track_instrument_types,
                );
                app.clone_bus_pattern_from_to(source_scene, new_scene);
                Ok(new_scene)
            },
        ).expect("scene creation should record");
        let created_pattern = app.state.scene_track_pattern_id(created_scene, 0)
            .expect("created scene track pattern id");

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.state.scene_count(), 1);
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.state.scene_count(), 2);
        assert_eq!(
            app.state.scene_track_pattern_id(created_scene, 0),
            Some(created_pattern),
            "redo must restore the captured PatternId instead of allocating another"
        );
        graph.process_block();
    }

    #[test]
    fn recorded_scene_bank_commands_undo_and_redo_as_one_structure_edit() {
        use crate::sequencer::{SceneBank, SceneBankId};

        let graph = TestLiveGraph::new("recorded-scene-bank-edit-test");
        let mut app = test_app_with_track_count(&graph, 1);
        app.state.replace_pattern_repository(
            vec![
                crate::sequencer::PatternSnapshot::new_default(1, &[]),
                crate::sequencer::PatternSnapshot::new_default(1, &[]),
                crate::sequencer::PatternSnapshot::new_default(1, &[]),
            ],
            0,
        );
        app.state.with_scenes_mut(|scenes| {
            scenes.install_scene_banks(vec![
                SceneBank { id: SceneBankId(4), name: None, len: 1 },
                SceneBank { id: SceneBankId(8), name: None, len: 2 },
            ]);
        });

        let created_bank = app.apply_recorded_scene_structure_mutation(
            "Create scene bank",
            |app| app.state.create_scene_bank(),
        ).unwrap();
        assert_eq!(app.state.scene_banks().iter().map(|bank| bank.len).collect::<Vec<_>>(), vec![1, 2, 0]);
        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.state.scene_banks().len(), 2);
        assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.state.scene_banks().last().unwrap().id, created_bank);

        app.apply_recorded_scene_structure_mutation("Rename scene bank", |app| {
            app.state.rename_scene_bank(created_bank, Some("Break".to_string()))
        }).unwrap();
        assert_eq!(app.state.scene_banks().last().unwrap().name.as_deref(), Some("Break"));
        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.state.scene_banks().last().unwrap().name, None);
        assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));

        let inserted = app.apply_recorded_scene_structure_mutation("Create scene", |app| {
            let source = app.state.current_scene_index();
            let new_scene = app.state.clone_pattern_in_scene_bank(
                SceneBankId(4),
                crate::sequencer::SceneSwapInheritance::Source(app.state.playing_scene()),
                app.tracks.len(),
                &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates,
                &app.tracks,
                &app.graph.track_instrument_types,
            )?;
            app.clone_bus_pattern_from_to(source, new_scene);
            Ok(new_scene)
        }).unwrap();
        assert_eq!(inserted, 1, "scoped + inserts at the end of bank 4");
        assert_eq!(app.state.scene_banks().iter().map(|bank| bank.len).collect::<Vec<_>>(), vec![2, 2, 0]);
        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.state.scene_count(), 3);
        assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.state.scene_count(), 4);

        let mut arrangement = ProjectArrangement::new(1, 16.0);
        arrangement.scene_lane = (0..4)
            .map(|scene| SceneEvent {
                start_beat: scene as f64 * 4.0,
                scene,
            })
            .collect();
        app.state.set_committed_arrangement(Some(arrangement)).unwrap();
        app.apply_recorded_scene_structure_mutation("Move scene to scene bank", |app| {
            let target = app.state.move_scene_to_scene_bank(0, SceneBankId(8))?;
            app.handle_scene_reordered(0, target);
            Ok(())
        }).unwrap();
        assert_eq!(app.state.scene_banks().iter().map(|bank| bank.len).collect::<Vec<_>>(), vec![1, 3, 0]);
        assert_eq!(
            app.state.committed_arrangement().unwrap().scene_lane.iter().map(|event| event.scene).collect::<Vec<_>>(),
            vec![3, 0, 1, 2],
        );
        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(
            app.state.committed_arrangement().unwrap().scene_lane.iter().map(|event| event.scene).collect::<Vec<_>>(),
            vec![0, 1, 2, 3],
        );
        assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));

        app.apply_recorded_scene_structure_mutation("Delete scene bank", |app| {
            app.state.delete_scene_bank(created_bank)
        }).unwrap();
        assert_eq!(app.state.scene_banks().len(), 2);
        assert!(matches!(crate::app::edit::undo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.state.scene_banks().len(), 3);
        assert!(matches!(crate::app::edit::redo(&mut app), crate::app::history::HistoryReplay::Applied(_)));
        assert_eq!(app.state.scene_banks().len(), 2);
        graph.process_block();
    }

    #[test]
    fn scene_bank_acceptance_mixed_edits_round_trip_through_undo_and_redo() {
        use crate::macro_engine::{SceneMacroConfig, StealQuantize};
        use crate::sequencer::{SceneBank, SceneBankId};

        let graph = TestLiveGraph::new("scene-bank-mixed-history-acceptance-test");
        let mut app = test_app_with_track_count(&graph, 1);
        app.state.replace_pattern_repository(
            vec![
                crate::sequencer::PatternSnapshot::new_default(1, &[]),
                crate::sequencer::PatternSnapshot::new_default(1, &[]),
                crate::sequencer::PatternSnapshot::new_default(1, &[]),
            ],
            0,
        );
        app.state.with_scenes_mut(|scenes| {
            scenes.install_scene_banks(vec![
                SceneBank { id: SceneBankId(4), name: None, len: 1 },
                SceneBank { id: SceneBankId(8), name: Some("Peak".to_string()), len: 2 },
            ]);
        });
        let mut arrangement = ProjectArrangement::new(1, 16.0);
        arrangement.scene_lane = (0..3)
            .map(|scene| SceneEvent { start_beat: scene as f64 * 4.0, scene })
            .collect();
        app.state.set_committed_arrangement(Some(arrangement)).unwrap();
        let scene_macro = app.macro_engine.create_macro(
            "stable scene",
            MacroKind::Scene(SceneMacroConfig {
                target_scene: 2,
                morph_params: false,
                steal_patterns: false,
                quantize: StealQuantize::Off,
                track_mask: None,
            }),
        ).unwrap();

        let snapshot = |app: &App| {
            let scenes = app.state.capture_project_scenes();
            (
                scenes.scenes.iter().map(|scene| scene.id).collect::<Vec<_>>(),
                scenes.banks,
                app.state.committed_arrangement().unwrap().scene_lane
                    .iter().map(|event| event.scene).collect::<Vec<_>>(),
                app.macro_engine.scene_config(scene_macro).unwrap().target_scene,
            )
        };
        let mut expected = vec![snapshot(&app)];

        let created_bank = app.apply_recorded_scene_structure_mutation(
            "Create scene bank",
            |app| app.state.create_scene_bank(),
        ).unwrap();
        expected.push(snapshot(&app));

        app.apply_recorded_scene_structure_mutation("Rename scene bank", |app| {
            app.state.rename_scene_bank(created_bank, Some("Outro".to_string()))
        }).unwrap();
        expected.push(snapshot(&app));

        app.apply_recorded_scene_structure_mutation("Create scene", |app| {
            let old_scene_count = app.state.scene_count();
            let inserted = app.state.clone_pattern_in_scene_bank(
                SceneBankId(4),
                crate::sequencer::SceneSwapInheritance::Source(app.state.playing_scene()),
                app.tracks.len(),
                &app.graph.track_buffer_ids,
                &app.graph.track_sample_rates,
                &app.tracks,
                &app.graph.track_instrument_types,
            )?;
            app.handle_scene_reordered(old_scene_count, inserted);
            Ok(())
        }).unwrap();
        expected.push(snapshot(&app));

        app.apply_recorded_scene_structure_mutation("Move scene to scene bank", |app| {
            let target = app.state.move_scene_to_scene_bank(0, SceneBankId(8))?;
            app.handle_scene_reordered(0, target);
            Ok(())
        }).unwrap();
        expected.push(snapshot(&app));

        let references_before_delete = snapshot(&app);
        app.apply_recorded_scene_structure_mutation("Delete scene bank", |app| {
            app.state.delete_scene_bank(SceneBankId(8))
        }).unwrap();
        let references_after_delete = snapshot(&app);
        assert_eq!(references_after_delete.0, references_before_delete.0,
            "deleting a non-empty bank must merge adjacent spans without moving scenes");
        assert_eq!(references_after_delete.2, references_before_delete.2,
            "index-neutral bank deletion must not rewrite arrangement references");
        assert_eq!(references_after_delete.3, references_before_delete.3,
            "index-neutral bank deletion must not rewrite scene-macro targets");
        expected.push(references_after_delete);

        for target in expected.iter().rev().skip(1) {
            assert!(matches!(
                crate::app::edit::undo(&mut app),
                crate::app::history::HistoryReplay::Applied(_)
            ));
            assert_eq!(&snapshot(&app), target,
                "each undo must restore the preceding mixed bank/scene state");
        }
        for target in expected.iter().skip(1) {
            assert!(matches!(
                crate::app::edit::redo(&mut app),
                crate::app::history::HistoryReplay::Applied(_)
            ));
            assert_eq!(&snapshot(&app), target,
                "each redo must restore the following mixed bank/scene state");
        }
        graph.process_block();
    }

    #[test]
    fn quantized_launch_targets_a_global_scene_outside_the_first_bank() {
        use crate::quantized_launch::{
            LaunchQuantize, PatternLaunchTarget, PendingQuantizedLaunches,
            QuantizedLaunchOwner, SessionLaunchInstall,
        };
        use crate::sequencer::{SceneBank, SceneBankId};

        let graph = TestLiveGraph::new("scene-bank-quantized-launch-acceptance-test");
        let mut app = test_app_with_track_count(&graph, 1);
        app.state.replace_pattern_repository(
            vec![crate::sequencer::PatternSnapshot::new_default(1, &[]); 4],
            0,
        );
        app.state.with_scenes_mut(|scenes| {
            scenes.install_scene_banks(vec![
                SceneBank { id: SceneBankId(4), name: None, len: 2 },
                SceneBank { id: SceneBankId(8), name: Some("Peak".to_string()), len: 2 },
            ]);
        });
        let banks_before = app.state.scene_banks();
        app.state.start_playback();
        app.state.schedule_quantized_pattern_launch(
            PatternLaunchTarget::Scene { scene: 3 },
            LaunchQuantize::Bar,
            QuantizedLaunchOwner::Transport,
        ).expect("queue a scene in the non-viewed bank by global index");

        let mut pending = PendingQuantizedLaunches::default();
        app.state.quantized_launches()
            .process_scheduler(&mut pending, 0.5, 0.5, true, false);
        assert_eq!(app.state.current_scene_index(), 0,
            "a quantized banked scene must not launch before its boundary");
        let (_, install) = pending.next_session_chunk(4.0, 1_000.0, 512);
        assert!(matches!(install, SessionLaunchInstall::AllTracks));
        app.state.quantized_launches()
            .process_scheduler(&mut pending, 4.0, 4.0, true, false);
        let results = app.drain_due_pattern_launches();

        assert_eq!(results.len(), 1);
        assert!(results[0].is_ok());
        assert_eq!(app.state.current_scene_index(), 3);
        assert_eq!(app.state.scene_banks(), banks_before,
            "launching must not mutate scene-bank organization");
        app.state.stop_playback();
        graph.process_block();
    }

    /// User repro: switching between two scenes whose step patterns are
    /// identical must keep a steady four-on-the-floor. A flam (two hits
    /// close together) or a skipped hit at the switch is the regression.
    #[test]
    fn scene_switch_between_identical_step_patterns_keeps_the_grid() {
        use crate::quantized_launch::{LaunchQuantize, PatternLaunchTarget, QuantizedLaunchOwner};
        use crate::scheduler::scheduled_event::{ScheduledEventKind, ScheduledEventQueue};

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Mode { Bar, Sixteenth, BarMirrorRace, Off, Live, SongLive, SongLiveTracks }
        let mut failures = Vec::new();
        for mode in [
            Mode::Bar, Mode::Sixteenth, Mode::BarMirrorRace, Mode::Off, Mode::Live, Mode::SongLive,
            // A per-track launch leaves the live scene alone: the scheduler
            // still re-adopts the lane it switched.
            Mode::SongLiveTracks,
        ] {
            let song = matches!(mode, Mode::SongLive | Mode::SongLiveTracks);
            // Scene 1 plays the same quarter notes as a 4-step pattern, so a
            // mid-step switch maps the playhead to another step index.
            for (drain_every, short_scene) in [(1_usize, false), (3, false), (8, false), (1, true), (3, true)] {
                let graph = TestLiveGraph::new("identical-scene-switch-grid-test");
                let mut pattern = crate::sequencer::PatternSnapshot::new_default(1, &[]);
                for step in [0, 4, 8, 12] {
                    pattern.track_bits[0][0] |= 1 << step;
                }
                let mut second = pattern.clone();
                if short_scene {
                    second.track_bits[0][0] = 1;
                    second.track_params[0].num_steps = 4;
                }
                let mut app = if song {
                    // The arrangement transport needs a track lane per track:
                    // patterns go in before the App exists, as on project load.
                    let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
                    state.replace_pattern_repository(vec![pattern, second], 0);
                    let mut app = test_app_from_state(&graph, state);
                    app.tracks = vec!["Track 1".to_string()];
                    app.track_registry =
                        crate::sequencer::TrackRegistry::for_legacy_track_count(1).unwrap();
                    app.state.resync_live_grid_to_current_scene();
                    app
                } else {
                    let app = test_app_with_track_count(&graph, 1);
                    app.state.replace_pattern_repository(vec![pattern, second], 0);
                    app
                };
                app.apply_manual_pattern_launch(&PatternLaunchTarget::Scene { scene: 0 })
                    .expect("load scene 0");
                if song {
                    // Play as the app does: the empty arrangement auto-latches
                    // the selected scene, so every switch is a latched launch.
                    // Play past the arrangement's end: jam space.
                    app.arr_replace_rows(vec![crate::app::song_edit::SongRowSpec {
                        start_beat: 0.0, scene: 0, overrides: Vec::new(),
                    }], 4.0, false).expect("one-row arrangement");
                    app.arrangement_cursor_beat = 4.0;
                    app.song_transport_play(false).expect("play the arrangement");
                    assert_eq!(app.state.song_manual_latch_mask(), 1, "Play auto-latched the scene");
                } else {
                    app.state.start_playback();
                }

                let queue = Arc::new(ScheduledEventQueue::<4096>::new());
                let mut driver = crate::scheduler::SchedulerDriver::new(
                    Arc::clone(&app.state), 48_000, 512, Arc::clone(&queue));
                let spq = 48_000.0 * 60.0 / app.state.latest_scheduler_snapshot().transport.bpm as f64;
                let beat_samples = spq.round() as u64;
                // (sample, epoch at scheduling time)
                let mut hits: Vec<(u64, u64)> = Vec::new();
                let mut epochs: Vec<(u64, u64)> = Vec::new();
                let mut rendered = 0_u64;
                let mut pass = 0_usize;
                let mut scene = 0;
                let end = (spq * 4.0 * 9.0) as u64;
                let advance = |driver: &mut crate::scheduler::SchedulerDriver, rendered: u64,
                                   hits: &mut Vec<(u64, u64)>| {
                    driver.advance(rendered, rendered + 2048, crate::scheduler::SchedulerInput::Offline);
                    while let Some(event) = queue.pop_owned() {
                        if let ScheduledEventKind::ResolvedTrigger { .. } = event.kind {
                            hits.push((event.sample_time, event.pattern_epoch));
                        }
                    }
                };
                while rendered < end {
                    epochs.push((rendered, app.state.latest_scheduler_snapshot().transport.pattern_epoch));
                    advance(&mut driver, rendered, &mut hits);
                    pass += 1;
                    if pass % drain_every == 0 {
                        if mode == Mode::BarMirrorRace {
                            // The scheduler drains the ack while it still holds
                            // the snapshot it loaded before the mirror published.
                            let due = app.state.quantized_launches().drain_valid_due();
                            for launch in &due {
                                if launch.scheduler_applied {
                                    app.state.quantized_launches().acknowledge_mirror(launch.token).unwrap();
                                }
                            }
                            if !due.is_empty() {
                                rendered += 512;
                                epochs.push((rendered, app.state.latest_scheduler_snapshot().transport.pattern_epoch));
                                advance(&mut driver, rendered, &mut hits);
                            }
                            for launch in due {
                                app.apply_pattern_launch_at(&launch.target, Some(launch.deadline_beats),
                                    launch.scheduler_applied).expect("mirror applies");
                            }
                        } else {
                            for result in app.drain_due_pattern_launches() {
                                result.expect("launch applies");
                            }
                        }
                    }
                    // Ask for a switch at beat 2.3 of every bar; the short
                    // scene's switch lands inside step 9, a hit both scenes
                    // share under different step indices. A latched switch
                    // asks just before beat 3, whose hit is already in flight.
                    let beat = rendered as f64 / spq;
                    let ask_at = match (short_scene, mode) {
                        (true, _) => 2.02,
                        (false, Mode::SongLive | Mode::SongLiveTracks) => 2.97,
                        (false, _) => 2.3,
                    };
                    if (beat % 4.0 - ask_at).abs() < 512.0 / spq / 2.0 {
                        scene = 1 - scene;
                        let target = if mode == Mode::SongLiveTracks {
                            PatternLaunchTarget::SceneTracks { scene, tracks: vec![0] }
                        } else {
                            PatternLaunchTarget::Scene { scene }
                        };
                        match mode {
                            Mode::Off => { app.apply_manual_pattern_launch(&target).expect("launch"); }
                            Mode::Live | Mode::SongLive | Mode::SongLiveTracks => {
                                let live = app.try_queue_live_pattern_launch(&target).expect("launch");
                                assert!(live, "a launch during playback goes live");
                            }
                            Mode::Sixteenth => { app.state.schedule_quantized_pattern_launch(
                                target, LaunchQuantize::Sixteenth, QuantizedLaunchOwner::Transport).unwrap(); }
                            _ => { app.state.schedule_quantized_pattern_launch(
                                target, LaunchQuantize::Bar, QuantizedLaunchOwner::Transport).unwrap(); }
                        }
                    }
                    rendered += 512;
                }
                // The audio callback drops an event whose stamped epoch is not
                // the epoch current when the event is due.
                let epoch_at = |sample: u64| epochs.iter().filter(|(at, _)| *at <= sample)
                    .last().map(|(_, e)| *e).unwrap_or(0);
                let audible = hits.iter().filter(|(s, e)| *e == epoch_at(*s))
                    .map(|(s, _)| *s).filter(|s| *s < end - 4096).collect::<Vec<_>>();
                let expected = (0..).map(|n| n * beat_samples)
                    .take_while(|s| *s < end - 4096).collect::<Vec<_>>();
                let ok = audible.len() == expected.len()
                    && audible.iter().zip(&expected).all(|(a, b)| a.abs_diff(*b) <= 1);
                if !ok {
                    let missing = expected.iter().filter(|b| !audible.iter().any(|a| a.abs_diff(**b) <= 1))
                        .collect::<Vec<_>>();
                    let extra = audible.iter().filter(|a| !expected.iter().any(|b| a.abs_diff(*b) <= 1))
                        .collect::<Vec<_>>();
                    let mut sorted = audible.clone();
                    sorted.sort();
                    let dups = sorted.windows(2).filter(|w| w[1].abs_diff(w[0]) <= 1).map(|w| w[0])
                        .collect::<Vec<_>>();
                    failures.push(format!("{mode:?} drain_every={drain_every} short={short_scene}: missing={missing:?} \
                        extra={extra:?} doubled={dups:?}"));
                }
                app.state.stop_playback();
                graph.process_block();
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// User repro: launching a clip onto a blank track while the arrangement
    /// plays. The clip's first step must sound on the launch's own bar line,
    /// not a loop later, the capture must start there, and the launch must
    /// not drop the other tracks' hits.
    #[test]
    fn a_clip_launched_over_the_arrangement_sounds_from_its_boundary() {
        use crate::quantized_launch::{LaunchQuantize, PatternLaunchTarget, QuantizedLaunchOwner};
        use crate::scheduler::scheduled_event::{ScheduledEventKind, ScheduledEventQueue};

        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Ask { Clip, Scene, LiveClip }
        let mut failures = Vec::new();
        // (what is launched, the cursor Play starts from, when it is asked
        // for, when it lands): all in timeline beats.
        for (ask, cursor, asked, lands) in [
            (Ask::Clip, 0.0, 1.0, 4.0),
            (Ask::Clip, 2.0, 5.0, 8.0),
            (Ask::Scene, 0.0, 1.0, 4.0),
            // Unquantized: at once, in phase, from the next step it has.
            (Ask::LiveClip, 0.0, 5.0, 5.0),
        ] {
            for drain_every in [1_usize, 5] {
                let graph = TestLiveGraph::new("clip-over-arrangement-boundary-test");
                // Track 1 is blank in scene 1 and hits steps 1 and 9 in
                // scene 2; track 2 plays quarters in both.
                let mut blank = crate::sequencer::PatternSnapshot::new_default(2, &[]);
                for step in [0, 4, 8, 12] {
                    blank.track_bits[1][0] |= 1 << step;
                }
                let mut clip = blank.clone();
                clip.track_bits[0][0] = 1 | 1 << 8;
                let state = Arc::new(SequencerState::new(
                    2, vec![default_empty_effect_chain(), default_empty_effect_chain()]));
                state.replace_pattern_repository(vec![blank, clip], 0);
                let mut app = test_app_from_state(&graph, state);
                app.tracks = vec!["Track 1".to_string(), "Track 2".to_string()];
                app.track_registry =
                    crate::sequencer::TrackRegistry::for_legacy_track_count(2).unwrap();
                app.state.resync_live_grid_to_current_scene();
                app.arr_replace_rows(vec![crate::app::song_edit::SongRowSpec {
                    start_beat: 0.0, scene: 0, overrides: Vec::new(),
                }], 32.0, false).expect("one-row arrangement");
                app.arrangement_cursor_beat = cursor;
                app.state.transport.record_into_takes
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                app.song_transport_play(true).expect("record over the arrangement");
                let pattern = app.state.scene_track_pattern_id(1, 0).expect("scene 2's cell").0;

                let queue = Arc::new(ScheduledEventQueue::<4096>::new());
                let mut driver = crate::scheduler::SchedulerDriver::new(
                    Arc::clone(&app.state), 48_000, 512, Arc::clone(&queue));
                let spq = 48_000.0 * 60.0 / app.state.latest_scheduler_snapshot().transport.bpm as f64;
                let end_beat = 14.0;
                let end = ((end_beat - cursor) * spq) as u64;
                let mut hits: Vec<(usize, u64, u64)> = Vec::new();
                let mut epochs: Vec<(u64, u64)> = Vec::new();
                let (mut rendered, mut pass, mut launched) = (0_u64, 0_usize, false);
                while rendered < end {
                    epochs.push((rendered, app.state.latest_scheduler_snapshot().transport.pattern_epoch));
                    driver.advance(rendered, rendered + 2048, crate::scheduler::SchedulerInput::Offline);
                    while let Some(event) = queue.pop_owned() {
                        if let ScheduledEventKind::ResolvedTrigger { track, .. } = &event.kind {
                            hits.push((*track, event.sample_time, event.pattern_epoch));
                        }
                    }
                    pass += 1;
                    if pass % drain_every == 0 {
                        for result in app.drain_due_pattern_launches() {
                            result.expect("launch applies");
                        }
                    }
                    if !launched && rendered as f64 / spq + cursor >= asked {
                        launched = true;
                        let clip = PatternLaunchTarget::TrackPattern { track: 0, pattern };
                        match ask {
                            Ask::Clip => { app.state.schedule_quantized_pattern_launch(clip,
                                LaunchQuantize::Bar, QuantizedLaunchOwner::TrackClip(0)).unwrap(); }
                            Ask::Scene => { app.state.schedule_quantized_pattern_launch(
                                PatternLaunchTarget::Scene { scene: 1 },
                                LaunchQuantize::Bar, QuantizedLaunchOwner::Transport).unwrap(); }
                            Ask::LiveClip => assert!(
                                app.try_queue_live_pattern_launch(&clip).expect("launch")),
                        }
                    }
                    rendered += 512;
                }
                let epoch_at = |sample: u64| epochs.iter().filter(|(at, _)| *at <= sample)
                    .last().map(|(_, e)| *e).unwrap_or(0);
                // The audio callback drops hits stamped with another epoch.
                let heard = |track: usize| hits.iter()
                    .filter(|(t, s, e)| *t == track && *e == epoch_at(*s))
                    .map(|(_, s, _)| ((*s as f64 / spq + cursor) * 1000.0).round() / 1000.0)
                    .filter(|beat| *beat < end_beat - 0.5)
                    .collect::<Vec<_>>();
                let every = |step: f64, from: f64| (0..)
                    .map(|n| f64::from(n) * step)
                    .skip_while(|beat| *beat < from)
                    .take_while(|beat| *beat < end_beat - 0.5)
                    .collect::<Vec<_>>();
                let case = format!("{ask:?} cursor={cursor} drain_every={drain_every}");
                if heard(0) != every(2.0, lands) {
                    failures.push(format!("{case}: the clip sounds at {:?}", heard(0)));
                }
                if heard(1) != every(1.0, cursor) {
                    failures.push(format!("{case}: the other track sounds at {:?}", heard(1)));
                }
                if ask != Ask::LiveClip {
                    let captured = app.with_pending_capture(|pending| pending.track_events
                        .iter().find(|event| event.1 == 0).map(|event| event.0)).flatten();
                    if captured.is_none_or(|beat| (beat - lands).abs() > 1e-6) {
                        failures.push(format!("{case}: captured at {captured:?}"));
                    }
                }
                // What was recorded plays as it was heard: the clip opens at
                // the step that sounded there.
                app.state.set_scheduler_rendered_beats(end_beat - cursor);
                app.song_transport_stop().expect("commits");
                let arrangement = app.state.committed_arrangement().expect("an arrangement");
                let clip = arrangement.track_lanes[0].iter()
                    .find(|clip| clip.pattern_id == Some(pattern))
                    .expect("the launched clip");
                let heard_step = clip.start_beat * 4.0 % 16.0;
                if (clip.offset_steps - heard_step).abs() > 1e-6 {
                    failures.push(format!("{case}: the clip at {} opens at step {}, heard {heard_step}",
                        clip.start_beat, clip.offset_steps));
                }
                graph.process_block();
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    #[test]
    fn recorded_process_configuration_restores_stable_instance_and_lane_state() {
        let graph = TestLiveGraph::new("recorded-process-config-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller().add_blank_sampler_track()
            .expect("sampler track");
        let instance_id = crate::process::ProcessInstanceId(77);
        let chain = crate::process::TrackProcessChain {
            slots: vec![crate::process::TrackProcessSlot {
                instance_id,
                instance_name: Some("history-process".to_string()),
                class_name: "history-process".to_string(),
                enabled: true,
                project_layer: false,
                inlets: std::collections::BTreeMap::new(),
                lanes: std::collections::BTreeMap::from([(
                    "amount".to_string(),
                    crate::process::ProcessLane { values: vec![0.0, 1.0] },
                )]),
                fanout: Default::default(),
                unbound_ports: Default::default(),
                expr_source: None,
                owner_instance: None,
                bindings: std::collections::BTreeMap::new(),
            }],
        };
        assert!(app.state.set_track_process_chain(0, chain));

        app.apply_recorded_scene_structure_mutation("Edit process chain", |app| {
            let enabled = app.state.set_track_process_slot_enabled(0, instance_id, false);
            let lane = app.state.set_process_lane_value(0, instance_id, "amount", 1, 0.75);
            (enabled && lane).then_some(())
                .ok_or_else(|| "process edit failed".to_string())
        }).expect("process edit should record");
        let edited = app.state.track_process_chain(0).expect("edited process chain");
        assert_eq!(edited.slots[0].instance_id, instance_id);
        assert!(!edited.slots[0].enabled);
        assert_eq!(edited.slots[0].lanes["amount"].values[1], 0.75);

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let restored = app.state.track_process_chain(0).expect("restored process chain");
        assert_eq!(restored.slots[0].instance_id, instance_id);
        assert!(restored.slots[0].enabled);
        assert_eq!(restored.slots[0].lanes["amount"].values[1], 1.0);
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let redone = app.state.track_process_chain(0).expect("redone process chain");
        assert_eq!(redone.slots[0].instance_id, instance_id);
        assert!(!redone.slots[0].enabled);
        assert_eq!(redone.slots[0].lanes["amount"].values[1], 0.75);
        graph.process_block();
    }

    #[test]
    fn completed_recording_take_is_one_exact_history_entry() {
        let graph = TestLiveGraph::new("recording-take-history-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller().add_blank_sampler_track()
            .expect("sampler track");
        let before_step_2 = app.state.capture_step_snapshot(0, 2);
        let before_step_7 = app.state.capture_step_snapshot(0, 7);

        app.begin_recording_take_history().expect("begin take");
        app.state.pattern.patterns[0].toggle_step(2);
        app.state.pattern.chord_data[0].add_note_with_timing(2, 3.0, 0.5, 0.125);
        app.mark_recording_take_changed();
        app.state.pattern.patterns[0].toggle_step(7);
        app.state.pattern.chord_data[0].add_note_with_timing(7, -4.0, 1.25, 0.0);
        app.mark_recording_take_changed();
        app.finish_recording_take_history().expect("finish take")
            .expect("changed take should create history");

        assert_eq!(app.history.undo_len(), 1, "the complete take must be atomic");
        let after_step_2 = app.state.capture_step_snapshot(0, 2);
        let after_step_7 = app.state.capture_step_snapshot(0, 7);
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert!(crate::app::history::step_snapshot_bit_exact_eq(
            &before_step_2,
            &app.state.capture_step_snapshot(0, 2),
        ));
        assert!(crate::app::history::step_snapshot_bit_exact_eq(
            &before_step_7,
            &app.state.capture_step_snapshot(0, 7),
        ));
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert!(crate::app::history::step_snapshot_bit_exact_eq(
            &after_step_2,
            &app.state.capture_step_snapshot(0, 2),
        ));
        assert!(crate::app::history::step_snapshot_bit_exact_eq(
            &after_step_7,
            &app.state.capture_step_snapshot(0, 7),
        ));
        graph.process_block();
    }

    #[test]
    fn transport_pause_splits_recording_into_separate_undo_entries() {
        let graph = TestLiveGraph::new("recording-pause-boundary-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller().add_blank_sampler_track()
            .expect("sampler track");
        let mut open = false;

        // Arming while stopped must not open the transaction: edits made
        // before play would otherwise be swallowed by the take's snapshot.
        app.sync_recording_history_boundary(true, false, &mut open)
            .expect("armed while stopped");
        assert!(!open);
        assert!(app.recording_history.is_none());

        // First play pass records step 2.
        app.sync_recording_history_boundary(true, true, &mut open)
            .expect("first play pass");
        assert!(open);
        app.state.pattern.patterns[0].toggle_step(2);
        app.state.pattern.chord_data[0].add_note_with_timing(2, 3.0, 0.5, 0.125);
        app.mark_recording_take_changed();

        // Pause commits the first pass as its own entry.
        app.sync_recording_history_boundary(true, false, &mut open)
            .expect("pause commits first pass");
        assert!(!open);
        assert!(app.recording_history.is_none());
        assert_eq!(app.history.undo_len(), 1);

        // Second play pass records step 7; disarming while playing commits.
        app.sync_recording_history_boundary(true, true, &mut open)
            .expect("second play pass");
        let pass_two_step_2 = app.state.capture_step_snapshot(0, 2);
        app.state.pattern.patterns[0].toggle_step(7);
        app.state.pattern.chord_data[0].add_note_with_timing(7, -4.0, 1.25, 0.0);
        app.mark_recording_take_changed();
        app.sync_recording_history_boundary(false, true, &mut open)
            .expect("disarm commits second pass");
        assert!(!open);
        assert_eq!(app.history.undo_len(), 2);

        // One undo peels back only the second pass; the first survives.
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert!(!app.state.pattern.patterns[0].is_active(7));
        assert!(app.state.pattern.patterns[0].is_active(2));
        assert!(crate::app::history::step_snapshot_bit_exact_eq(
            &pass_two_step_2,
            &app.state.capture_step_snapshot(0, 2),
        ));
        graph.process_block();
    }

    #[test]
    fn cancelled_recording_take_restores_initial_state_without_history() {
        let graph = TestLiveGraph::new("recording-take-cancel-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller().add_blank_sampler_track()
            .expect("sampler track");
        let before = app.state.capture_step_snapshot(0, 4);

        app.begin_recording_take_history().expect("begin take");
        app.state.pattern.patterns[0].toggle_step(4);
        app.state.pattern.chord_data[0].add_note(4, 7.0);
        app.mark_recording_take_changed();
        assert!(app.cancel_recording_take_history().expect("cancel take"));

        assert_eq!(app.history.undo_len(), 0);
        assert!(crate::app::history::step_snapshot_bit_exact_eq(
            &before,
            &app.state.capture_step_snapshot(0, 4),
        ));
        graph.process_block();
    }

    #[test]
    fn two_slot_rack_hosts_builtin_and_compiled_fx_independently() {
        let graph = TestLiveGraph::new("two-rack-slot-fx-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav").to_path_buf();
        app.graph_controller()
            .add_sampler_rack_track(&[sample.clone(), sample])
            .expect("two-slot rack should load");
        let builtin_slot = app
            .add_builtin_rack_slot_effect_sync(0, 0, "OTT")
            .expect("slot 0 should accept OTT");
        let compiled_slot = app
            .add_rack_slot_effect_sync(0, 1, "stereo-tremolo")
            .expect("slot 1 should accept a compiled effect");
        let before = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        assert_ne!(before.slots[0].effect_slots[builtin_slot].node_id, 0);
        assert_ne!(before.slots[1].effect_slots[compiled_slot].node_id, 0);
        let builtin_node = before.slots[0].effect_slots[builtin_slot].node_id;

        app.delete_rack_slot_effect_slot(0, 1, compiled_slot)
            .expect("compiled effect should be removable independently");
        let after = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        assert_eq!(
            after.slots[0].effect_slots[builtin_slot].node_id,
            builtin_node
        );
        assert_eq!(after.slots[1].effect_slots[compiled_slot].node_id, 0);
        graph.process_block();
    }

    #[test]
    fn rack_slot_effect_reorder_moves_occupied_neighbors_and_leases_together() {
        let graph = TestLiveGraph::new("rack-slot-fx-reorder-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample.to_path_buf()])
            .expect("rack sample should load");
        let ott_slot = app
            .add_builtin_rack_slot_effect_sync(0, 0, "OTT")
            .expect("rack slot should accept OTT");
        let filter_slot = app
            .add_builtin_rack_slot_effect_sync(0, 0, "filter")
            .expect("rack slot should accept filter");
        assert_eq!((ott_slot, filter_slot), (0, 1));
        let before = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        let ott_node = before.slots[0].effect_slots[0].node_id;
        let filter_node = before.slots[0].effect_slots[1].node_id;

        app.move_rack_slot_effect_slot_sync(0, 0, 0, 1)
            .expect("occupied neighboring effects should reorder");

        let after = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        assert_eq!(after.slots[0].effect_descriptors[0].name, "Filter");
        assert_eq!(after.slots[0].effect_descriptors[1].name, "OTT");
        assert_eq!(after.slots[0].effect_slots[0].node_id, filter_node);
        assert_eq!(after.slots[0].effect_slots[1].node_id, ott_node);
        graph.process_block();
    }

    #[test]
    fn deleting_rack_slot_effect_compacts_state_and_lease_slots() {
        let graph = TestLiveGraph::new("rack-slot-fx-delete-compaction-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample.to_path_buf()])
            .expect("rack sample should load");
        app.add_builtin_rack_slot_effect_sync(0, 0, "OTT")
            .expect("rack slot should accept OTT");
        app.add_builtin_rack_slot_effect_sync(0, 0, "filter")
            .expect("rack slot should accept filter");
        let before = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        let filter_node = before.slots[0].effect_slots[1].node_id;
        assert_eq!(
            app.graph.track_node_ids[0].rack_signature,
            Some(rack_topology_signature(&before))
        );

        app.delete_rack_slot_effect_slot(0, 0, 0)
            .expect("first effect should delete");

        let after = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        assert_eq!(after.slots[0].effect_descriptors[0].name, "Filter");
        assert_eq!(after.slots[0].effect_slots[0].node_id, filter_node);
        assert_eq!(after.slots[0].effect_slots[1].node_id, 0);
        assert_eq!(
            app.graph.track_node_ids[0].rack_signature,
            Some(rack_topology_signature(&after))
        );
        let replacement_slot = app
            .add_builtin_rack_slot_effect_sync(0, 0, "OTT")
            .expect("the first empty compacted slot should remain installable");
        assert_eq!(replacement_slot, 1);
        app.move_rack_slot_effect_slot_sync(0, 0, 0, 1)
            .expect("the compacted lease should remain movable");
        let reordered = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        assert_eq!(
            app.graph.track_node_ids[0].rack_signature,
            Some(rack_topology_signature(&reordered))
        );
        graph.process_block();
    }

    #[test]
    fn recorded_rack_slot_effect_delete_restores_identity_values_and_macro_mapping() {
        let graph = TestLiveGraph::new("rack-slot-fx-history-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample.to_path_buf()])
            .expect("rack sample should load");
        let effect_slot = app.apply_recorded_rack_effect_chain_mutation(
            0,
            0,
            "Add rack-slot effect",
            |app| app.add_builtin_rack_slot_effect_sync(0, 0, "filter"),
        ).expect("recorded rack filter add should succeed");
        let track_id = app.track_registry.id_at(0).unwrap();
        let rack_slot_id = app.device_registry.rack_slot(track_id, 0);
        let effect_id = app.device_registry.rack_audio_effect(rack_slot_id, effect_slot);
        app.state.update_rack_slot_in_all_pattern_snapshots(0, 0, |slot| {
            slot.effect_slots[effect_slot].defaults[0] = 0.37;
        });
        app.state.update_rack_macros_for_all_pattern_snapshots(0, |macros| {
            macros[0].mappings.push(crate::sequencer::RackMacroMapping {
                target: crate::sequencer::RackMacroTarget::SlotEffectParam {
                    slot: 0,
                    effect_slot,
                    param: "cutoff".to_string(),
                    param_index: 0,
                },
                range_min: 0.0,
                range_max: 1.0,
                curve: crate::sequencer::RackMacroCurve::Linear,
            });
        });

        app.apply_recorded_rack_effect_chain_mutation(
            0,
            0,
            "Delete rack-slot effect",
            |app| app.delete_rack_slot_effect_slot(0, 0, effect_slot),
        ).expect("recorded rack filter delete should succeed");
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let restored = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone().expect("rack should remain live");
        assert_eq!(restored.slots[0].effect_descriptors[effect_slot].name, "Filter");
        assert_eq!(restored.slots[0].effect_slots[effect_slot].defaults[0].to_bits(), 0.37_f32.to_bits());
        assert_eq!(restored.macros[0].mappings.len(), 1);
        assert_eq!(
            app.device_registry.rack_audio_effect_location(effect_id),
            Some((rack_slot_id, effect_slot))
        );
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let redone = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone().expect("rack should remain live");
        assert_eq!(redone.slots[0].effect_slots[effect_slot].node_id, 0);
        assert!(redone.macros[0].mappings.is_empty());
        graph.process_block();
    }

    #[test]
    fn inserting_rack_slot_effect_before_existing_effect_shifts_state_and_leases() {
        let graph = TestLiveGraph::new("rack-slot-fx-insert-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample.to_path_buf()])
            .expect("rack sample should load");
        app.add_builtin_rack_slot_effect_sync(0, 0, "OTT")
            .expect("rack slot should accept OTT");
        let before = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        let ott_node = before.slots[0].effect_slots[0].node_id;

        let inserted_slot = app
            .insert_builtin_rack_slot_effect_before_slot_sync(0, 0, 0, "filter")
            .expect("filter should insert before OTT");

        assert_eq!(inserted_slot, 0);
        let after = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        assert_eq!(after.slots[0].effect_descriptors[0].name, "Filter");
        assert_eq!(after.slots[0].effect_descriptors[1].name, "OTT");
        assert_eq!(after.slots[0].effect_slots[1].node_id, ott_node);
        app.move_rack_slot_effect_slot_sync(0, 0, 1, 0)
            .expect("shifted OTT lease should remain movable");
        graph.process_block();
    }

    #[test]
    fn rack_slot_effect_plocks_preserve_defaults_and_node_identity() {
        let graph = TestLiveGraph::new("rack-slot-fx-plock-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample.to_path_buf()])
            .expect("rack sample should load");
        let effect_slot = app
            .add_builtin_rack_slot_effect_sync(0, 0, "filter")
            .expect("rack slot should accept filter");
        let before = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        let default = before.slots[0].effect_slots[effect_slot].defaults[1];

        app.set_rack_slot_effect_plocks(0, 0, effect_slot, &[2, 3], 1, 0.75)
            .expect("selected rack effect steps should accept p-locks");

        let after = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        let slot = &after.slots[0].effect_slots[effect_slot];
        assert_eq!(slot.defaults[1], default);
        assert_eq!(slot.plocks.cell(2, 1).copied(), Some(0.75));
        assert_eq!(slot.plocks.cell(3, 1).copied(), Some(0.75));
        assert!(slot.plock_param_ids.cell(2, 1).copied().is_some());
        graph.process_block();
    }

    #[test]
    fn rack_slot_effect_options_resolve_descriptor_labels() {
        let graph = TestLiveGraph::new("rack-slot-fx-option-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample.to_path_buf()])
            .expect("rack sample should load");
        let effect_slot = app
            .add_builtin_rack_slot_effect_sync(0, 0, "Phaser-Flanger")
            .expect("rack slot should accept Phaser-Flanger");
        let rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        let circuit_param = rack.slots[0].effect_descriptors[effect_slot]
            .params
            .iter()
            .position(|param| param.name == "phaser circuit")
            .expect("Phaser-Flanger should expose its circuit option");

        app.set_rack_slot_effect_param_option(0, 0, effect_slot, circuit_param, "stack")
            .expect("rack option labels should route through the rack host");

        let after = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        assert_eq!(
            after.slots[0].effect_slots[effect_slot].defaults[circuit_param],
            0.0
        );
        graph.process_block();
    }

    #[test]
    fn loading_sound_replaces_instrument_container_but_preserves_track_fx() {
        let graph = TestLiveGraph::new("sound-swap-preserves-track-fx-test");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("target sampler track should be created");
        let track_fx_slot = app
            .add_builtin_effect_sync(0, "filter")
            .expect("target track should accept a track-level effect");
        let track_fx_node = app.state.pattern.effect_chains[0][track_fx_slot]
            .node_id
            .load(Ordering::Relaxed);
        let original_buffer_id = app.graph.track_buffer_ids[0];
        let original_name = app.tracks[0].clone();

        let ott = EffectDescriptor::builtin_ott();
        let ott_snapshot = EffectSlotSnapshot::new_default(&ott, 0);
        let sound = crate::project::ProjectSoundPreset {
            version: crate::project::project_file_version(),
            metadata: crate::project::ProjectSoundMetadata {
                name: "Test Rack Sound".to_string(),
                tags: vec!["test".to_string()],
                author: "test".to_string(),
            },
            track: crate::project::ProjectTrack {
                id: crate::sequencer::TrackId(1),
                name: None,
                name_user_authored: false,
                color: None,
                collapsed: false,
                kind: crate::project::ProjectTrackKind::Rack {
                    routing: crate::project::ProjectRackRouting::Broadcast,
                    slots: vec![crate::project::ProjectRackTrackSlot {
                        instrument_type: crate::project::ProjectInstrumentType::Sampler,
                        sample_path: Some("../../content/impulses/lexicon-300-rich-plate.wav".to_string()),
                        sample_name: Some("plate".to_string()),
                        instrument_name: None,
                    }],
                },
            },
            rack: crate::project::ProjectRackTrackPattern {
                macros: crate::project::default_project_rack_macros(),
                routing: crate::project::ProjectRackRouting::Broadcast,
                slots: vec![crate::project::ProjectRackSlotPattern {
                    id: 0,
                    instrument_type: crate::project::ProjectInstrumentType::Sampler,
                    instrument_run_mode: crate::project::ProjectCustomInstrumentRunMode::Instrument,
                    instrument_base_note_offset: 0.0,
                    choke_group: None,
                    gain: 1.0,
                    pan: 0.0,
                    mute: false,
                    solo: false,
                    enabled: true,
                    max_polyphony: 4,
                    param_plocks: Vec::new(),
                    instrument_slot: crate::project::ProjectEffectSlot::default(),
                    effect_slots: vec![crate::project::ProjectEffectSlot::from(&ott_snapshot)],
                    custom_effects: vec![Some("builtin:OTT".to_string())],
                    track_sound_state: crate::project::ProjectTrackSoundState::default(),
                    sample_path: Some("../../content/impulses/lexicon-300-rich-plate.wav".to_string()),
                    sample_name: Some("plate".to_string()),
                }],
            },
            voice: None,
            sequencers: Vec::new(),
        };
        let sound_path = std::env::temp_dir().join(format!(
            "eseq-sound-swap-{}-{}.sound",
            std::process::id(),
            track_fx_node
        ));
        std::fs::write(
            &sound_path,
            serde_json::to_string(&sound).expect("serialize test Sound"),
        )
        .expect("write test Sound");
        let _sound_guard = TestProjectFile(sound_path.clone());

        app.load_sound_onto_track(0, &sound_path)
            .expect("Sound should load onto the target track");

        assert_eq!(app.tracks[0], "Test Rack Sound");
        assert_eq!(
            app.capture_project("__sound-track-name-capture__")
                .expect("loaded Sound should capture")
                .tracks[0]
                .name
                .as_deref(),
            Some("Test Rack Sound")
        );
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Rack);
        assert_eq!(
            app.state.pattern.effect_chains[0][track_fx_slot]
                .node_id
                .load(Ordering::Relaxed),
            track_fx_node,
            "Sound swap must not replace track-level FX"
        );
        let rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("Sound rack should be live");
        assert_ne!(rack.slots[0].effect_slots[0].node_id, 0);
        assert_eq!(rack.slots[0].effect_descriptors[0].name, "OTT");

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Sampler);
        assert_eq!(app.graph.track_buffer_ids[0], original_buffer_id);
        assert_eq!(app.tracks[0], original_name);
        assert!(app.state.pattern.rack_tracks.lock().unwrap()[0].is_none());
        assert_eq!(
            app.state.pattern.effect_chains[0][track_fx_slot]
                .node_id.load(Ordering::Relaxed),
            track_fx_node,
            "undo must preserve the track-level effect chain",
        );

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Rack);
        assert_eq!(
            app.state.pattern.effect_chains[0][track_fx_slot]
                .node_id.load(Ordering::Relaxed),
            track_fx_node,
        );
        graph.process_block();
    }

    #[test]
    fn loading_sound_over_rack_undoes_as_one_container_replacement() {
        let graph = TestLiveGraph::new("sound-rack-replacement-history-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample_path = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample_path.to_path_buf()])
            .expect("target rack should be created");
        let filter_slot = app
            .add_builtin_rack_slot_effect_sync(0, 0, "Filter")
            .expect("target rack should accept Filter");
        app.set_rack_slot_effect_param(0, 0, filter_slot, 2, 2_345.0)
            .expect("target rack Filter should accept a cutoff value");
        let track_id = app.track_registry.id_at(0).unwrap();
        let original_rack_slot_id = app.device_registry.rack_slot(track_id, 0);
        let original_effect_id = app.device_registry
            .rack_audio_effect(original_rack_slot_id, filter_slot);

        let ott = EffectDescriptor::builtin_ott();
        let ott_snapshot = EffectSlotSnapshot::new_default(&ott, 0);
        let sound = crate::project::ProjectSoundPreset {
            version: crate::project::project_file_version(),
            metadata: crate::project::ProjectSoundMetadata {
                name: "Replacement Rack".to_string(),
                tags: Vec::new(),
                author: "test".to_string(),
            },
            track: crate::project::ProjectTrack {
                id: crate::sequencer::TrackId(1),
                name: None,
                name_user_authored: false,
                color: None,
                collapsed: false,
                kind: crate::project::ProjectTrackKind::Rack {
                    routing: crate::project::ProjectRackRouting::Broadcast,
                    slots: (0..2).map(|slot| crate::project::ProjectRackTrackSlot {
                        instrument_type: crate::project::ProjectInstrumentType::Sampler,
                        sample_path: Some(sample_path.to_string_lossy().into_owned()),
                        sample_name: Some(format!("replacement-{}", slot + 1)),
                        instrument_name: None,
                    }).collect(),
                },
            },
            rack: crate::project::ProjectRackTrackPattern {
                macros: crate::project::default_project_rack_macros(),
                routing: crate::project::ProjectRackRouting::Broadcast,
                slots: (0..2).map(|slot| crate::project::ProjectRackSlotPattern {
                    id: 0,
                    instrument_type: crate::project::ProjectInstrumentType::Sampler,
                    instrument_run_mode: crate::project::ProjectCustomInstrumentRunMode::Instrument,
                    instrument_base_note_offset: 0.0,
                    choke_group: None,
                    gain: 1.0,
                    pan: 0.0,
                    mute: false,
                    solo: false,
                    enabled: true,
                    max_polyphony: 4,
                    param_plocks: Vec::new(),
                    instrument_slot: crate::project::ProjectEffectSlot::default(),
                    effect_slots: vec![crate::project::ProjectEffectSlot::from(&ott_snapshot)],
                    custom_effects: vec![Some("builtin:OTT".to_string())],
                    track_sound_state: crate::project::ProjectTrackSoundState::default(),
                    sample_path: Some(sample_path.to_string_lossy().into_owned()),
                    sample_name: Some(format!("replacement-{}", slot + 1)),
                }).collect(),
            },
            voice: None,
            sequencers: Vec::new(),
        };
        let sound_path = std::env::temp_dir().join(format!(
            "eseq-sound-rack-history-{}-{}.sound",
            std::process::id(),
            original_effect_id.0,
        ));
        std::fs::write(
            &sound_path,
            serde_json::to_string(&sound).expect("serialize replacement Sound"),
        ).expect("write replacement Sound");
        let _sound_guard = TestProjectFile(sound_path.clone());

        app.load_sound_onto_track(0, &sound_path)
            .expect("replacement Sound should load");
        let replacement = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone().expect("replacement rack should be live");
        assert_eq!(replacement.slots.len(), 2);
        assert_eq!(replacement.slots[0].effect_descriptors[0].name, "OTT");
        let replacement_rack_slot_id = app.device_registry.rack_slot(track_id, 0);
        assert_ne!(replacement_rack_slot_id, original_rack_slot_id);

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let restored = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone().expect("original rack should be restored");
        assert_eq!(restored.slots[0].effect_descriptors[0].name, "Filter");
        assert_eq!(restored.slots[0].effect_slots[0].defaults[2].to_bits(), 2_345.0_f32.to_bits());
        assert_eq!(
            app.device_registry.rack_slot_location(original_rack_slot_id),
            Some((track_id, 0)),
        );
        assert_eq!(
            app.device_registry.rack_audio_effect_location(original_effect_id),
            Some((original_rack_slot_id, 0)),
        );

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let redone = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone().expect("replacement rack should be restored on redo");
        assert_eq!(redone.slots.len(), 2);
        assert_eq!(redone.slots[0].effect_descriptors[0].name, "OTT");
        assert_eq!(
            app.device_registry.rack_slot_location(replacement_rack_slot_id),
            Some((track_id, 0)),
        );
        graph.process_block();
    }

    #[test]
    fn loading_sound_rack_over_custom_instrument_undoes_and_redoes() {
        let graph = TestLiveGraph::new("sound-rack-over-custom-history-test");
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 1);
        let engine_id = app.editor.engine_registry.upsert(EngineDescriptor {
            name: "old".to_string(),
            source: "old.lisp".to_string(),
            manifest: manifest.clone(),
            lib_index: 0,
            shared_runtime: true,
        });
        assert_eq!(engine_id, 0);
        app.editor.instrument_libs.push(lisp_host::test_loaded_dgen_lib());
        install_custom_track_swap_fixture(&mut app, &graph, 1, &manifest, &lib);
        let track_id = app.track_registry.id_at(0).expect("track id");
        let original_name = app.tracks[0].clone();

        let sample_path = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        let sound = crate::project::ProjectSoundPreset {
            version: crate::project::project_file_version(),
            metadata: crate::project::ProjectSoundMetadata {
                name: "Sampler Rack".to_string(),
                tags: Vec::new(),
                author: "test".to_string(),
            },
            track: crate::project::ProjectTrack {
                id: track_id,
                name: None,
                name_user_authored: false,
                color: None,
                collapsed: false,
                kind: crate::project::ProjectTrackKind::Rack {
                    routing: crate::project::ProjectRackRouting::Broadcast,
                    slots: vec![crate::project::ProjectRackTrackSlot {
                        instrument_type: crate::project::ProjectInstrumentType::Sampler,
                        sample_path: Some(sample_path.to_string_lossy().into_owned()),
                        sample_name: Some("rack sample".to_string()),
                        instrument_name: None,
                    }],
                },
            },
            rack: crate::project::ProjectRackTrackPattern {
                macros: crate::project::default_project_rack_macros(),
                routing: crate::project::ProjectRackRouting::Broadcast,
                slots: vec![crate::project::ProjectRackSlotPattern {
                    id: 0,
                    instrument_type: crate::project::ProjectInstrumentType::Sampler,
                    instrument_run_mode:
                        crate::project::ProjectCustomInstrumentRunMode::Instrument,
                    instrument_base_note_offset: 0.0,
                    choke_group: None,
                    gain: 1.0,
                    pan: 0.0,
                    mute: false,
                    solo: false,
                    enabled: true,
                    max_polyphony: 4,
                    param_plocks: Vec::new(),
                    instrument_slot: crate::project::ProjectEffectSlot::default(),
                    effect_slots: Vec::new(),
                    custom_effects: Vec::new(),
                    track_sound_state: crate::project::ProjectTrackSoundState::default(),
                    sample_path: Some(sample_path.to_string_lossy().into_owned()),
                    sample_name: Some("rack sample".to_string()),
                }],
            },
            voice: None,
            sequencers: Vec::new(),
        };
        let sound_path = std::env::temp_dir().join(format!(
            "eseq-sound-rack-over-custom-history-{}.sound",
            std::process::id(),
        ));
        std::fs::write(
            &sound_path,
            serde_json::to_string(&sound).expect("serialize Sound"),
        ).expect("write Sound");
        let _sound_guard = TestProjectFile(sound_path.clone());

        app.load_sound_onto_track(0, &sound_path)
            .expect("Sound rack should replace the custom instrument");
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Rack);

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Custom);
        assert_eq!(app.graph.track_engine_ids[0], Some(engine_id));
        assert_eq!(app.tracks[0], original_name);
        assert!(app.state.pattern.rack_tracks.lock().unwrap()[0].is_none());
        assert_eq!(
            app.graph.engine_node_ids[engine_id]
                .as_ref()
                .expect("retained custom engine should be rebuilt")
                .route_gain_ids[0]
                .len(),
            MAX_VOICES,
        );

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Rack);
        assert_eq!(
            app.state.pattern.rack_tracks.lock().unwrap()[0]
                .as_ref()
                .expect("Sound rack should be restored")
                .slots
                .len(),
            1,
        );
        graph.process_block();
    }

    #[test]
    fn replacing_rack_with_saved_instrument_undoes_and_redoes() {
        let graph = TestLiveGraph::new("rack-to-saved-instrument-history-test");
        let manifest = test_instrument_manifest();
        let mut app = test_app_with_track_count(&graph, 0);
        let sample_path = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample_path.to_path_buf()])
            .expect("rack should be created");
        let original_rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("rack state");
        let source = "target.lisp";
        let engine_id = app.editor.engine_registry.upsert(EngineDescriptor {
            name: "target".to_string(),
            source: source.to_string(),
            manifest,
            lib_index: 0,
            shared_runtime: true,
        });
        app.editor.instrument_libs.push(lisp_host::test_loaded_dgen_lib());

        app.try_swap_track_to_cached_saved_instrument_sync(
            0,
            "target",
            source,
            CustomInstrumentRunMode::Instrument,
        )
        .expect("cached instrument should be found")
        .expect("rack should accept a saved instrument");
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Custom);
        assert_eq!(app.graph.track_engine_ids[0], Some(engine_id));

        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Rack);
        let restored_rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone()
            .expect("undo should restore the rack");
        assert_eq!(restored_rack.slots.len(), original_rack.slots.len());
        assert_eq!(restored_rack.slots[0].sample_id, original_rack.slots[0].sample_id);

        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Custom);
        assert_eq!(app.graph.track_engine_ids[0], Some(engine_id));
        assert!(app.state.pattern.rack_tracks.lock().unwrap()[0].is_none());
        graph.process_block();
    }

    #[test]
    fn rack_to_sampler_conversion_keeps_rack_binding_when_voice_build_fails() {
        let graph = TestLiveGraph::new("rack-to-sampler-conversion-rollback-test");
        let mut app = test_app_with_track_count(&graph, 0);
        let sample = Path::new("../../content/impulses/lexicon-300-rich-plate.wav");
        app.graph_controller()
            .add_sampler_rack_track(&[sample.to_path_buf()])
            .expect("rack should be created");
        let before_nodes = app.graph.track_node_ids[0].rack_slots.clone();
        let before_rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone().expect("rack should be live");
        let buffer_id = crate::instruments::sampler::create_silent_buffer(graph.ptr.0)
            .expect("silent sampler buffer should be created");
        set_test_graph_build_failure_after(4);

        let error = app.graph_controller()
            .replace_unvoiced_track_with_sampler(0, buffer_id, 48_000, "restored")
            .expect_err("injected sampler voice failure should abort conversion");

        assert!(error.contains("injected graph node allocation failure"));
        assert_eq!(app.graph.track_instrument_types[0], InstrumentType::Rack);
        assert_eq!(app.graph.track_node_ids[0].rack_slots.len(), before_nodes.len());
        for (after, before) in app.graph.track_node_ids[0].rack_slots.iter().zip(&before_nodes) {
            assert_eq!(after.sampler_ids, before.sampler_ids);
            assert_eq!(after.sampler_gatepitch_ids, before.sampler_gatepitch_ids);
            assert_eq!(after.sampler_modulator_ids, before.sampler_modulator_ids);
            assert_eq!(after.slot_sum_l_id, before.slot_sum_l_id);
            assert_eq!(after.slot_sum_r_id, before.slot_sum_r_id);
            assert_eq!(after.slot_pan_id, before.slot_pan_id);
        }
        let after_rack = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .clone().expect("rack should remain live");
        assert_eq!(after_rack.slots.len(), before_rack.slots.len());
        assert_eq!(
            after_rack.slots[0].sample_id,
            before_rack.slots[0].sample_id,
        );
        let created_nodes = take_test_graph_build_node_ids();
        assert_eq!(created_nodes.len(), 4);
        assert_eq!(
            take_test_graph_build_rollback_node_ids(),
            created_nodes.iter().rev().copied().collect::<Vec<_>>(),
        );
        graph.process_block();
    }

    #[test]
    fn sampler_to_custom_conversion_keeps_sampler_binding_when_engine_build_fails() {
        let graph = TestLiveGraph::new("sampler-to-custom-conversion-rollback-test");
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller()
            .add_blank_sampler_track()
            .expect("blank sampler track should be created");
        let old_nodes = app.graph.track_node_ids[0].clone();
        let old_slot = EffectSlotSnapshot::capture(&app.state.pattern.instrument_slots[0]);
        let old_buffer_id = app.graph.track_buffer_ids[0];
        set_test_graph_build_failure_after(4);

        let error = app
            .graph_controller()
            .replace_track_with_custom_instrument(
                0,
                "new",
                0,
                &manifest,
                &lib,
                CustomInstrumentRunMode::Instrument,
            )
            .expect_err("injected engine failure should abort sampler conversion");

        assert!(error.contains("injected graph node allocation failure"));
        assert_eq!(
            app.graph.track_instrument_types,
            vec![InstrumentType::Sampler]
        );
        assert_eq!(app.graph.track_engine_ids, vec![None]);
        assert_eq!(app.graph.track_buffer_ids, vec![old_buffer_id]);
        assert_eq!(
            app.graph.track_node_ids[0].sampler_ids,
            old_nodes.sampler_ids
        );
        assert_eq!(
            app.graph.track_node_ids[0].sampler_gatepitch_ids,
            old_nodes.sampler_gatepitch_ids
        );
        assert_eq!(
            app.graph.track_node_ids[0].sampler_modulator_ids,
            old_nodes.sampler_modulator_ids
        );
        assert_test_slot_snapshot_eq(
            &EffectSlotSnapshot::capture(&app.state.pattern.instrument_slots[0]),
            &old_slot,
        );
        assert!(app.graph.engine_node_ids[0].is_none());
        let created_nodes = take_test_graph_build_node_ids();
        assert_eq!(created_nodes.len(), 4);
        assert_eq!(
            take_test_graph_build_rollback_node_ids(),
            created_nodes.iter().rev().copied().collect::<Vec<_>>()
        );
        graph.process_block();
    }

    #[test]
    fn custom_track_converts_to_sampler_without_replacing_its_shell() {
        let graph = TestLiveGraph::new("custom-to-sampler-conversion-test");
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 1);
        install_custom_track_swap_fixture(&mut app, &graph, 1, &manifest, &lib);
        let voice_sum_id = app.graph.track_node_ids[0].voice_sum_id;
        let voice_sum_r_id = app.graph.track_node_ids[0].voice_sum_r_id;
        let buffer_id = crate::instruments::sampler::create_silent_buffer(graph.ptr.0)
            .expect("silent sampler buffer should be created");

        let summary = app
            .graph_controller()
            .convert_custom_track_to_sampler(0, buffer_id, 48_000, "snare")
            .expect("custom track should convert to a sampler");

        // Scene pattern + track-sound carrier.
        assert_eq!(summary.patterns_reset, 2);
        assert_eq!(app.tracks, vec!["snare".to_string()]);
        assert_eq!(
            app.graph.track_instrument_types,
            vec![InstrumentType::Sampler]
        );
        assert_eq!(app.graph.track_engine_ids, vec![None]);
        assert_eq!(app.graph.track_node_ids[0].voice_sum_id, voice_sum_id);
        assert_eq!(app.graph.track_node_ids[0].voice_sum_r_id, voice_sum_r_id);
        assert_eq!(app.graph.track_node_ids[0].sampler_ids.len(), MAX_VOICES);
        assert_eq!(app.graph.track_voice_lids[0].len(), MAX_VOICES);
        assert_eq!(app.graph.track_buffer_ids[0], buffer_id);
        assert_eq!(app.graph.track_sample_rates[0], 48_000);
        assert!(app.graph.engine_node_ids[0].is_none());
        assert_eq!(
            app.state.runtime.voice_counts.load(0, Ordering::Acquire),
            MAX_VOICES as u32
        );
        assert_eq!(
            app.state.export_pattern_repository()[0].sample_ids[0],
            (buffer_id, "snare".to_string(), 48_000)
        );

        let sample_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../content/impulses/lexicon-300-rich-plate.wav");
        app.sampler_paths.push(Some(sample_path.clone()));
        app.register_loaded_sample_path("snare", buffer_id, sample_path.clone());
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should follow the Unix epoch")
            .as_nanos();
        let project_name = format!(
            "__test-custom-to-sampler-roundtrip-{}-{nonce}",
            std::process::id()
        );
        let captured = app
            .capture_project(&project_name)
            .expect("converted sampler project should capture");
        let project_path = crate::project::save_project(&project_name, &captured)
            .expect("converted sampler project should save");
        let _cleanup = TestProjectFile(project_path);
        let restored = crate::project::load_project(&project_name)
            .expect("converted sampler project should load");
        assert!(matches!(
            restored.tracks.as_slice(),
            [crate::project::ProjectTrack {
                kind: crate::project::ProjectTrackKind::Sampler { sample_path: restored_path },
                ..
            }] if restored_path.as_deref() == Some(sample_path.to_string_lossy().as_ref())
        ));
        graph.process_block();
    }

    #[test]
    fn custom_to_sampler_conversion_keeps_custom_binding_when_voice_build_fails() {
        let graph = TestLiveGraph::new("custom-to-sampler-conversion-rollback-test");
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 1);
        install_custom_track_swap_fixture(&mut app, &graph, 1, &manifest, &lib);
        let old_slot = EffectSlotSnapshot::capture(&app.state.pattern.instrument_slots[0]);
        let old_sum = app.graph.track_node_ids[0].voice_sum_id;
        let buffer_id = crate::instruments::sampler::create_silent_buffer(graph.ptr.0)
            .expect("silent sampler buffer should be created");
        set_test_graph_build_failure_after(4);

        let error = app
            .graph_controller()
            .convert_custom_track_to_sampler(0, buffer_id, 48_000, "snare")
            .expect_err("injected sampler voice failure should abort conversion");

        assert!(error.contains("injected graph node allocation failure"));
        assert_eq!(
            app.graph.track_instrument_types,
            vec![InstrumentType::Custom]
        );
        assert_eq!(app.graph.track_engine_ids, vec![Some(0)]);
        assert_eq!(app.graph.track_node_ids[0].voice_sum_id, old_sum);
        assert!(app.graph.track_node_ids[0].sampler_ids.is_empty());
        assert_eq!(app.graph.track_buffer_ids, vec![-1]);
        assert_eq!(app.state.runtime.voice_counts.load(0, Ordering::Acquire), 0);
        assert_test_slot_snapshot_eq(
            &EffectSlotSnapshot::capture(&app.state.pattern.instrument_slots[0]),
            &old_slot,
        );
        let old_engine = app.graph.engine_node_ids[0]
            .as_ref()
            .expect("old custom engine should remain live");
        assert_eq!(old_engine.route_gain_ids[0].len(), MAX_VOICES);
        let created_nodes = take_test_graph_build_node_ids();
        assert_eq!(created_nodes.len(), 4);
        assert_eq!(
            take_test_graph_build_rollback_node_ids(),
            created_nodes.iter().rev().copied().collect::<Vec<_>>()
        );
        graph.process_block();
    }

    #[test]
    fn project_roundtrip_persists_swapped_custom_instrument() {
        let graph = TestLiveGraph::new("custom-track-swap-project-roundtrip-test");
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 1);
        for (expected_id, name) in ["core/drift", "core/operator"].into_iter().enumerate() {
            let engine_id = app.editor.engine_registry.upsert(EngineDescriptor {
                name: name.to_string(),
                source: format!("{name}.lisp"),
                manifest: manifest.clone(),
                lib_index: 0,
                shared_runtime: true,
            });
            assert_eq!(engine_id, expected_id);
        }
        install_custom_track_swap_fixture(&mut app, &graph, 1, &manifest, &lib);
        app.editor
            .instrument_libs
            .push(lisp_host::test_loaded_dgen_lib());

        app.apply_recorded_instrument_binding_mutation(0, "Replace instrument", |app| {
            app.graph_controller().swap_custom_track_instrument(
                0, "core/operator", 1, &manifest, &lib, CustomInstrumentRunMode::Instrument,
            )
        })
            .expect("track should swap before saving");
        assert_eq!(app.graph.track_engine_ids, vec![Some(1)]);

        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should follow the Unix epoch")
            .as_nanos();
        assert!(matches!(
            crate::app::edit::undo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let undo_project_name = format!(
            "__test-instrument-swap-undo-roundtrip-{}-{nonce}",
            std::process::id()
        );
        let undo_captured = app
            .capture_project(&undo_project_name)
            .expect("undone project should capture");
        let undo_project_path = crate::project::save_project(&undo_project_name, &undo_captured)
            .expect("undone project should save");
        let _undo_cleanup = TestProjectFile(undo_project_path);
        let undo_restored = crate::project::load_project(&undo_project_name)
            .expect("undone project should load");
        assert!(matches!(
            undo_restored.tracks.as_slice(),
            [crate::project::ProjectTrack {
                kind: crate::project::ProjectTrackKind::Custom { instrument_name },
                ..
            }] if *instrument_name == lisp_host::qualify_instrument_id("core/drift").unwrap()
        ));
        assert!(matches!(
            crate::app::edit::redo(&mut app),
            crate::app::history::HistoryReplay::Applied(_)
        ));
        let project_name = format!(
            "__test-instrument-swap-roundtrip-{}-{nonce}",
            std::process::id()
        );
        let captured = app
            .capture_project(&project_name)
            .expect("swapped project should capture");
        let project_path = crate::project::save_project(&project_name, &captured)
            .expect("swapped project should save");
        let _cleanup = TestProjectFile(project_path);
        let restored =
            crate::project::load_project(&project_name).expect("swapped project should load");

        assert!(matches!(
            restored.tracks.as_slice(),
            [crate::project::ProjectTrack {
                kind: crate::project::ProjectTrackKind::Custom { instrument_name },
                ..
            }] if *instrument_name == lisp_host::qualify_instrument_id("core/operator").unwrap()
        ));
        graph.process_block();
    }

    #[test]
    fn swap_custom_track_leaves_old_binding_intact_when_new_engine_build_fails() {
        let graph = TestLiveGraph::new("custom-track-swap-failure-test");
        let manifest = test_instrument_manifest();
        let lib = lisp_host::test_loaded_dgen_lib();
        let mut app = test_app_with_track_count(&graph, 1);
        install_custom_track_swap_fixture(&mut app, &graph, 1, &manifest, &lib);
        let macro_id = app
            .macro_engine
            .create_macro("failed swap", MacroKind::Mapped)
            .expect("macro id");
        app.macro_engine
            .add_mapping(
                macro_id,
                MacroMapping::new_resolved(
                    0,
                    ParamTarget::InstrumentParam {
                        param: "old tone".to_string(),
                        param_id: None,
                    },
                    Some(0),
                    0.0,
                    1.0,
                    MacroCurve::Linear,
                )
                .expect("instrument mapping"),
            )
            .expect("instrument mapping should attach");
        let old_slot = EffectSlotSnapshot::capture(&app.state.pattern.instrument_slots[0]);
        set_test_graph_build_failure_after(4);

        let error = app
            .graph_controller()
            .swap_custom_track_instrument(
                0,
                "new",
                1,
                &manifest,
                &lib,
                CustomInstrumentRunMode::Instrument,
            )
            .expect_err("injected engine build failure should abort the swap");
        assert!(error.contains("injected graph node allocation failure"));
        assert_eq!(app.graph.track_engine_ids, vec![Some(0)]);
        assert_eq!(
            app.state.runtime.track_engine_ids[0].load(Ordering::Acquire),
            0
        );
        assert_test_slot_snapshot_eq(
            &EffectSlotSnapshot::capture(&app.state.pattern.instrument_slots[0]),
            &old_slot,
        );
        assert_eq!(
            app.macro_engine
                .macro_definition(macro_id)
                .expect("failed swap must preserve the macro")
                .mappings
                .len(),
            1,
            "failed swap must preserve the old instrument mapping"
        );
        let old_engine = app.graph.engine_node_ids[0]
            .as_ref()
            .expect("old engine runtime must remain live");
        assert_eq!(old_engine.route_gain_ids[0].len(), MAX_VOICES);
        assert!(app.graph.engine_node_ids[1].is_none());
        graph.process_block();
    }

    #[test]
    fn connect_engine_to_track_rolls_back_every_graph_edit_before_publication() {
        let graph = TestLiveGraph::new("engine-route-rollback-test");
        let mut app = test_app(&graph);
        let targets = install_test_engine(&mut app, &graph);
        set_test_graph_build_failure_after(3);

        let error = {
            let _batch = GraphEditBatchGuard::new(graph.ptr.0);
            connect_test_engine(&mut app, &targets)
                .expect_err("injected route construction failure should be returned")
        };
        assert!(error.contains("injected graph node allocation failure"));

        let engine = app.graph.engine_node_ids[0]
            .as_ref()
            .expect("test engine should remain registered");
        assert!(engine.route_gain_ids[0].is_empty());
        assert!(engine.ext_route_gain_ids[0].is_empty());
        for voice in 0..MAX_VOICES {
            assert_eq!(
                app.state.runtime.engine_route_lids[0][voice][0].load(Ordering::Acquire),
                0
            );
            assert_eq!(
                app.state.runtime.engine_route_lids_r[0][voice][0].load(Ordering::Acquire),
                0
            );
            for input in 0..EXT_MOD_INPUT_COUNT {
                assert_eq!(
                    app.state.runtime.engine_ext_route_lids[0][voice][0][input]
                        .load(Ordering::Acquire),
                    0
                );
            }
        }

        let created_nodes = take_test_graph_build_node_ids();
        let rolled_back_nodes = take_test_graph_build_rollback_node_ids();
        assert_eq!(created_nodes.len(), 3);
        assert_eq!(
            rolled_back_nodes,
            created_nodes.iter().rev().copied().collect::<Vec<_>>()
        );
        let created_connections = take_test_graph_build_connections();
        let rolled_back_connections = take_test_graph_build_rollback_connections();
        assert!(!created_connections.is_empty());
        assert_eq!(
            rolled_back_connections,
            created_connections
                .iter()
                .rev()
                .copied()
                .collect::<Vec<_>>()
        );

        for &node_id in &created_nodes {
            assert!(unsafe { crate::audiograph::add_node_to_watchlist(graph.ptr.0, node_id) });
        }
        let probe_id = graph.add_gain(0.75, "post_rollback_probe");
        assert!(
            probe_id > *created_nodes.iter().max().unwrap(),
            "compensating rollback must not reuse logical IDs that were already queued"
        );
        assert!(unsafe { crate::audiograph::add_node_to_watchlist(graph.ptr.0, probe_id) });
        let mut observed_probe_gain = None;
        for _ in 0..4 {
            graph.process_block();
            let mut state = [0.0_f32; 1];
            let mut state_size = 0;
            let copied = unsafe {
                crate::audiograph::get_node_state_into(
                    graph.ptr.0,
                    probe_id,
                    state.as_mut_ptr().cast(),
                    std::mem::size_of_val(&state),
                    &mut state_size,
                )
            };
            if copied {
                assert_eq!(state_size, std::mem::size_of_val(&state));
                observed_probe_gain = Some(state[0]);
                break;
            }
        }
        assert_eq!(observed_probe_gain, Some(0.75));
        for node_id in created_nodes {
            let mut state = [0.0_f32; 1];
            let mut state_size = 0;
            let copied = unsafe {
                crate::audiograph::get_node_state_into(
                    graph.ptr.0,
                    node_id,
                    state.as_mut_ptr().cast(),
                    std::mem::size_of_val(&state),
                    &mut state_size,
                )
            };
            assert!(!copied, "rolled-back node {node_id} must not remain live");
            assert_eq!(state_size, 0);
        }
    }

    #[test]
    fn connect_engine_to_track_commits_complete_voice_routes_at_once() {
        let graph = TestLiveGraph::new("engine-route-commit-test");
        let mut app = test_app(&graph);
        let targets = install_test_engine(&mut app, &graph);
        begin_test_graph_build_capture();

        {
            let _batch = GraphEditBatchGuard::new(graph.ptr.0);
            connect_test_engine(&mut app, &targets).expect("complete route build should succeed");
        }

        let engine = app.graph.engine_node_ids[0]
            .as_ref()
            .expect("test engine should remain registered");
        assert_eq!(engine.route_gain_ids[0].len(), MAX_VOICES);
        assert_eq!(engine.ext_route_gain_ids[0].len(), MAX_VOICES);
        for voice in 0..MAX_VOICES {
            let [left_id, right_id] = engine.route_gain_ids[0][voice];
            assert!(left_id > 0);
            assert!(right_id > 0);
            assert_eq!(
                app.state.runtime.engine_route_lids[0][voice][0].load(Ordering::Acquire),
                left_id as u64
            );
            assert_eq!(
                app.state.runtime.engine_route_lids_r[0][voice][0].load(Ordering::Acquire),
                right_id as u64
            );
            for input in 0..EXT_MOD_INPUT_COUNT {
                let ext_id = engine.ext_route_gain_ids[0][voice][input];
                assert!(ext_id > 0);
                assert_eq!(
                    app.state.runtime.engine_ext_route_lids[0][voice][0][input]
                        .load(Ordering::Acquire),
                    ext_id as u64
                );
            }
        }

        assert_eq!(
            take_test_graph_build_node_ids().len(),
            MAX_VOICES * (2 + EXT_MOD_INPUT_COUNT)
        );
        assert!(!take_test_graph_build_connections().is_empty());
        assert!(take_test_graph_build_rollback_node_ids().is_empty());
        assert!(take_test_graph_build_rollback_connections().is_empty());
        graph.process_block();
    
    }

    /// FX panel device meters (eseq-fno6): a rack slot's panner, its slot
    /// effect and the rack's track panner each report the audio through them.
    #[test]
    fn rack_slot_device_meters_see_slot_audio() {
        let graph = TestLiveGraph::new("rack-slot-device-meters");
        let mut app = test_app_with_track_count(&graph, 0);
        app.graph_controller().add_blank_sampler_track().expect("add track");
        app.graph_controller()
            .group_track_to_instrument_rack(0)
            .expect("group into instrument rack");
        let effect_slot = app
            .add_builtin_rack_slot_effect_sync(0, 0, "Filter")
            .expect("rack slot should accept Filter");
        let effect_node = app.state.pattern.rack_tracks.lock().unwrap()[0]
            .as_ref()
            .expect("rack state")
            .slots[0]
            .effect_slots[effect_slot]
            .node_id as i32;
        let track_nodes = app.graph.track_node_ids[0].clone();
        let slot_nodes = track_nodes.rack_slots[0].clone();
        let source_l = graph.add_constant_source("rack_meter_source_l");
        let source_r = graph.add_constant_source("rack_meter_source_r");
        unsafe {
            crate::audiograph::graph_connect(graph.ptr.0, source_l, 0, slot_nodes.slot_sum_l_id, 0);
            crate::audiograph::graph_connect(graph.ptr.0, source_r, 0, slot_nodes.slot_sum_r_id, 0);
        }
        let nodes = [
            ("slot panner", slot_nodes.slot_pan_id),
            ("slot effect", effect_node),
            ("track panner", track_nodes.pan_id),
        ];
        let slots: Vec<i32> = nodes
            .iter()
            .map(|(name, node)| {
                let slot = unsafe { crate::audiograph::graph_node_meter_attach(graph.ptr.0, *node) };
                assert!(slot >= 0, "{name} meter slot");
                slot
            })
            .collect();
        for _ in 0..8 {
            graph.process_block();
        }
        let slot_pan_peak = graph
            .read_panner_state(slot_nodes.slot_pan_id)
            .expect("watched slot panner")[crate::effects::stereo_panner::STATE_PEAK_L];
        for ((name, node), slot) in nodes.iter().zip(&slots) {
            let (mut l, mut r, mut blocks) = (0.0f32, 0.0f32, 0u32);
            unsafe {
                crate::audiograph::graph_node_meter_take(graph.ptr.0, *slot, &mut l, &mut r, &mut blocks)
            };
            assert!(
                blocks > 0 && l > 0.01,
                "{name} (node {node}) metered blocks={blocks} l={l} r={r}; slot panner state peak={slot_pan_peak}"
            );
        }
    }
