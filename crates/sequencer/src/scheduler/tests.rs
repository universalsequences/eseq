    use super::{
        apply_fit_to_scale_to_trigger, apply_neuron_output_overrides, delayed_step_sample_time,
        enqueue_resolved_trigger, enqueue_step_event_with_midi_fx, invoke_process_cascade,
        midi_fx_window_events_from_step, process_apply_concrete_target_write,
        process_device_write_value, quantized_live_tick_sample,
        reconcile_graph_runtimes, resolve_effect_defaults, resolve_effect_params,
        resolve_effect_plocks, resolve_instrument_plocks,
        reconcile_playing_topology_change, resolve_sampler_params, resolve_track_send_params,
        resolved_slot_param_value, run_midi_fx_chain_for_track, schedule_playing_lookahead,
        should_reload_neural_runtime, topology_edit_frontier_drained,
        swing_delay_samples_from_quarter, swung_network_sample_time,
        track_active_note_spans_at_beat,
        track_note_spans_for_trigger, upsert_effect_params, EmittedNetworkEventSource,
        LiveMidiFxTrackState, MidiFxEvent, ProcessTargetOverlay,
        MidiFxQuantizerState, SchedulerLookaheadState, SnapshotSequencerClock,
    };
    use crate::accumulator::ResolvedStep;
    use crate::effects::{
        EffectDescriptor, ParamDescriptor, ParamKind, ParamScaling, TensorParamDescriptor,
    };
    use crate::graph::{
        EdgeSetSpec, GraphDurationSpec, GraphEdge, GraphEmission, GraphManifest, GraphNode,
        GraphPayload, GraphRuntime, NodeEval, NodeFire, NodeProto, ParamSpec,
        ProjectGraphEdgeParamOverride, ProjectGraphNodeIntrinsicOverride,
        ProjectGraphNodeParamOverride, ProjectGraphOverrides, ProjectGraphRouteOverride,
        ProjectGraphSeedFrom, SeedFrom, ShapeSpec, Topology,
    };
    use crate::lisp_host;
    use crate::neural::{
        NeuralMaxPolySelection, NeuralOutput, ParamNodeId, ProjectEffectParamOverride,
        ProjectNeuralNetwork, ProjectNeuron, ProjectParamOverride,
    };
    use crate::scheduled_event::{
        resolved_chord_transpose, EventSource, ScheduledChordData, ScheduledEffectParam,
        ScheduledEventKind, ScheduledEventQueue, ScheduledInstrumentParam,
        ScheduledInstrumentParamTarget, ScheduledInstrumentParams, ScheduledInstrumentTensorParams,
        ScheduledSamplerParams, StepEvent,
    };
    use crate::sequencer::{
        default_empty_effect_chain, SequencerState, StepParam, SwingResolution, Timebase,
        MAX_STEPS, MAX_TRACKS,
    };
    use eseqlisp::vm::Value;
    use eseqlisp::Runtime;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn track_send_plock_resolves_at_step_and_restores_pattern_baseline() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let destination = crate::sequencer::BusId::DEFAULT_A;
        state.pattern.track_params[0].set_sends(vec![crate::sequencer::TrackSendSnapshot {
            destination,
            amount: 0.2,
        }]);
        state.pattern.track_send_plocks[0].set(3, destination, 0.85);
        state.set_track_send_runtime_targets(0, vec![crate::sequencer::TrackSendRuntimeTarget {
            destination,
            left_id: 700,
            right_id: 701,
        }]);
        let snapshot = state.publish_scheduler_snapshot();

        let locked = resolve_track_send_params(&snapshot, 0, 3);
        assert_eq!(
            locked.iter().map(|param| (param.logical_id, param.value)).collect::<Vec<_>>(),
            vec![(700, 0.85), (701, 0.85)],
        );
        let restored = resolve_track_send_params(&snapshot, 0, 4);
        assert_eq!(
            restored.iter().map(|param| (param.logical_id, param.value)).collect::<Vec<_>>(),
            vec![(700, 0.2), (701, 0.2)],
        );
    }

    #[test]
    fn process_bus_send_write_overrides_the_scheduled_send_level() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let destination = crate::sequencer::BusId::DEFAULT_A;
        state.pattern.track_params[0].set_sends(vec![crate::sequencer::TrackSendSnapshot {
            destination,
            amount: 0.2,
        }]);
        state.pattern.track_send_plocks[0].set(3, destination, 0.85);
        state.set_track_send_runtime_targets(0, vec![crate::sequencer::TrackSendRuntimeTarget {
            destination,
            left_id: 700,
            right_id: 701,
        }]);
        let snapshot = state.publish_scheduler_snapshot();
        let target = crate::process::ParamTarget::BusSend { bus: destination.0 };
        let write = |op, value| crate::process::ProcessTargetWrite {
            port: "out".to_string(),
            target: None,
            op,
            value,
        };
        let mut resolved = crate::generator::default_resolved();

        // Add builds on the mixer baseline and pins the result: dispatch must
        // not re-read the live cell and undo the write.
        let mut overlay = ProcessTargetOverlay::default();
        process_apply_concrete_target_write(
            &snapshot, &[], 0, 0, &mut resolved, &mut overlay, &target,
            &write(crate::process::ProcessTargetOp::Add, 0.5),
        );
        let mut params = resolve_track_send_params(&snapshot, 0, 0);
        upsert_effect_params(&mut params, overlay.effect_params.clone());
        assert_eq!(
            params.iter().map(|param| (param.logical_id, param.value)).collect::<Vec<_>>(),
            vec![(700, 0.7), (701, 0.7)],
        );
        assert!(params.iter().all(|param| param.live_value.is_none()));
        assert_eq!(
            overlay.send_effective,
            vec![crate::process::ProcessEffectiveSend {
                bus: destination.0,
                base: 0.2,
                value: 0.7,
                clamped: false,
            }]
        );

        // A step lock is the base on a locked step; the sum clamps to 1.
        let mut overlay = ProcessTargetOverlay::default();
        process_apply_concrete_target_write(
            &snapshot, &[], 0, 3, &mut resolved, &mut overlay, &target,
            &write(crate::process::ProcessTargetOp::Add, 0.5),
        );
        assert!(overlay.effect_params.iter().all(|param| param.value == 1.0));
        assert!(overlay.send_effective[0].clamped);

        // Set replaces outright, and a second write in the same fire chains
        // on the first.
        let mut overlay = ProcessTargetOverlay::default();
        process_apply_concrete_target_write(
            &snapshot, &[], 0, 0, &mut resolved, &mut overlay, &target,
            &write(crate::process::ProcessTargetOp::Set, 0.3),
        );
        process_apply_concrete_target_write(
            &snapshot, &[], 0, 0, &mut resolved, &mut overlay, &target,
            &write(crate::process::ProcessTargetOp::Add, 0.1),
        );
        assert!(overlay
            .effect_params
            .iter()
            .all(|param| (param.value - 0.4).abs() < 1.0e-6));

        // A bus the track does not route to is skipped, not invented.
        let mut overlay = ProcessTargetOverlay::default();
        process_apply_concrete_target_write(
            &snapshot, &[], 0, 0, &mut resolved, &mut overlay,
            &crate::process::ParamTarget::BusSend { bus: crate::sequencer::BusId::DEFAULT_B.0 },
            &write(crate::process::ProcessTargetOp::Set, 0.3),
        );
        assert!(overlay.effect_params.is_empty());
    }

    #[test]
    fn queued_track_send_events_restore_the_latest_live_baseline() {
        let state = SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        );
        let destination = crate::sequencer::BusId::DEFAULT_A;
        state.pattern.track_params[0].set_sends(vec![crate::sequencer::TrackSendSnapshot {
            destination,
            amount: 0.2,
        }]);
        state.pattern.track_send_plocks[0].set(3, destination, 0.85);
        state.set_track_send_runtime_targets(0, vec![crate::sequencer::TrackSendRuntimeTarget {
            destination,
            left_id: 700,
            right_id: 701,
        }]);
        let stale_snapshot = state.publish_scheduler_snapshot();

        // These model an already queued locked step followed by its baseline
        // restoration. No scheduler snapshot is published for the mixer edit.
        let locked = resolve_track_send_params(&stale_snapshot, 0, 3);
        let restored = resolve_track_send_params(&stale_snapshot, 0, 4);
        state.pattern.track_params[0].set_sends(vec![crate::sequencer::TrackSendSnapshot {
            destination,
            amount: 0.65,
        }]);

        assert!(locked.iter().all(|param| param.current_value() == 0.85));
        assert!(restored.iter().all(|param| param.current_value() == 0.65));

        // Publishing an unrelated track mutation must neither be required for
        // correctness nor detach queued restorations from the live authority.
        state.toggle_step_and_clear_plocks(1, 0);
        let _unrelated_snapshot = state.publish_scheduler_snapshot();
        state.pattern.track_params[0].set_sends(vec![crate::sequencer::TrackSendSnapshot {
            destination,
            amount: 0.4,
        }]);
        assert!(locked.iter().all(|param| param.current_value() == 0.85));
        assert!(restored.iter().all(|param| param.current_value() == 0.4));
        // A scene with no send must silence already queued baseline restores.
        state.pattern.track_params[0].set_sends(Vec::new());
        assert!(locked.iter().all(|param| param.current_value() == 0.85));
        assert!(restored.iter().all(|param| param.current_value() == 0.0));
    }

    #[test]
    fn scheduler_events_apply_track_send_plock_then_restore_latest_live_baseline() {
        // schedule_playing_lookahead needs the scheduler thread's stack budget.
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            let destination = crate::sequencer::BusId::DEFAULT_A;
            state.pattern.track_params[0].set_sends(vec![crate::sequencer::TrackSendSnapshot {
                destination,
                amount: 0.0,
            }]);
            state.pattern.track_send_plocks[0].set(1, destination, 0.8);
            state.set_track_send_runtime_targets(0, vec![crate::sequencer::TrackSendRuntimeTarget {
                destination,
                left_id: 700,
                right_id: 701,
            }]);
            for step in 0..3 {
                state.toggle_step_and_clear_plocks(0, step);
            }
            // Toggling an empty step clears its complete payload, so stamp the lock
            // after activating the step exactly as the authoring command does.
            state.pattern.track_send_plocks[0].set(1, destination, 0.8);
            state.toggle_play();
            let snapshot = state.publish_scheduler_snapshot();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let queue = ScheduledEventQueue::<64>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut scratch_runtime = None;
            let samples_per_quarter = 48_000.0 * 60.0 / snapshot.transport.bpm as f64;

            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                24_000,
                24_000,
                12_000,
                samples_per_quarter,
                0,
                false,
                false,
            );

            // Reproduce the command race after lookahead has queued all three
            // events. This is the state mutation performed by SetTrackSends;
            // it deliberately does not publish another scheduler snapshot.
            state.pattern.track_params[0].set_sends(vec![crate::sequencer::TrackSendSnapshot {
                destination,
                amount: 0.35,
            }]);

            let mut values = Vec::new();
            while let Some(event) = queue.pop_owned() {
                if let ScheduledEventKind::ResolvedTrigger { step, effect_params, .. } = event.kind {
                    let value = effect_params.iter()
                        .find(|param| param.logical_id == 700)
                        .map(ScheduledEffectParam::current_value);
                    values.push((step, value));
                }
            }
            assert!(values.contains(&(0, Some(0.35))), "step 0 live baseline missing: {values:?}");
            assert!(values.contains(&(1, Some(0.8))), "step 1 send p-lock missing: {values:?}");
            assert!(values.contains(&(2, Some(0.35))), "step 2 latest restore missing: {values:?}");
        });
    }

    #[test]
    fn topology_delete_waits_for_existing_lookahead_frontier() {
        assert!(!topology_edit_frontier_drained(11_999, 12_000));
        assert!(topology_edit_frontier_drained(12_000, 12_000));
        assert!(topology_edit_frontier_drained(12_001, 12_000));
    }

    #[test]
    fn additive_track_topology_preserves_existing_lookahead_and_schedules_new_lane() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                3,
                vec![
                    default_empty_effect_chain(),
                    default_empty_effect_chain(),
                    default_empty_effect_chain(),
                ],
            ));
            for track in 0..3 {
                for step in 0..MAX_STEPS {
                    state.pattern.patterns[track].set_step_active(step, true);
                }
            }
            state.transport.playing.store(true, Ordering::Relaxed);

            let published = state.publish_scheduler_snapshot();
            let mut initial = (*published).clone();
            initial.tracks.truncate(2);
            initial.transport.num_tracks = 2;
            let initial = Arc::new(initial);
            let queue = ScheduledEventQueue::<32>::new();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut scratch_runtime = None;
            let samples_per_quarter = 48_000.0 * 60.0 / initial.transport.bpm as f64;

            let first = schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &initial,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                initial.transport.pattern_epoch,
                0,
                6_000,
                48_000,
                6_000,
                samples_per_quarter,
                0,
                false,
                false,
            );
            let old_frontier = first.scheduled_until_sample;

            let added = state.publish_event_compatible_topology();
            assert_eq!(
                added.transport.pattern_epoch, initial.transport.pattern_epoch,
                "an additive topology publication must keep queued event epochs valid"
            );
            let mut scheduled_until_sample = old_frontier;
            reconcile_playing_topology_change(
                &mut scheduler,
                &state,
                &added,
                &queue,
                old_frontier,
                &mut scheduled_until_sample,
                2,
                initial.transport.pattern_epoch,
            );
            assert_eq!(
                scheduled_until_sample, old_frontier,
                "additive growth must preserve the existing scheduling frontier"
            );

            let second = schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &added,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                added.transport.pattern_epoch,
                old_frontier,
                6_000,
                48_000,
                6_000,
                samples_per_quarter,
                scheduled_until_sample,
                false,
                false,
            );
            assert!(second.scheduled_until_sample > old_frontier);

            let mut saw_preserved = [false; 2];
            let mut saw_new_track = false;
            while let Some(event) = queue.pop_owned() {
                assert_eq!(
                    event.pattern_epoch, added.transport.pattern_epoch,
                    "the audio callback must accept events across the additive publication"
                );
                if let ScheduledEventKind::ResolvedTrigger { track, .. } = event.kind {
                    if track < 2 && event.sample_time < old_frontier {
                        saw_preserved[track] = true;
                    }
                    if track == 2 && event.sample_time >= old_frontier {
                        saw_new_track = true;
                    }
                }
            }
            assert_eq!(saw_preserved, [true, true], "existing tracks lost queued events");
            assert!(saw_new_track, "the appended track never joined scheduling");
        });
    }

    fn test_resolved_step() -> ResolvedStep {
        ResolvedStep {
            duration: 1.0,
            velocity: 1.0,
            speed: 1.0,
            aux_a: 0.0,
            aux_b: 0.0,
            transpose: 0.0,
            pan: 0.0,
            chop: 1.0,
            retrig: crate::sequencer::StepParam::Retrig.default_value(),
            retrig_rate: crate::sequencer::StepParam::RetrigRate.default_value(),
            variant: 0.0,
        }
    }

    #[test]
    fn macro_snapshot_is_masked_by_plock_and_process_add_reads_effective_default() {
        let descriptor = ParamDescriptor {
            name: "cutoff".to_string(),
            min: 0.0,
            max: 1.0,
            default: 0.2,
            kind: ParamKind::Continuous { unit: None },
            scaling: ParamScaling::Linear,
            node_param_idx: 7,
            node_param_span: 1,
            percent_ratio: false,
            host_control: None,
            ui_metadata: None,
        };
        let effect = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "filter".to_string(),
            input_channels: 2,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![descriptor.clone()],
        });
        let state = SequencerState::new(
            1,
            vec![vec![crate::effects::EffectSlotState::new(&effect, 11)]],
        );
        let live_slot = &state.pattern.effect_chains[0][0];
        live_slot.set_plock(3, 0, 0.9);

        let param_id = live_slot.param_node_id(0);
        let target = crate::process::ParamTarget::EffectParam {
            slot: 0,
            effect: effect.name.clone(),
            param: descriptor.name.clone(),
            param_id,
        };
        let key = crate::macro_engine::MacroParamKey::for_effect(0, 0, 0, param_id);
        let mut macros = crate::macro_engine::MacroEngine::default();
        let macro_id = macros
            .create_macro("push", crate::macro_engine::MacroKind::Mapped)
            .unwrap();
        macros
            .add_mapping(
                macro_id,
                crate::macro_engine::MacroMapping::new(
                    0,
                    target,
                    0.0,
                    0.8,
                    crate::macro_engine::MacroCurve::Linear,
                )
                .unwrap(),
            )
            .unwrap();
        macros.set_value(macro_id, 1.0);
        assert_eq!(macros.override_value(&key), Some(0.8));

        let snapshot = state.publish_macro_overrides(macros.override_snapshot());
        let slot = &snapshot.tracks[0].effect_slots[0];

        assert_eq!(resolved_slot_param_value(&slot, 3, 0, 0.0), 0.9);
        assert_eq!(resolved_slot_param_value(&slot, 0, 0, 0.0), 0.8);
        assert!(
            (process_device_write_value(
                &descriptor,
                resolved_slot_param_value(&slot, 0, 0, 0.0),
                crate::process::ProcessTargetOp::Add,
                0.1,
            ) - 0.9)
                .abs()
                < 1.0e-6,
            "scheduler Add writes must build on the macro-effective default"
        );

        macros.release(macro_id);
        let snapshot = state.publish_macro_overrides(macros.override_snapshot());
        assert_eq!(
            resolved_slot_param_value(&snapshot.tracks[0].effect_slots[0], 0, 0, 0.0),
            0.2,
            "releasing the macro must restore the persisted default in playback snapshots"
        );
    }

    /// An inactive step on an Instrument Rack track gets a `RackParams`
    /// event only when the rack has a p-lock there or a rack-macro print
    /// latch is held for the track.
    #[test]
    fn rack_off_step_needs_a_lock_or_a_print_latch() {
        let state = SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        );
        let mut macros = crate::sequencer::default_rack_macros();
        macros[2].plocks[6] = Some(0.5);
        state.set_rack_track_for_all_pattern_snapshots(
            0,
            crate::sequencer::RackTrackSnapshot::new(Vec::new(), macros),
        );
        let snapshot = state.publish_scheduler_snapshot();

        assert!(super::lookahead::rack_off_step_has_params(&state, &snapshot, 0, 6));
        assert!(!super::lookahead::rack_off_step_has_params(&state, &snapshot, 0, 5));
        assert!(
            !super::lookahead::rack_off_step_has_params(&state, &snapshot, 1, 6),
            "track 1 is not a rack"
        );

        state.rack_macro_print_override.set(0, &[(0, 0.7)]);
        assert!(super::lookahead::rack_off_step_has_params(&state, &snapshot, 0, 5));
        assert!(
            !super::lookahead::rack_off_step_has_params(&state, &snapshot, 1, 5),
            "the latch is per track"
        );
        state.rack_macro_print_override.clear();
        assert!(!super::lookahead::rack_off_step_has_params(&state, &snapshot, 0, 5));
    }

    #[test]
    fn process_device_write_value_clamped_reports_range_end_hits() {
        let descriptor = ParamDescriptor {
            name: "cutoff".to_string(),
            min: 100.0,
            max: 300.0,
            default: 200.0,
            kind: ParamKind::Continuous { unit: None },
            scaling: ParamScaling::Linear,
            node_param_idx: 0,
            node_param_span: 1,
            percent_ratio: false,
            host_control: None,
            ui_metadata: None,
        };
        let add = crate::process::ProcessTargetOp::Add;
        // Inside the range: base 200 (t=0.5) + 0.25 → 250, not clamped.
        let (value, clamped) =
            super::process_device_write_value_clamped(&descriptor, 200.0, add, 0.25);
        assert!((value - 250.0).abs() < 1.0e-4, "{value}");
        assert!(!clamped);
        // Past the top: 0.5 + 0.75 = 1.25 → pinned at 300 and flagged.
        let (value, clamped) =
            super::process_device_write_value_clamped(&descriptor, 200.0, add, 0.75);
        assert!((value - 300.0).abs() < 1.0e-4, "{value}");
        assert!(clamped);
        // Below the bottom likewise.
        let (value, clamped) =
            super::process_device_write_value_clamped(&descriptor, 200.0, add, -0.9);
        assert!((value - 100.0).abs() < 1.0e-4, "{value}");
        assert!(clamped);
        // Exactly at the end is a legitimate value, not a clamp.
        let (_, clamped) =
            super::process_device_write_value_clamped(&descriptor, 200.0, add, 0.5);
        assert!(!clamped);
        // Set semantics use the normalized value directly.
        let (value, clamped) = super::process_device_write_value_clamped(
            &descriptor,
            200.0,
            crate::process::ProcessTargetOp::Set,
            1.5,
        );
        assert!((value - 300.0).abs() < 1.0e-4, "{value}");
        assert!(clamped);
        // The plain helper still agrees with the clamped one.
        assert_eq!(
            process_device_write_value(&descriptor, 200.0, add, 0.75),
            super::process_device_write_value_clamped(&descriptor, 200.0, add, 0.75).0
        );
    }

    #[test]
    fn process_write_targets_stable_rack_macro_without_mutating_rack_state() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let mut macros = crate::sequencer::default_rack_macros();
        macros[0].value = 0.25;
        state.set_rack_track_for_all_pattern_snapshots(
            0,
            crate::sequencer::RackTrackSnapshot::new(
                Vec::new(),
                macros,
            ),
        );
        let snapshot = state.publish_scheduler_snapshot();
        let mut resolved = test_resolved_step();
        let mut overlay = super::ProcessTargetOverlay::default();
        super::process_apply_concrete_target_write(
            &snapshot,
            &[],
            0,
            3,
            &mut resolved,
            &mut overlay,
            &crate::process::ParamTarget::RackMacroParam { macro_id: 0 },
            &crate::process::ProcessTargetWrite {
                port: crate::process::DEFAULT_PROCESS_PORT.to_string(),
                target: None,
                op: crate::process::ProcessTargetOp::Add,
                value: 0.5,
            },
        );
        assert_eq!(overlay.rack_macro_values[0], Some(0.75));
        assert_eq!(
            snapshot.tracks[0].rack_track.as_ref().unwrap().macros[0].value,
            0.25
        );
    }

    fn graph_emission(
        sample_time: u64,
        node_index: usize,
        track: Option<usize>,
        transpose: f32,
        velocity: f32,
    ) -> GraphEmission {
        let mut resolved = test_resolved_step();
        resolved.transpose = transpose;
        resolved.velocity = velocity;
        GraphEmission {
            sample_time,
            grid_beats: 0.0,
            node_index,
            lock: false,
            lock_targets: Vec::new(),
            event: lisp_host::EmittedAccumulatorEvent {
                origin_note: None,
                offset_beats: 0.0,
                track,
                resolved,
                chord: Vec::new(),
                chord_durations: Vec::new(),
                chord_step_transpose: 0.0,
                effect_params: Vec::new(),
                instrument_params: Vec::new(),
                named_params: Vec::new(),
            },
        }
    }

    fn generator_emission(
        sample_time: u64,
        generator_index: usize,
        track: Option<usize>,
        transpose: f32,
        velocity: f32,
    ) -> crate::generator::GeneratorEmission {
        let mut resolved = test_resolved_step();
        resolved.transpose = transpose;
        resolved.velocity = velocity;
        crate::generator::GeneratorEmission {
            sample_time,
            generator_index,
            event: lisp_host::EmittedAccumulatorEvent {
                origin_note: None,
                offset_beats: 0.0,
                track,
                resolved,
                chord: Vec::new(),
                chord_durations: Vec::new(),
                chord_step_transpose: 0.0,
                effect_params: Vec::new(),
                instrument_params: Vec::new(),
                named_params: Vec::new(),
            },
        }
    }

    fn neural_output(
        sample_time: u64,
        track: usize,
        neuron: usize,
        transpose: f32,
        velocity: f32,
    ) -> NeuralOutput {
        let mut resolved = test_resolved_step();
        resolved.transpose = transpose;
        resolved.velocity = velocity;
        NeuralOutput {
            sample_time,
            event: StepEvent {
                track,
                samples_per_step: 12_000.0,
                resolved,
                chord: ScheduledChordData {
                    live_origins: [None; crate::audio::MAX_VOICES],
                    count: 0,
                    notes: [0.0; crate::audio::MAX_VOICES],
                    durations: [0.0; crate::audio::MAX_VOICES],
                    delays: [0.0; crate::audio::MAX_VOICES],
                    step_transpose: 0.0,
                },
                effect_params: Vec::new(),
                instrument_params: ScheduledInstrumentParams::new(),
                instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
                sampler_params: ScheduledSamplerParams::default(),
                rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
                rack_slot_params: Default::default(),
                source: EventSource::Network {
                    seed: Some((0, 0)),
                    neuron,
                    instrument_fingerprint: 0,
                },
            },
            emit_trigger: true,
        }
    }

    #[test]
    fn neural_accent_merge_keeps_coincident_distinct_notes_polyphonic() {
        let merged = super::merge_neural_output_accents(vec![
            neural_output(1_000, 2, 0, 0.0, 0.5),
            neural_output(1_000, 2, 1, 7.0, 0.25),
        ]);

        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].event.resolved.transpose, 0.0);
        assert_eq!(merged[1].event.resolved.transpose, 7.0);
    }

    #[test]
    fn generator_accent_merge_keeps_coincident_distinct_notes_polyphonic() {
        let merged = super::merge_generator_emission_accents(vec![
            generator_emission(1_000, 0, Some(2), 0.0, 0.5),
            generator_emission(1_000, 1, Some(2), 7.0, 0.25),
        ]);

        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].event.resolved.transpose, 0.0);
        assert_eq!(merged[1].event.resolved.transpose, 7.0);
    }

    #[test]
    fn graph_accent_merge_keeps_coincident_distinct_notes_polyphonic() {
        let merged = super::merge_graph_emission_accents(vec![
            graph_emission(1_000, 0, Some(2), 0.0, 0.5),
            graph_emission(1_000, 1, Some(2), 7.0, 0.25),
        ]);

        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].event.resolved.transpose, 0.0);
        assert_eq!(merged[0].event.resolved.velocity, 0.5);
        assert_eq!(merged[1].event.resolved.transpose, 7.0);
        assert_eq!(merged[1].event.resolved.velocity, 0.25);
    }

    #[test]
    fn graph_accent_merge_sums_only_matching_notes() {
        let merged = super::merge_graph_emission_accents(vec![
            graph_emission(1_000, 0, Some(2), 0.0, 0.5),
            graph_emission(1_000, 1, Some(2), 7.0, 0.25),
            graph_emission(1_000, 2, Some(2), 0.0, 0.75),
        ]);

        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].event.resolved.transpose, 0.0);
        assert_eq!(merged[0].event.resolved.velocity, 1.0);
        assert_eq!(merged[1].event.resolved.transpose, 7.0);
        assert_eq!(merged[1].event.resolved.velocity, 0.25);
    }

    fn graph_manifest(id: u64, name: &str, shape: ShapeSpec) -> GraphManifest {
        GraphManifest {
            id,
            name: name.into(),
            owner_rack: None,
            shape,
            energy_decay: 1.0,
            reset_every_beats: 0.0,
            seed_on_reset: 0.0,
            max_poly: 0,
            max_poly_selection: NeuralMaxPolySelection::Deterministic,
            duration: crate::graph::GraphDurationSpec::default(),
            swing: crate::graph::GraphSwingSpec::default(),
            requires: Vec::new(),
            before_steps: false,
            node: NodeProto {
                name: "n".into(),
                resolution: Timebase::Quarter,
                route: Some(0),
                seed_from: SeedFrom::Route,
                ..NodeProto::default()
            },
            edge_sets: vec![EdgeSetSpec {
                from: "n".into(),
                to: "n".into(),
                topology: Topology::AllToAll,
                distribution: crate::graph::EdgeDistribution::BroadcastWeighted,
                gather_source: None,
                params: vec![ParamSpec {
                    name: "weight".into(),
                    min: 0.0,
                    max: 1.0,
                    default: 1.0,
                    is_int: false,
                }],
            }],
        }
    }

    #[test]
    fn reconcile_resolves_rack_owned_member_routes_through_membership() {
        let mut manifest = graph_manifest(1, "g", ShapeSpec::Line(3));
        manifest.owner_rack = Some(7);
        let memberships = vec![crate::graph::RackMembership { group_id: 7, members: vec![5, 3] }];
        let mut overrides = graph_route_override(1, "g", 0, 1);
        overrides.owner_rack = Some(7);
        overrides.node_intrinsics.push(ProjectGraphNodeIntrinsicOverride {
            route: Some(ProjectGraphRouteOverride::Track(4)),
            ..overrides.node_intrinsics[0].clone()
        });
        overrides.node_intrinsics[1].instance = 1;
        let mut manifests = Vec::new();
        let mut runtimes = Vec::new();
        reconcile_graph_runtimes(
            vec![manifest.clone()],
            &[overrides.clone()],
            &memberships,
            &mut runtimes,
            &mut manifests,
            0.0,
        );
        assert_eq!(runtimes[0].node_route(0), Some(3), "member 1 is track 3");
        assert_eq!(runtimes[0].node_route(1), None, "member 4 does not exist");
        assert_eq!(
            runtimes[0].node_route(2),
            Some(5),
            "the manifest's default route is a member index too"
        );

        // The same overrides keyed by the project-owned copy never reach the
        // rack instance, and vice versa.
        let mut project_overrides = overrides.clone();
        project_overrides.owner_rack = None;
        project_overrides.sequencer_id = 2; // the project-owned copy's own id
        reconcile_graph_runtimes(
            vec![manifest],
            &[project_overrides],
            &memberships,
            &mut runtimes,
            &mut manifests,
            0.0,
        );
        assert_eq!(runtimes[0].node_route(0), Some(5), "project-owned overrides are not ours");
    }

    fn graph_route_override(
        sequencer_id: u64,
        sequencer_name: &str,
        node_index: usize,
        route: usize,
    ) -> ProjectGraphOverrides {
        ProjectGraphOverrides {
            sequencer_id,
            sequencer_name: sequencer_name.into(),
            owner_rack: None,
            node_intrinsics: vec![ProjectGraphNodeIntrinsicOverride {
                group: "n".into(),
                instance: node_index,
                resolution: None,
                delay_steps: None,
                quantize: None,
                route: Some(ProjectGraphRouteOverride::Track(route)),
                route_variant: None,
                seed_from: None,
                seed_on_reset: None,
                duration: None,
                swing: None,
                neural_group: None,
                process_chain: None,
            }],
            node_params: Vec::new(),
            edge_params: Vec::new(),
            reset_every_beats: None,
            max_poly: None,
            max_poly_selection: None,
            node_count: None,
            group_gain: None,
            group_coupling: None,
            group_trace_decay: None,
            group_coupling_scale: None,
            group_excite_floor: None,
        }
    }

    #[test]
    fn graph_seed_duration_uses_source_step_duration_and_step_size() {
        let mut source = GraphNode::default();
        source.seed_track_mask = crate::graph::seed_track_mask(&[0]);
        let target = GraphNode {
            duration: GraphDurationSpec::Seed,
            ..GraphNode::default()
        };
        let graph = GraphRuntime::new(
            1,
            "g".into(),
            vec![source, target],
            vec![GraphEdge::new(0, 1, 1.0)],
            1.0,
            0.0,
        );
        let mut graphs = vec![graph];
        let event = StepEvent {
            track: 0,
            samples_per_step: 24_000.0,
            resolved: test_resolved_step(),
            chord: ScheduledChordData {
                live_origins: [None; crate::audio::MAX_VOICES],
                count: 0,
                notes: [0.0; crate::audio::MAX_VOICES],
                durations: [0.0; crate::audio::MAX_VOICES],
                delays: [0.0; crate::audio::MAX_VOICES],
                step_transpose: 0.0,
            },
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: ScheduledSamplerParams::default(),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Step {
                track: 0,
                step: 0,
                instrument_fingerprint: 0,
            },
        };

        super::seed_graph_runtimes(&mut graphs, &event, 0.0, 48_000.0);
        let mut out = Vec::new();
        graphs[0].process_block(
            0.0,
            1.0,
            0,
            48_000.0,
            0,
            |eval| NodeFire {
                fired: eval.input > 0.0,
                ..NodeFire::default()
            },
            &mut out,
        );

        assert_eq!(out.len(), 1);
        assert_eq!(out[0].node_index, 1);
        assert_eq!(out[0].event.resolved.duration, 0.5);
    }

    fn process_graph(
        runtime: &mut crate::graph::GraphRuntime,
        start_beats: f64,
        end_beats: f64,
    ) -> Vec<GraphEmission> {
        let mut out = Vec::new();
        runtime.process_block(
            start_beats,
            end_beats,
            0,
            48_000.0,
            0,
            |eval: &NodeEval| NodeFire {
                fired: eval.energy >= 1.0,
                ..NodeFire::default()
            },
            &mut out,
        );
        out
    }

    #[test]
    fn graph_override_reconcile_preserves_pending_runtime_state() {
        let manifest = graph_manifest(1, "g", ShapeSpec::Line(1));
        let mut manifests = Vec::new();
        let mut runtimes = Vec::new();
        reconcile_graph_runtimes(
            vec![manifest.clone()],
            &[],
            &[],
            &mut runtimes,
            &mut manifests,
            0.0,
        );
        runtimes[0].seed(0, 0.0, GraphPayload::default());

        reconcile_graph_runtimes(
            vec![manifest],
            &[graph_route_override(1, "g", 0, 2)],
            &[],
            &mut runtimes,
            &mut manifests,
            0.0,
        );

        let out = process_graph(&mut runtimes[0], 0.0, 1.0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].event.track, Some(2));
    }

    #[test]
    fn graph_shape_change_rebuilds_and_clears_pending_state() {
        let mut manifests = Vec::new();
        let mut runtimes = Vec::new();
        reconcile_graph_runtimes(
            vec![graph_manifest(1, "g", ShapeSpec::Line(1))],
            &[],
            &[],
            &mut runtimes,
            &mut manifests,
            0.0,
        );
        runtimes[0].seed(0, 0.0, GraphPayload::default());

        reconcile_graph_runtimes(
            vec![graph_manifest(1, "g", ShapeSpec::Line(2))],
            &[],
            &[],
            &mut runtimes,
            &mut manifests,
            0.0,
        );

        assert_eq!(runtimes[0].num_nodes(), 2);
        let out = process_graph(&mut runtimes[0], 0.0, 1.0);
        assert!(out.is_empty());
    }

    #[test]
    fn graph_node_count_override_rebuilds_runtime_and_preserves_overrides() {
        let mut manifests = Vec::new();
        let mut runtimes = Vec::new();
        let manifest = graph_manifest(
            1,
            "g",
            ShapeSpec::VariableLine {
                default: 8,
                min: 1,
                max: 16,
            },
        );
        reconcile_graph_runtimes(
            vec![manifest.clone()],
            &[],
            &[],
            &mut runtimes,
            &mut manifests,
            0.0,
        );
        assert_eq!(runtimes[0].num_nodes(), 8);
        runtimes[0].seed(0, 0.0, GraphPayload::default());

        let overrides = vec![ProjectGraphOverrides {
            sequencer_id: 1,
            sequencer_name: "g".into(),
            owner_rack: None,
            node_count: Some(12),
            node_params: vec![ProjectGraphNodeParamOverride {
                group: "n".into(),
                instance: 14,
                param: "threshold".into(),
                value: 0.25,
            }],
            edge_params: vec![ProjectGraphEdgeParamOverride {
                group: "n->n".into(),
                from: 14,
                to: 3,
                param: "weight".into(),
                value: 0.5,
            }],
            ..ProjectGraphOverrides::default()
        }];
        reconcile_graph_runtimes(
            vec![manifest.clone()],
            &overrides,
            &[],
            &mut runtimes,
            &mut manifests,
            0.0,
        );

        assert_eq!(runtimes[0].num_nodes(), 12);
        let out = process_graph(&mut runtimes[0], 0.0, 1.0);
        assert!(
            out.is_empty(),
            "node-count change must clear pending seed state"
        );
        assert_eq!(overrides[0].node_count, Some(12));
        assert_eq!(overrides[0].node_params[0].instance, 14);
        assert_eq!(overrides[0].edge_params[0].from, 14);

        let shrunk = manifest.runtime_config_with_overrides(Some(&overrides[0]));
        assert_eq!(
            shrunk.nodes.len(),
            12,
            "storage remains dormant until node_count grows"
        );
        let mut restored_overrides = overrides[0].clone();
        restored_overrides.node_count = Some(16);
        let restored = manifest.runtime_config_with_overrides(Some(&restored_overrides));
        assert_eq!(restored.nodes.len(), 16);
        assert_eq!(restored.node_params[14]["threshold"], 0.25);
        assert_eq!(
            restored
                .edges
                .iter()
                .find(|edge| edge.from == 14 && edge.to == 3)
                .expect("restored dormant edge")
                .weight,
            0.5
        );
    }

    #[test]
    fn graph_node_count_reconcile_keeps_surviving_deltas_and_drops_out_of_range_keys() {
        let mut manifests = Vec::new();
        let mut runtimes = Vec::new();
        let manifest = graph_manifest(
            1,
            "g",
            ShapeSpec::VariableLine {
                default: 8,
                min: 1,
                max: 16,
            },
        );
        reconcile_graph_runtimes(
            vec![manifest.clone()],
            &[],
            &[],
            &mut runtimes,
            &mut manifests,
            0.0,
        );
        let surviving = crate::graph::GraphDeltaKey::EdgeParam {
            from: 1,
            to: 1,
            param: "weight".to_string(),
        };
        let removed = crate::graph::GraphDeltaKey::EdgeParam {
            from: 7,
            to: 7,
            param: "weight".to_string(),
        };
        runtimes[0].nudge(surviving.clone(), 0.25).unwrap();
        runtimes[0].nudge(removed.clone(), 0.5).unwrap();

        let overrides = ProjectGraphOverrides {
            sequencer_id: 1,
            sequencer_name: "g".into(),
            owner_rack: None,
            node_count: Some(4),
            ..ProjectGraphOverrides::default()
        };
        reconcile_graph_runtimes(
            vec![manifest],
            &[overrides],
            &[],
            &mut runtimes,
            &mut manifests,
            0.0,
        );

        assert_eq!(runtimes[0].num_nodes(), 4);
        assert_eq!(runtimes[0].delta(&surviving), 0.25);
        assert_eq!(runtimes[0].delta(&removed), 0.0);
    }

    #[test]
    fn graph_reconcile_tracks_multiple_graphs_by_id() {
        let mut manifests = Vec::new();
        let mut runtimes = Vec::new();
        let graph_a = graph_manifest(1, "a", ShapeSpec::Line(1));
        let graph_b = graph_manifest(2, "b", ShapeSpec::Line(1));
        reconcile_graph_runtimes(
            vec![graph_a.clone(), graph_b.clone()],
            &[],
            &[],
            &mut runtimes,
            &mut manifests,
            0.0,
        );
        runtimes[0].seed(0, 0.0, GraphPayload::default());
        runtimes[1].seed(0, 0.0, GraphPayload::default());

        reconcile_graph_runtimes(
            vec![graph_a, graph_b],
            &[graph_route_override(1, "a", 0, 3)],
            &[],
            &mut runtimes,
            &mut manifests,
            0.0,
        );

        let out_a = process_graph(&mut runtimes[0], 0.0, 1.0);
        let out_b = process_graph(&mut runtimes[1], 0.0, 1.0);
        assert_eq!(out_a.len(), 1);
        assert_eq!(out_b.len(), 1);
        assert_eq!(out_a[0].event.track, Some(3));
        assert_eq!(out_b[0].event.track, Some(0));
    }

    #[test]
    fn graph_reset_boundary_preserves_seed_from_snapshot_clock_trigger() {
        let state = SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        );
        state.toggle_play();
        state.toggle_step_and_clear_plocks(0, 0);
        let snapshot = state.latest_scheduler_snapshot();
        let mut clock = SnapshotSequencerClock::new(48_000);
        let samples_per_quarter = 48_000.0 * 60.0 / snapshot.transport.bpm as f64;

        let mut seed_node = crate::graph::GraphNode {
            resolution: Timebase::Sixteenth,
            seed_track_mask: crate::graph::seed_track_mask(&[0]),
            ..crate::graph::GraphNode::default()
        };
        seed_node.route = Some(0);
        let routed_node = crate::graph::GraphNode {
            resolution: Timebase::Sixteenth,
            route: Some(1),
            ..crate::graph::GraphNode::default()
        };
        let mut runtime = crate::graph::GraphRuntime::new(
            1,
            "g".into(),
            vec![seed_node, routed_node],
            vec![crate::graph::GraphEdge::new(0, 1, 1.0)],
            1.0,
            4.0,
        );

        let mut scheduled_until_sample = 0_u64;
        let mut emitted = Vec::new();
        while clock.total_beats < 4.5 {
            let chunk_start_beats = clock.total_beats;
            let triggers = clock.process_chunk(512, &snapshot, &state);
            let chunk_end_beats = clock.total_beats;
            for trigger in triggers {
                if trigger.track == 0 && trigger.step == 0 {
                    let seed_beats = trigger.absolute_beats;
                    runtime.seed(
                        trigger.track,
                        seed_beats,
                        crate::graph::GraphPayload::default(),
                    );
                }
            }
            runtime.process_block(
                chunk_start_beats,
                chunk_end_beats,
                scheduled_until_sample,
                samples_per_quarter,
                0,
                |eval: &NodeEval| NodeFire {
                    fired: eval.energy >= 1.0,
                    ..NodeFire::default()
                },
                &mut emitted,
            );
            scheduled_until_sample = scheduled_until_sample.saturating_add(512);
        }

        assert!(
            emitted
                .iter()
                .any(|emission| emission.event.track == Some(1) && emission.sample_time > 96_000),
            "bar-start seed should survive the one-bar reset and re-drive the graph: {emitted:?}"
        );
    }

    #[test]
    fn snapshot_clock_emits_triggers_for_active_steps() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        state.toggle_play();
        state.toggle_step_and_clear_plocks(0, 0);
        let snapshot = state.latest_scheduler_snapshot();
        let mut clock = SnapshotSequencerClock::new(48_000);

        let triggers = clock.process_chunk(12_000, &snapshot, &state);
        assert!(!triggers.is_empty());
        assert_eq!(triggers[0].track, 0);
        assert_eq!(triggers[0].step, 0);
    }

    /// A loop window (clip-edit-target spec §5.2): a 16-step pattern looping
    /// steps 4..8 plays steps 4, 5, 6, 7, then 4 again on beat 1 — the steps
    /// outside the window keep their notes and never sound.
    #[test]
    fn a_loop_window_plays_only_its_steps_and_wraps_to_its_start() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        state.toggle_play();
        for step in 0..16 {
            state.toggle_step_and_clear_plocks(0, step);
        }
        // The loop sits inside the 16-step length (separate from it).
        state.pattern.track_params[0].set_num_steps(16);
        state.pattern.track_params[0].set_loop_start(4);
        state.pattern.track_params[0].set_loop_end(8);
        let snapshot = state.publish_scheduler_snapshot();
        let mut clock = SnapshotSequencerClock::new(48_000);
        let mut fired = Vec::new();
        while clock.total_beats < 2.0 - 1e-6 {
            for trigger in clock.process_chunk(256, &snapshot, &state) {
                fired.push((trigger.step, (trigger.absolute_beats * 4.0).round() as i64));
            }
        }
        // The clock looks ahead past beat 2: two passes are what it settles.
        assert_eq!(
            fired[..8],
            [(4, 0), (5, 1), (6, 2), (7, 3), (4, 4), (5, 5), (6, 6), (7, 7)],
            "(step, sixteenth) pairs"
        );
    }

    /// Recording an arrangement stamps free-run phase through the pattern's
    /// REAL geometry (`PatternStepGeometry`); anchored song playback of that
    /// stamp must then reproduce the free-run performance trigger-for-trigger
    /// — including on patterns with timebase and sync plocks, where the old
    /// uniform base-timebase stamping drifted the clip clock against the
    /// transport and made sync plocks snap to the wrong grid.
    #[test]
    fn anchored_playback_reproduces_free_run_with_timebase_and_sync_plocks() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        state.toggle_play();
        for step in 0..16 {
            state.toggle_step_and_clear_plocks(0, step);
        }
        let mut snapshot = (*state.latest_scheduler_snapshot()).clone();
        {
            let track = Arc::make_mut(&mut snapshot.tracks[0]);
            // Step 0: half-beat step + 1-beat sync grid (pads the cycle to
            // 5.0); step 5: 1-beat sync grid (mid-pattern wait 1.5 -> 2.0).
            track.steps[0].timebase_override = Some(Timebase::Eighth);
            track.steps[0].params[StepParam::Sync.index()] = 3.0;
            track.steps[5].params[StepParam::Sync.index()] = 3.0;
        }

        let run = |clock: &mut SnapshotSequencerClock| {
            let mut triggers = Vec::new();
            while clock.total_beats < 24.0 {
                triggers.extend(
                    clock
                        .process_chunk(512, &snapshot, &state)
                        .into_iter()
                        .map(|trigger| (trigger.step, trigger.absolute_beats)),
                );
            }
            triggers
        };

        let mut free_run = SnapshotSequencerClock::new(48_000);
        let free_triggers = run(&mut free_run);

        // The unquantized scene change the performance made at beat 5.3,
        // stamped with the same real geometry capture uses.
        let geometry = crate::sequencer::PatternStepGeometry::new(
            16,
            Timebase::Sixteenth,
            |step| match step {
                0 => (Some(Timebase::Eighth), 3.0),
                5 => (None, 3.0),
                _ => (None, 0.0),
            },
        );
        let anchor_beat = 5.3;
        let offset = geometry.steps_at_beats(anchor_beat);
        let mut anchored = SnapshotSequencerClock::new(48_000);
        anchored.set_song_row_anchors(anchor_beat, &[offset]);
        let anchored_triggers = run(&mut anchored);

        assert_eq!(free_triggers.len(), anchored_triggers.len());
        for (free, anchored) in free_triggers.iter().zip(&anchored_triggers) {
            assert_eq!(free.0, anchored.0, "step order must match free-run");
            assert!(
                (free.1 - anchored.1).abs() < 1e-3,
                "step {} fired at {} anchored vs {} free-run",
                free.0,
                anchored.1,
                free.1
            );
        }

        // The user-facing guarantee: the sync-plocked steps stay on the
        // global transport's 1-beat grid under the anchored (recorded) clip.
        for (step, beats) in &anchored_triggers {
            if *step == 0 || *step == 5 {
                let distance = (beats - beats.round()).abs();
                assert!(
                    distance < 1e-3,
                    "sync-plocked step {step} fired off the transport grid at {beats}"
                );
            }
        }
    }

    #[test]
    fn snapshot_clock_suppresses_triggers_for_scene_silenced_tracks() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        state.toggle_play();
        state.toggle_step_and_clear_plocks(0, 0);
        let mut snapshot = (*state.latest_scheduler_snapshot()).clone();
        Arc::make_mut(&mut snapshot.tracks[0]).scene_silenced = true;
        let mut clock = SnapshotSequencerClock::new(48_000);

        let triggers = clock.process_chunk(12_000, &snapshot, &state);

        assert!(triggers.is_empty());
    }

    #[test]
    fn delayed_step_sample_time_offsets_by_fraction_of_step() {
        let mut params = [0.0; crate::sequencer::NUM_PARAMS];
        params[StepParam::Delay.index()] = 0.5;

        assert_eq!(delayed_step_sample_time(1_000, &params, 6_000.0), 4_000);
    }

    #[test]
    fn enqueue_resolved_trigger_splits_note_delays() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<8>::new();
        let resolved = ResolvedStep {
            duration: 1.0,
            velocity: 1.0,
            speed: 1.0,
            aux_a: 0.0,
            aux_b: 0.0,
            transpose: 0.0,
            pan: 0.0,
            chop: 1.0,
            retrig: crate::sequencer::StepParam::Retrig.default_value(),
            retrig_rate: crate::sequencer::StepParam::RetrigRate.default_value(),
            variant: 0.0,
        };
        let mut chord = ScheduledChordData {
            live_origins: [None; crate::audio::MAX_VOICES],
            count: 2,
            notes: [0.0; crate::audio::MAX_VOICES],
            durations: [1.0; crate::audio::MAX_VOICES],
            delays: [0.0; crate::audio::MAX_VOICES],
            step_transpose: 0.0,
        };
        chord.notes[1] = 7.0;
        chord.delays[1] = 0.5;
        let mut track_output_events = Vec::new();

        assert!(enqueue_resolved_trigger(
            &queue,
            &snapshot,
            &mut track_output_events,
            0,
            1_000,
            0.0,
            48_000.0,
            0.0,
            0,
            0,
            6_000.0,
            resolved,
            chord,
            Vec::new(),
            ScheduledInstrumentParams::new(),
            ScheduledInstrumentTensorParams::new(),
            ScheduledSamplerParams::default(),
            [None; crate::sequencer::RACK_MACRO_COUNT],
            Default::default(),
        ));

        let first = queue.pop_owned().expect("first note event");
        let second = queue.pop_owned().expect("second note event");
        assert_eq!(first.sample_time, 1_000);
        assert_eq!(second.sample_time, 4_000);
        assert_eq!(track_output_events.len(), 2);
        assert_eq!(track_output_events[0].beat, 0.0);
        assert_eq!(track_output_events[1].beat, 0.0625);
        assert!(queue.pop_owned().is_none());
    }

    #[test]
    fn enqueue_resolved_trigger_applies_global_transpose_for_opted_in_track() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<8>::new();
        let mut track_output_events = Vec::new();

        assert!(enqueue_resolved_trigger(
            &queue,
            &snapshot,
            &mut track_output_events,
            0,
            1_000,
            0.0,
            48_000.0,
            5.0,
            0,
            0,
            6_000.0,
            test_resolved_step(),
            ScheduledChordData {
                live_origins: [None; crate::audio::MAX_VOICES],
                count: 0,
                notes: [0.0; crate::audio::MAX_VOICES],
                durations: [0.0; crate::audio::MAX_VOICES],
                delays: [0.0; crate::audio::MAX_VOICES],
                step_transpose: 0.0,
            },
            Vec::new(),
            ScheduledInstrumentParams::new(),
            ScheduledInstrumentTensorParams::new(),
            ScheduledSamplerParams::default(),
            [None; crate::sequencer::RACK_MACRO_COUNT],
            Default::default(),
        ));

        let event = queue.pop_owned().expect("global-transposed event");
        match event.kind {
            ScheduledEventKind::ResolvedTrigger { resolved, .. } => {
                assert_eq!(resolved.transpose, 5.0);
            }
            other => panic!("unexpected event kind: {other:?}"),
        }
        assert_eq!(track_output_events[0].transpose, 5.0);
    }

    #[test]
    fn enqueue_resolved_trigger_respects_global_transpose_opt_out() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        state.pattern.track_params[0].set_global_transpose(false);
        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<8>::new();
        let mut track_output_events = Vec::new();

        assert!(enqueue_resolved_trigger(
            &queue,
            &snapshot,
            &mut track_output_events,
            0,
            1_000,
            0.0,
            48_000.0,
            5.0,
            0,
            0,
            6_000.0,
            test_resolved_step(),
            ScheduledChordData {
                live_origins: [None; crate::audio::MAX_VOICES],
                count: 0,
                notes: [0.0; crate::audio::MAX_VOICES],
                durations: [0.0; crate::audio::MAX_VOICES],
                delays: [0.0; crate::audio::MAX_VOICES],
                step_transpose: 0.0,
            },
            Vec::new(),
            ScheduledInstrumentParams::new(),
            ScheduledInstrumentTensorParams::new(),
            ScheduledSamplerParams::default(),
            [None; crate::sequencer::RACK_MACRO_COUNT],
            Default::default(),
        ));

        let event = queue.pop_owned().expect("opted-out event");
        match event.kind {
            ScheduledEventKind::ResolvedTrigger { resolved, .. } => {
                assert_eq!(resolved.transpose, 0.0);
            }
            other => panic!("unexpected event kind: {other:?}"),
        }
        assert_eq!(track_output_events[0].transpose, 0.0);
    }

    #[test]
    fn network_trigger_uses_target_track_swing() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        state.pattern.track_params[0].set_swing(75.0);
        state.pattern.track_params[0].set_swing_resolution(SwingResolution::Sixteenth);
        let snapshot = state.publish_scheduler_snapshot();
        let event = StepEvent {
            track: 0,
            samples_per_step: 12_000.0,
            resolved: test_resolved_step(),
            chord: ScheduledChordData {
                live_origins: [None; crate::audio::MAX_VOICES],
                count: 0,
                notes: [0.0; crate::audio::MAX_VOICES],
                durations: [0.0; crate::audio::MAX_VOICES],
                delays: [0.0; crate::audio::MAX_VOICES],
                step_transpose: 0.0,
            },
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: ScheduledSamplerParams::default(),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Network {
                seed: Some((0, 0)),
                neuron: 0,
                instrument_fingerprint: 0,
            },
        };

        assert_eq!(
            swung_network_sample_time(&snapshot, &event, 12_000, 0.25, 48_000.0),
            18_000
        );
        assert_eq!(
            swung_network_sample_time(&snapshot, &event, 24_000, 0.5, 48_000.0),
            24_000
        );
    }

    #[test]
    fn network_trigger_enqueue_runs_target_midi_fx_chain() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.track_params[0].set_midi_fx_chain(vec!["octave".to_string()]);
        let snapshot = state.publish_scheduler_snapshot();
        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new()],
            vec![EffectDescriptor::builtin_sampler()],
            0,
            0,
        );
        runtime
            .eval(
                r#"
                (def-midi-fx "octave"
                  (do
                    (fx-suppress)
                    (fx-emit 0 :transpose 12)))
                "#,
            )
            .unwrap();
        let queue = ScheduledEventQueue::<8>::new();
        let event = StepEvent {
            track: 0,
            samples_per_step: 12_000.0,
            resolved: test_resolved_step(),
            chord: ScheduledChordData {
                live_origins: [None; crate::audio::MAX_VOICES],
                count: 0,
                notes: [0.0; crate::audio::MAX_VOICES],
                durations: [0.0; crate::audio::MAX_VOICES],
                delays: [0.0; crate::audio::MAX_VOICES],
                step_transpose: 0.0,
            },
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: ScheduledSamplerParams::default(),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Network {
                seed: None,
                neuron: 0,
                instrument_fingerprint: 0,
            },
        };
        let mut track_output_events = Vec::new();

        assert!(enqueue_step_event_with_midi_fx(
            &queue,
            &snapshot,
            &mut track_output_events,
            Some(&mut runtime),
            None,
            0,
            1_000,
            0.0,
            48_000.0,
            0.0,
            0.0,
            event,
            Vec::new(),
            false,
        ));
        let scheduled = queue.pop_owned().expect("MIDI FX output event");
        match scheduled.kind {
            ScheduledEventKind::NetworkTrigger {
                track,
                resolved,
                source_neuron,
                ..
            } => {
                assert_eq!(track, 0);
                assert_eq!(source_neuron, 0);
                assert_eq!(resolved.transpose, 12.0);
            }
            other => panic!("expected network trigger, got {other:?}"),
        }
        assert_eq!(track_output_events.len(), 1);
        assert_eq!(track_output_events[0].track, 0);
        assert_eq!(track_output_events[0].transpose, 12.0);
        assert!(queue.pop_owned().is_none());
    }

    #[test]
    fn emitted_network_event_runs_midi_fx_and_keeps_target_instrument_defaults() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.track_params[0].set_midi_fx_chain(vec!["octave".to_string()]);
        state.pattern.instrument_slots[0]
            .apply_descriptor(&EffectDescriptor::builtin_sampler(), 77);
        state.pattern.instrument_slots[0].defaults.set(12, 2.5);
        let snapshot = state.publish_scheduler_snapshot();
        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new()],
            vec![EffectDescriptor::builtin_sampler()],
            0,
            0,
        );
        runtime
            .eval(
                r#"
                (def-midi-fx "octave"
                  (do
                    (fx-suppress)
                    (fx-emit 0 :transpose 12)))
                "#,
            )
            .unwrap();
        let queue = ScheduledEventQueue::<8>::new();
        let mut track_output_events = Vec::new();

        assert!(super::enqueue_emitted_network_event_with_midi_fx(
            &queue,
            &snapshot,
            &mut track_output_events,
            &mut Some(runtime),
            &mut crate::process::ProcessRuntime::default(),
            None,
            0,
            1_000,
            48_000.0,
            0.0,
            EmittedNetworkEventSource::Generator { index: 0 },
            lisp_host::EmittedAccumulatorEvent {
                origin_note: None,
                offset_beats: 0.0,
                track: Some(0),
                resolved: test_resolved_step(),
                chord: Vec::new(),
                chord_durations: Vec::new(),
                chord_step_transpose: 0.0,
                effect_params: Vec::new(),
                instrument_params: Vec::new(),
                named_params: Vec::new(),
            },
            None,
            None,
            false,
        ));

        let scheduled = queue.pop_owned().expect("MIDI FX output event");
        match scheduled.kind {
            ScheduledEventKind::NetworkTrigger {
                track,
                resolved,
                instrument_params,
                sampler_params,
                ..
            } => {
                assert_eq!(track, 0);
                assert_eq!(resolved.transpose, 12.0);
                assert_eq!(sampler_params.playback_speed, 2.5);
                assert!(instrument_params.iter().any(|param| {
                    param.target == ScheduledInstrumentParamTarget::Synth
                        && param.idx == crate::instruments::sampler::PARAM_SPEED
                        && param.value == 2.5
                }));
            }
            other => panic!("expected network trigger, got {other:?}"),
        }
        assert!(queue.pop_owned().is_none());
        assert_eq!(track_output_events.len(), 1);
        assert_eq!(track_output_events[0].transpose, 12.0);
    }

    /// Enqueue one emitted hit on track 0 through `scratch`'s process
    /// authoring and return the transposes it put in the queue.
    fn emitted_hit_transposes(
        state: &Arc<SequencerState>,
        scratch: lisp_host::ScratchControlRuntime,
        source: EmittedNetworkEventSource,
    ) -> (lisp_host::ScratchControlRuntime, Vec<f32>) {
        let snapshot = state.publish_scheduler_snapshot();
        let mut process_runtime = crate::process::ProcessRuntime::default();
        process_runtime.sync_authoring(scratch.process_authoring_snapshot(), 0.0);
        let queue = ScheduledEventQueue::<16>::new();
        let mut track_output_events = Vec::new();
        let mut scratch = Some(scratch);
        assert!(super::enqueue_emitted_network_event_with_midi_fx(
            &queue,
            &snapshot,
            &mut track_output_events,
            &mut scratch,
            &mut process_runtime,
            None,
            0,
            1_000,
            48_000.0,
            0.0,
            source,
            lisp_host::EmittedAccumulatorEvent {
                origin_note: None,
                offset_beats: 0.0,
                track: Some(0),
                resolved: test_resolved_step(),
                chord: Vec::new(),
                chord_durations: Vec::new(),
                chord_step_transpose: 0.0,
                effect_params: Vec::new(),
                instrument_params: Vec::new(),
                named_params: Vec::new(),
            },
            None,
            None,
            false,
        ));
        let mut transposes = Vec::new();
        while let Some(event) = queue.pop_owned() {
            if let ScheduledEventKind::NetworkTrigger { resolved, .. } = event.kind {
                transposes.push(resolved.transpose);
            }
        }
        (scratch.expect("scratch runtime"), transposes)
    }

    #[test]
    fn triggers_all_processes_run_on_emitted_hits_and_skip_their_own() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        let mut scratch = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new()],
            vec![EffectDescriptor::builtin_sampler()],
            0,
            0,
        );
        scratch
            .eval(
                r#"
                (def-process bump-steps
                  :target (step-param :transpose)
                  :run (target-add! 5))
                (def-process bump-all
                  :triggers :all
                  :target (step-param :transpose)
                  :run (target-add! 7))
                (def-process drop-generated
                  :triggers :all
                  :run (if (= (trigger-origin) :generator) (veto!) nil))
                (processes :track 0 (bump-steps) (bump-all))
                "#,
            )
            .expect("define processes");
        let generator = EmittedNetworkEventSource::Generator { index: 0 };

        // Only the :triggers :all slot runs on a generator hit.
        let (scratch, transposes) = emitted_hit_transposes(&state, scratch, generator);
        assert_eq!(transposes, vec![7.0]);

        // A hit this track's own chain emitted is not run through it again.
        let own = state.track_process_chain(0).expect("chain").slots[1].clone();
        let own_id = crate::process::track_process_slot_runtime_id(&own, 0).0;
        let (mut scratch, transposes) = emitted_hit_transposes(
            &state,
            scratch,
            EmittedNetworkEventSource::Process { runtime_id: own_id },
        );
        assert_eq!(transposes, vec![0.0]);
        let (_, transposes) = emitted_hit_transposes(
            &state,
            {
                scratch.eval("(processes :track 0 (drop-generated))").expect("swap chain");
                scratch
            },
            EmittedNetworkEventSource::Process { runtime_id: own_id + 1 },
        );
        assert_eq!(transposes, vec![0.0], "another process's emission plays");

        // (trigger-origin) tells the process where the hit came from.
        let mut scratch = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new()],
            vec![EffectDescriptor::builtin_sampler()],
            0,
            0,
        );
        scratch
            .eval(
                r#"
                (def-process drop-generated
                  :triggers :all
                  :run (if (= (trigger-origin) :generator) (veto!) nil))
                (processes :track 0 (drop-generated))
                "#,
            )
            .expect("define veto process");
        let (scratch, transposes) = emitted_hit_transposes(&state, scratch, generator);
        assert!(transposes.is_empty(), "generator hit vetoed: {transposes:?}");
        let (_, transposes) = emitted_hit_transposes(
            &state,
            scratch,
            EmittedNetworkEventSource::Graph { graph_index: 0, node_index: 0 },
        );
        assert_eq!(transposes, vec![0.0], "graph hit plays");
    }

    #[test]
    fn emitted_network_event_trigger_to_track_copies_to_selected_target_track() {
        let state = Arc::new(SequencerState::new(
            5,
            vec![
                default_empty_effect_chain(),
                default_empty_effect_chain(),
                default_empty_effect_chain(),
                default_empty_effect_chain(),
                default_empty_effect_chain(),
            ],
        ));
        state.pattern.track_params[0].set_midi_fx_chain(vec!["trigger-to-track".to_string()]);
        let trigger_desc = lisp_host::load_midi_fx_descriptor("trigger-to-track")
            .expect("trigger-to-track descriptor");
        state.pattern.midi_fx_slots[0][0].apply_descriptor(&trigger_desc, 0);
        state.pattern.midi_fx_slots[0][0].defaults.set(0, 5.0);
        let snapshot = state.publish_scheduler_snapshot();
        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            vec![
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
            ],
            0,
            0,
        );
        runtime
            .eval(&lisp_host::load_midi_fx_library_source())
            .unwrap();
        let queue = ScheduledEventQueue::<8>::new();
        let mut track_output_events = Vec::new();

        assert!(super::enqueue_emitted_network_event_with_midi_fx(
            &queue,
            &snapshot,
            &mut track_output_events,
            &mut Some(runtime),
            &mut crate::process::ProcessRuntime::default(),
            None,
            0,
            1_000,
            48_000.0,
            0.0,
            EmittedNetworkEventSource::Generator { index: 0 },
            lisp_host::EmittedAccumulatorEvent {
                origin_note: None,
                offset_beats: 0.0,
                track: Some(0),
                resolved: ResolvedStep {
                    transpose: 7.0,
                    ..test_resolved_step()
                },
                chord: Vec::new(),
                chord_durations: Vec::new(),
                chord_step_transpose: 0.0,
                effect_params: Vec::new(),
                instrument_params: Vec::new(),
                named_params: Vec::new(),
            },
            None,
            None,
            false,
        ));

        let mut events = Vec::new();
        while let Some(event) = queue.pop_owned() {
            events.push(event);
        }
        assert_eq!(
            events.len(),
            2,
            "expected source plus copied target trigger"
        );
        let mut tracks_and_transposes = events
            .into_iter()
            .map(|scheduled| {
                assert_eq!(scheduled.sample_time, 1_000);
                match scheduled.kind {
                    ScheduledEventKind::NetworkTrigger {
                        track, resolved, ..
                    } => (track, resolved.transpose),
                    other => panic!("expected network trigger, got {other:?}"),
                }
            })
            .collect::<Vec<_>>();
        tracks_and_transposes.sort_by_key(|(track, _)| *track);
        assert_eq!(tracks_and_transposes, vec![(0, 7.0), (4, 7.0)]);
        let mut telemetry_tracks = track_output_events
            .iter()
            .map(|event| event.track)
            .collect::<Vec<_>>();
        telemetry_tracks.sort_unstable();
        assert_eq!(telemetry_tracks, vec![0, 4]);
    }

    #[test]
    fn quantizer_midi_fx_holds_until_next_grid_and_keeps_highest_velocity() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.track_params[0].set_midi_fx_chain(vec!["quantizer".to_string()]);

        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new()],
            vec![EffectDescriptor::builtin_sampler()],
            0,
            0,
        );
        runtime
            .eval(&lisp_host::load_midi_fx_library_source())
            .unwrap();
        let quantizer_desc = runtime
            .midi_fx_descriptors()
            .into_iter()
            .find(|desc| desc.name == "quantizer")
            .expect("quantizer descriptor");
        assert_eq!(
            quantizer_desc.params[0]
                .ui_metadata
                .as_ref()
                .and_then(|metadata| metadata.role.as_deref()),
            Some("quantize-grid")
        );
        state.pattern.midi_fx_slots[0][0].apply_descriptor(&quantizer_desc, 0);
        state.pattern.midi_fx_slots[0][0].defaults.set(0, 2.0);
        let snapshot = state.publish_scheduler_snapshot();

        let event = |beat: f32, velocity: f32, transpose: f32| MidiFxEvent {
            live_origins: Vec::new(),
            offset_beats: 0.0,
            track: 0,
            step: 0,
            samples_per_step: 12_000.0,
            step_beats: 0.25,
            resolved: ResolvedStep {
                duration: 1.0,
                velocity,
                speed: 1.0,
                aux_a: 0.0,
                aux_b: 0.0,
                transpose,
                pan: 0.0,
                chop: 1.0,
                retrig: crate::sequencer::StepParam::Retrig.default_value(),
                retrig_rate: crate::sequencer::StepParam::RetrigRate.default_value(),
                variant: 0.0,
            },
            chord: vec![transpose],
            chord_durations: vec![1.0],
            chord_delays: vec![0.0],
            chord_step_transpose: 0.0,
            note_spans: None,
            arp_phase_beats: beat,
            midi_fx_params: Vec::new(),
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: resolve_sampler_params(&snapshot, 0, 0),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Step {
                track: 0,
                step: 0,
                instrument_fingerprint: 0,
            },
        };

        let mut quantizer_state = MidiFxQuantizerState::default();
        assert!(run_midi_fx_chain_for_track(
            &mut runtime,
            &snapshot,
            0,
            vec![event(0.10, 0.3, 1.0)],
            Some(&mut quantizer_state),
            0,
            false,
        )
        .is_empty());
        assert!(run_midi_fx_chain_for_track(
            &mut runtime,
            &snapshot,
            0,
            vec![event(0.25, 0.8, 7.0)],
            Some(&mut quantizer_state),
            0,
            false,
        )
        .is_empty());
        assert!(run_midi_fx_chain_for_track(
            &mut runtime,
            &snapshot,
            0,
            vec![event(0.40, 0.6, 12.0)],
            Some(&mut quantizer_state),
            0,
            false,
        )
        .is_empty());

        let due = quantizer_state.drain_due(1.0);
        assert_eq!(due.len(), 1);
        assert!((due[0].deadline_beats - 1.0).abs() < 1e-9);
        assert_eq!(due[0].event.resolved.transpose, 7.0);
        assert!((due[0].event.resolved.velocity - 0.8).abs() < 1e-6);
    }

    #[test]
    fn scheduler_lookahead_quantizer_keeps_first_on_grid_trigger() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.track_params[0].set_midi_fx_chain(vec!["quantizer".to_string()]);

        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new()],
            vec![EffectDescriptor::builtin_sampler()],
            0,
            0,
        );
        runtime
            .eval(&lisp_host::load_midi_fx_library_source())
            .unwrap();
        let quantizer_desc = runtime
            .midi_fx_descriptors()
            .into_iter()
            .find(|desc| desc.name == "quantizer")
            .expect("quantizer descriptor");
        state.pattern.midi_fx_slots[0][0].apply_descriptor(&quantizer_desc, 0);
        state.pattern.midi_fx_slots[0][0].defaults.set(0, 2.0);

        state.pattern.patterns[0].set_step_active(0, true);
        state.pattern.step_data[0].set(0, StepParam::Velocity, 0.7);
        state.pattern.step_data[0].set(0, StepParam::Transpose, 5.0);

        state.transport.playing.store(true, Ordering::Relaxed);
        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<16>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = Some(runtime);

        schedule_playing_lookahead(
            &mut scheduler,
            &state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            6_000,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );

        let scheduled = queue.pop_owned().expect("on-grid quantized event");
        let ScheduledEventKind::ResolvedTrigger {
            track, resolved, ..
        } = scheduled.kind
        else {
            panic!("expected resolved trigger");
        };
        assert_eq!(scheduled.sample_time, 0);
        assert_eq!(track, 0);
        assert_eq!(resolved.transpose, 5.0);
        assert!((resolved.velocity - 0.7).abs() < 1e-6);
    }

    /// Live step-param printing (bead eseq-jc9): with the print latch armed,
    /// the scheduler substitutes the latched values when it resolves a step
    /// event on the armed track — that is what makes a print audible on the
    /// SAME pass (the pattern write lands behind the playhead), instead of
    /// Retrig / Rate join the pre-echo: dragging the roll knobs while
    /// play+record must be heard on the step the playhead is about to hit,
    /// not one loop later (docs/step-retrig-spec.md).
    #[test]
    fn scheduler_lookahead_substitutes_armed_retrig_print_values() {
        run_with_scheduler_stack(scheduler_lookahead_substitutes_armed_retrig_print_values_body);
    }

    fn scheduler_lookahead_substitutes_armed_retrig_print_values_body() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.patterns[0].set_step_active(0, true);
        state.transport.playing.store(true, Ordering::Relaxed);
        state
            .step_print_override
            .set(0, &[(StepParam::Retrig, 5.0), (StepParam::RetrigRate, 12.0)]);

        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<16>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = None;

        schedule_playing_lookahead(
            &mut scheduler,
            &state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            6_000,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );

        let scheduled = queue.pop_owned().expect("step 0 trigger");
        let ScheduledEventKind::ResolvedTrigger { resolved, .. } = scheduled.kind else {
            panic!("expected resolved trigger");
        };
        assert_eq!(resolved.retrig, 5.0, "latched retrig count rolls now");
        assert_eq!(resolved.retrig_rate, 12.0, "latched retrig rate rolls now");

        state.step_print_override.clear();
        let queue = ScheduledEventQueue::<16>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        schedule_playing_lookahead(
            &mut scheduler,
            &state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            6_000,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );
        let scheduled = queue.pop_owned().expect("step 0 trigger after disarm");
        let ScheduledEventKind::ResolvedTrigger { resolved, .. } = scheduled.kind else {
            panic!("expected resolved trigger");
        };
        assert_eq!(
            resolved.retrig,
            StepParam::Retrig.default_value(),
            "a disarmed latch leaves the stored step alone"
        );
        assert_eq!(
            resolved.retrig_rate,
            StepParam::RetrigRate.default_value(),
            "a disarmed latch leaves the stored step alone"
        );
    }

    /// one loop later. Untouched params and other tracks stay untouched.
    #[test]
    fn scheduler_lookahead_substitutes_armed_step_print_values() {
        run_with_scheduler_stack(scheduler_lookahead_substitutes_armed_step_print_values_body);
    }

    fn scheduler_lookahead_substitutes_armed_step_print_values_body() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.patterns[0].set_step_active(0, true);
        state.pattern.step_data[0].set(0, StepParam::Velocity, 0.7);
        state.pattern.step_data[0].set(0, StepParam::Transpose, 5.0);
        state.transport.playing.store(true, Ordering::Relaxed);
        state
            .step_print_override
            .set(0, &[(StepParam::Velocity, 0.25), (StepParam::Duration, 3.0)]);

        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<16>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = None;

        schedule_playing_lookahead(
            &mut scheduler,
            &state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            6_000,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );

        let scheduled = queue.pop_owned().expect("step 0 trigger");
        let ScheduledEventKind::ResolvedTrigger {
            track, resolved, ..
        } = scheduled.kind
        else {
            panic!("expected resolved trigger");
        };
        assert_eq!(track, 0);
        assert!((resolved.velocity - 0.25).abs() < 1e-6, "latched velocity plays");
        assert!((resolved.duration - 3.0).abs() < 1e-6, "latched duration plays");
        assert_eq!(resolved.transpose, 5.0, "untouched transpose keeps the step value");

        // The scheduler logs exactly what it played, for the control thread
        // to print — not whatever the latch holds by the time it drains.
        state
            .step_print_override
            .set(0, &[(StepParam::Velocity, 0.9), (StepParam::Duration, 1.0)]);
        let heard = state.step_print_override.drain_heard();
        assert_eq!(heard.len(), 1, "one scheduled step, one heard entry");
        assert_eq!((heard[0].track, heard[0].step), (0, 0));
        assert_eq!(
            heard[0].value.iter().collect::<Vec<_>>(),
            vec![(StepParam::Duration, 3.0), (StepParam::Velocity, 0.25)],
            "the heard log carries the values substituted at schedule time"
        );

        // Disarmed (or armed for another track): the step plays as stored.
        state.step_print_override.clear();
        let queue = ScheduledEventQueue::<16>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        schedule_playing_lookahead(
            &mut scheduler,
            &state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            6_000,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );
        let scheduled = queue.pop_owned().expect("step 0 trigger after disarm");
        let ScheduledEventKind::ResolvedTrigger { resolved, .. } = scheduled.kind else {
            panic!("expected resolved trigger");
        };
        assert!((resolved.velocity - 0.7).abs() < 1e-6, "disarm restores stored values");
        assert!(
            state.step_print_override.drain_heard().is_empty(),
            "a disarmed latch logs nothing to print"
        );
    }

    /// Device-param printing (bead eseq-t49x): the scheduler clock logs every
    /// boundary it schedules on the armed track — off steps included, since
    /// an off-step device p-lock is track-level automation — tagged with the
    /// latch version current at schedule time. Disarmed, nothing is logged.
    #[test]
    fn scheduler_clock_logs_print_boundaries_with_the_armed_latch_version() {
        run_with_scheduler_stack(scheduler_clock_logs_print_boundaries_body);
    }

    fn scheduler_clock_logs_print_boundaries_body() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        // Step 0 has no trigger: the boundary is still logged.
        state.transport.playing.store(true, Ordering::Relaxed);
        state.print_boundary_log.arm(0, 7);

        let snapshot = state.publish_scheduler_snapshot();
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = None;
        let run = |state: &Arc<SequencerState>, scratch_runtime: &mut _| {
            let queue = ScheduledEventQueue::<16>::new();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            schedule_playing_lookahead(
                &mut scheduler,
                state,
                &snapshot,
                &queue,
                scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                6_000,
                48_000,
                6_000,
                24_000.0,
                0,
                false,
                false,
            );
        };
        run(&state, &mut scratch_runtime);
        assert_eq!(
            state.print_boundary_log.drain(),
            vec![crate::sequencer::PrintBoundary {
                track: 0,
                step: 0,
                value: 7,
            }],
            "the off-step boundary is logged under the armed version"
        );

        state.print_boundary_log.disarm();
        run(&state, &mut scratch_runtime);
        assert!(
            !state.print_boundary_log.has_entries(),
            "a disarmed log records nothing"
        );
    }

    /// Chord-backed steps own their sounding durations per note, which beat
    /// `resolved.duration` at fire time — so the print substitution must
    /// carry the duration delta onto the scheduled chord (mirroring the
    /// write-behind stamp's `set_step_param_no_publish` chord move), or a
    /// duration print on a recorded step is only heard one loop later.
    #[test]
    fn scheduler_lookahead_shifts_chord_durations_for_armed_step_print() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.patterns[0].set_step_active(0, true);
        state.pattern.step_data[0].set(0, StepParam::Duration, 2.0);
        state.pattern.chord_data[0].add_note_with_duration(0, 0.0, 2.0);
        state.pattern.chord_data[0].add_note_with_duration(0, 7.0, 1.0);
        state.transport.playing.store(true, Ordering::Relaxed);
        // Latch duration 3.0: delta over the stored base (2.0) is +1.0, so
        // the chord's explicit per-note durations move to 3.0 and 2.0.
        state.step_print_override.set(0, &[(StepParam::Duration, 3.0)]);

        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<16>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = None;

        schedule_playing_lookahead(
            &mut scheduler,
            &state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            6_000,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );

        let scheduled = queue.pop_owned().expect("chord step trigger");
        let ScheduledEventKind::ResolvedTrigger {
            resolved, chord, ..
        } = scheduled.kind
        else {
            panic!("expected resolved trigger");
        };
        assert!((resolved.duration - 3.0).abs() < 1e-6);
        assert_eq!(chord.count, 2);
        assert!(
            (chord.durations[0] - 3.0).abs() < 1e-6,
            "first chord note takes the stamp's delta (+1.0)"
        );
        assert!(
            (chord.durations[1] - 2.0).abs() < 1e-6,
            "relative chord durations are preserved, matching the stamp"
        );
    }

    #[test]
    fn scheduler_lookahead_flushes_quantizer_without_trigger_on_grid() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.track_params[0].set_midi_fx_chain(vec!["quantizer".to_string()]);

        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new()],
            vec![EffectDescriptor::builtin_sampler()],
            0,
            0,
        );
        runtime
            .eval(&lisp_host::load_midi_fx_library_source())
            .unwrap();
        let quantizer_desc = runtime
            .midi_fx_descriptors()
            .into_iter()
            .find(|desc| desc.name == "quantizer")
            .expect("quantizer descriptor");
        state.pattern.midi_fx_slots[0][0].apply_descriptor(&quantizer_desc, 0);
        state.pattern.midi_fx_slots[0][0].defaults.set(0, 2.0);

        state.pattern.patterns[0].set_step_active(1, true);
        state.pattern.step_data[0].set(1, StepParam::Velocity, 0.9);
        state.pattern.step_data[0].set(1, StepParam::Transpose, 7.0);
        state.pattern.patterns[0].set_step_active(2, true);
        state.pattern.step_data[0].set(2, StepParam::Velocity, 0.4);
        state.pattern.step_data[0].set(2, StepParam::Transpose, 12.0);

        state.transport.playing.store(true, Ordering::Relaxed);
        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<16>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = Some(runtime);

        schedule_playing_lookahead(
            &mut scheduler,
            &state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            36_000,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );

        let scheduled = queue.pop_owned().expect("quantized event");
        let ScheduledEventKind::ResolvedTrigger {
            track, resolved, ..
        } = scheduled.kind
        else {
            panic!("expected resolved trigger");
        };
        assert_eq!(scheduled.sample_time, 24_000);
        assert_eq!(track, 0);
        assert_eq!(resolved.transpose, 7.0);
        assert!((resolved.velocity - 0.9).abs() < 1e-6);
        assert!(queue.pop_owned().is_none());
    }

    #[test]
    fn graph_runtime_emission_runs_target_track_midi_fx_chain() {
        let state = Arc::new(SequencerState::new(
            5,
            vec![
                default_empty_effect_chain(),
                default_empty_effect_chain(),
                default_empty_effect_chain(),
                default_empty_effect_chain(),
                default_empty_effect_chain(),
            ],
        ));
        state.pattern.track_params[1].set_midi_fx_chain(vec!["trigger-to-track".to_string()]);
        let trigger_desc = lisp_host::load_midi_fx_descriptor("trigger-to-track")
            .expect("trigger-to-track descriptor");
        state.pattern.midi_fx_slots[1][0].apply_descriptor(&trigger_desc, 0);
        state.pattern.midi_fx_slots[1][0].defaults.set(0, 5.0);
        let snapshot = state.publish_scheduler_snapshot();

        let mut n0 = GraphNode::default();
        n0.seed_track_mask = 1 << 0;
        n0.route = Some(1);
        let mut graph_runtime = GraphRuntime::new(
            1,
            "g".to_string(),
            vec![n0],
            vec![GraphEdge::new(0, 0, 1.0)],
            1.0,
            0.0,
        );
        graph_runtime.seed(
            0,
            0.0,
            GraphPayload {
                note: 7.0,
                velocity: 0.9,
                duration_beats: 0.25,
                ..GraphPayload::default()
            },
        );
        let mut graph_emissions = Vec::new();
        graph_runtime.process_block(
            0.0,
            1.0,
            1_000,
            48_000.0,
            0,
            |_eval| NodeFire {
                fired: true,
                ..NodeFire::default()
            },
            &mut graph_emissions,
        );
        assert!(!graph_emissions.is_empty());
        assert_eq!(graph_emissions[0].event.track, Some(1));

        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            vec![
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
            ],
            0,
            0,
        );
        runtime
            .eval(&lisp_host::load_midi_fx_library_source())
            .unwrap();
        let queue = ScheduledEventQueue::<8>::new();
        let mut track_output_events = Vec::new();

        assert!(super::enqueue_emitted_network_event_with_midi_fx(
            &queue,
            &snapshot,
            &mut track_output_events,
            &mut Some(runtime),
            &mut crate::process::ProcessRuntime::default(),
            None,
            0,
            graph_emissions[0].sample_time,
            48_000.0,
            1.0,
            EmittedNetworkEventSource::Graph {
                graph_index: 0,
                node_index: graph_emissions[0].node_index,
            },
            graph_emissions.remove(0).event,
            None,
            None,
            false,
        ));

        let mut tracks_and_transposes = Vec::new();
        while let Some(event) = queue.pop_owned() {
            match event.kind {
                ScheduledEventKind::NetworkTrigger {
                    track, resolved, ..
                } => tracks_and_transposes.push((track, resolved.transpose)),
                other => panic!("expected network trigger, got {other:?}"),
            }
        }
        tracks_and_transposes.sort_by_key(|(track, _)| *track);
        assert_eq!(tracks_and_transposes, vec![(1, 7.0), (4, 7.0)]);
        let mut telemetry_tracks = track_output_events
            .iter()
            .map(|event| event.track)
            .collect::<Vec<_>>();
        telemetry_tracks.sort_unstable();
        assert_eq!(telemetry_tracks, vec![1, 4]);
    }

    #[test]
    fn graph_route_off_emission_does_not_fall_back_to_track_zero() {
        let state = Arc::new(SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        state.pattern.track_params[0].set_midi_fx_chain(vec!["trigger-to-track".to_string()]);
        let trigger_desc = lisp_host::load_midi_fx_descriptor("trigger-to-track")
            .expect("trigger-to-track descriptor");
        state.pattern.midi_fx_slots[0][0].apply_descriptor(&trigger_desc, 0);
        state.pattern.midi_fx_slots[0][0].defaults.set(0, 2.0);
        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<8>::new();
        let mut track_output_events = Vec::new();

        assert!(super::enqueue_emitted_network_event_with_midi_fx(
            &queue,
            &snapshot,
            &mut track_output_events,
            &mut None,
            &mut crate::process::ProcessRuntime::default(),
            None,
            0,
            1_000,
            48_000.0,
            0.0,
            EmittedNetworkEventSource::Graph {
                graph_index: 0,
                node_index: 0,
            },
            lisp_host::EmittedAccumulatorEvent {
                origin_note: None,
                offset_beats: 0.0,
                track: None,
                resolved: ResolvedStep {
                    transpose: 7.0,
                    ..test_resolved_step()
                },
                chord: Vec::new(),
                chord_durations: Vec::new(),
                chord_step_transpose: 0.0,
                effect_params: Vec::new(),
                instrument_params: Vec::new(),
                named_params: Vec::new(),
            },
            None,
            None,
            false,
        ));

        assert!(
            queue.pop_owned().is_none(),
            "graph route Off must not enqueue a source-track event or run source-track MIDI FX"
        );
        assert!(track_output_events.is_empty());
    }

    #[test]
    fn graph_runtime_emission_runs_arp_midi_fx_chain() {
        let state = Arc::new(SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        state.pattern.track_params[1].set_midi_fx_chain(vec!["arp".to_string()]);
        let arp_desc = lisp_host::load_midi_fx_descriptor("arp").expect("arp descriptor");
        state.pattern.midi_fx_slots[1][0].apply_descriptor(&arp_desc, 0);
        state.pattern.midi_fx_slots[1][0].defaults.set(0, 4.0);
        let snapshot = state.publish_scheduler_snapshot();

        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new(), Vec::new()],
            vec![
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
            ],
            0,
            0,
        );
        runtime
            .eval(&lisp_host::load_midi_fx_library_source())
            .unwrap();
        let queue = ScheduledEventQueue::<16>::new();
        let mut track_output_events = Vec::new();

        assert!(super::enqueue_emitted_network_event_with_midi_fx(
            &queue,
            &snapshot,
            &mut track_output_events,
            &mut Some(runtime),
            &mut crate::process::ProcessRuntime::default(),
            None,
            0,
            1_000,
            48_000.0,
            0.0,
            EmittedNetworkEventSource::Graph {
                graph_index: 0,
                node_index: 0,
            },
            lisp_host::EmittedAccumulatorEvent {
                origin_note: None,
                offset_beats: 0.0,
                track: Some(1),
                resolved: ResolvedStep {
                    transpose: 7.0,
                    ..test_resolved_step()
                },
                chord: Vec::new(),
                chord_durations: Vec::new(),
                chord_step_transpose: 0.0,
                effect_params: Vec::new(),
                instrument_params: Vec::new(),
                named_params: Vec::new(),
            },
            None,
            None,
            false,
        ));

        let mut scheduled = Vec::new();
        while let Some(event) = queue.pop_owned() {
            match event.kind {
                ScheduledEventKind::NetworkTrigger {
                    track, resolved, ..
                } => scheduled.push((event.sample_time, track, resolved.transpose)),
                other => panic!("expected network trigger, got {other:?}"),
            }
        }
        assert_eq!(scheduled.len(), 4);
        assert!(scheduled
            .iter()
            .all(|(_, track, note)| *track == 1 && *note == 7.0));
        assert_eq!(
            scheduled
                .iter()
                .map(|(sample_time, _, _)| *sample_time)
                .collect::<Vec<_>>(),
            vec![1_000, 13_000, 25_000, 37_000]
        );
    }

    fn publish_test_graph_sequencer(state: Arc<SequencerState>, source: &str) {
        let mut authoring = Runtime::new();
        let publish_state = Arc::clone(&state);
        authoring.register_native("def-sequencer", move |args, _ctx| {
            let published = lisp_host::published_sequencer_from_def_args(&args)?;
            let name = published.name.clone();
            publish_state.publish_sequencer(published);
            Ok(Value::String(name))
        });
        authoring
            .eval_str(source)
            .expect("evaluate test graph sequencer");
    }

    #[test]
    fn scheduler_runtime_imports_jaki_package_without_source_injection() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        let runtime = super::build_scheduler_scratch_runtime(
            state,
            r#"(import alez.jaki.surface :refer (jak))
               (jak "package-import" :16 . . - . -> 0)"#,
            false,
        )
        .0.expect("imported Jaki sequencer should keep the scheduler runtime alive");

        assert!(
            runtime
                .sequencer_defs()
                .iter()
                .any(|definition| definition.name == "package-import"),
            "the scheduler VM must compile the imported macro itself"
        );
    }

    #[test]
    fn scheduler_runtime_keeps_builtin_midi_fx_when_project_scratch_fails() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        let runtime = super::build_scheduler_scratch_runtime(
            Arc::clone(&state),
            r#"(def-sequencer "graph-scratch" :shape (line 1))"#,
            false,
        )
        .0.expect("builtin MIDI FX should keep scheduler runtime alive");
        let names = runtime.midi_fx_names();
        assert!(
            names.iter().any(|name| name == "arp"),
            "scheduler runtime should keep builtin arp after scratch eval failure: {names:?}"
        );
        assert!(
            names.iter().any(|name| name == "trigger-to-track"),
            "scheduler runtime should keep builtin trigger-to-track after scratch eval failure: {names:?}"
        );
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ScheduledTriggerKind {
        Step,
        Network,
    }

    #[derive(Clone, Debug, PartialEq)]
    struct ObservedTrigger {
        kind: ScheduledTriggerKind,
        track: usize,
        sample_time: u64,
        transpose: f32,
        velocity: f32,
        duration: f32,
        retrig: f32,
        retrig_rate: f32,
        sampler_speed: Option<f32>,
        has_speed_param: bool,
    }

    fn observed_triggers<const QUEUE_CAP: usize>(
        queue: &ScheduledEventQueue<QUEUE_CAP>,
    ) -> Vec<ObservedTrigger> {
        let mut out = Vec::new();
        while let Some(event) = queue.pop_owned() {
            match event.kind {
                ScheduledEventKind::ResolvedTrigger {
                    track,
                    resolved,
                    instrument_params,
                    ..
                } => out.push(ObservedTrigger {
                    kind: ScheduledTriggerKind::Step,
                    track,
                    sample_time: event.sample_time,
                    transpose: resolved.transpose,
                    velocity: resolved.velocity,
                    duration: resolved.duration,
                    retrig: resolved.retrig,
                    retrig_rate: resolved.retrig_rate,
                    sampler_speed: None,
                    has_speed_param: instrument_params.iter().any(|param| {
                        param.target == ScheduledInstrumentParamTarget::Synth
                            && param.idx == crate::instruments::sampler::PARAM_SPEED
                            && param.value == 2.5
                    }),
                }),
                ScheduledEventKind::NetworkTrigger {
                    track,
                    resolved,
                    instrument_params,
                    sampler_params,
                    ..
                } => out.push(ObservedTrigger {
                    kind: ScheduledTriggerKind::Network,
                    track,
                    sample_time: event.sample_time,
                    transpose: resolved.transpose,
                    velocity: resolved.velocity,
                    duration: resolved.duration,
                    retrig: resolved.retrig,
                    retrig_rate: resolved.retrig_rate,
                    sampler_speed: Some(sampler_params.playback_speed),
                    has_speed_param: instrument_params.iter().any(|param| {
                        param.target == ScheduledInstrumentParamTarget::Synth
                            && param.idx == crate::instruments::sampler::PARAM_SPEED
                            && param.value == 2.5
                    }),
                }),
                ScheduledEventKind::EffectParams { .. }
                | ScheduledEventKind::InstrumentParams { .. }
                | ScheduledEventKind::RackParams { .. }
                | ScheduledEventKind::RackParamValues { .. }
                | ScheduledEventKind::AudioSlice { .. } => {}
            }
        }
        out.sort_by_key(|event| {
            (
                event.sample_time,
                match event.kind {
                    ScheduledTriggerKind::Step => 0_u8,
                    ScheduledTriggerKind::Network => 1_u8,
                },
                event.track,
            )
        });
        out
    }

    /// docs/jaki-kind-spec.md §4-§5: a `jaki` kind instance publishes a
    /// generator whose tick reads the instance's document (scene slots) as
    /// `self`, and a rack-owned instance's route n plays rack member n.
    fn jaki_instance_triggers(owner_rack: Option<(u64, Vec<usize>)>) -> Vec<(usize, u64)> {
        jaki_instance_triggers_with(
            owner_rack,
            r#"(list (dict :route 0 :mods (list (dict :op "left" :args (list))))
                     (dict :route 1 :mods (list)))"#,
            "(list (list :dot :dot :dot :dot))",
            96_000,
        )
    }

    fn jaki_instance_triggers_with(
        owner_rack: Option<(u64, Vec<usize>)>,
        rows: &'static str,
        figures: &'static str,
        horizon: u64,
    ) -> Vec<(usize, u64)> {
        jaki_instance_observed(owner_rack, rows, figures, horizon, |_| {})
            .into_iter()
            .map(|trigger| (trigger.track, trigger.sample_time))
            .collect()
    }

    /// docs/jaki-kind-spec.md §5: each further pattern in the document's
    /// `patterns` plays as its own voice beside the first — the two together
    /// sound exactly what each plays alone.
    #[test]
    fn jaki_instance_patterns_play_as_independent_voices() {
        const FIRST_ROWS: &str = "(list (dict :route 0 :mods (list)))";
        const FIRST_FIGURES: &str = "(list (list :dot :dot :dot :dot))";
        const SECOND_ROWS: &str = r#"(list (dict :route -1 :mods (list))
                                           (dict :route 2 :mods (list "right")))"#;
        const SECOND_FIGURES: &str = "(list (list :dot :dash))";
        let triggers = |observed: Vec<ObservedTrigger>| -> Vec<(usize, u64)> {
            observed
                .into_iter()
                .map(|trigger| (trigger.track, trigger.sample_time))
                .collect()
        };
        let both = triggers(jaki_instance_observed(
            None,
            FIRST_ROWS,
            FIRST_FIGURES,
            96_000,
            |state| {
                let mut values = Runtime::new();
                let patterns = values
                    .eval_str(&format!(
                        "(list (dict :figures {SECOND_FIGURES} :rows {SECOND_ROWS} :row-count 4))"
                    ))
                    .expect("literal")
                    .expect("a value");
                state
                    .write_current_scene_slot(
                        lisp_host::instance_document_slot(5, "patterns"),
                        crate::process::ProcessLiteral::from_value(&patterns).expect("portable"),
                    )
                    .expect("patterns");
            },
        ));
        let first = jaki_instance_triggers_with(None, FIRST_ROWS, FIRST_FIGURES, 96_000);
        let second = jaki_instance_triggers_with(None, SECOND_ROWS, SECOND_FIGURES, 96_000);
        assert!(!first.is_empty() && !second.is_empty());
        assert!(second.iter().all(|(track, _)| *track == 2));
        let mut expected: Vec<(usize, u64)> = first.into_iter().chain(second).collect();
        expected.sort_by_key(|(track, time)| (*time, *track));
        let mut both = both;
        both.sort_by_key(|(track, time)| (*time, *track));
        assert_eq!(both, expected);
    }

    fn jaki_instance_observed(
        owner_rack: Option<(u64, Vec<usize>)>,
        rows: &'static str,
        figures: &'static str,
        horizon: u64,
        setup: impl FnOnce(&SequencerState) + Send + 'static,
    ) -> Vec<ObservedTrigger> {
        jaki_instance_observed_full(
            owner_rack,
            rows,
            figures,
            ":loop",
            horizon,
            6_000,
            move |state, _| setup(state),
            |_, _, _| {},
        )
    }

    /// [`jaki_instance_observed`] with the instance's `mode`, the scheduler
    /// chunk size, and a hook that sees the published snapshot and the
    /// scheduler (to install graphs that gate the instance, whose generator
    /// id it is handed).
    #[allow(clippy::too_many_arguments)]
    fn jaki_instance_observed_full(
        owner_rack: Option<(u64, Vec<usize>)>,
        rows: &'static str,
        figures: &'static str,
        mode: &'static str,
        horizon: u64,
        chunk_frames: usize,
        setup: impl FnOnce(&Arc<SequencerState>, u64) + Send + 'static,
        scheduler_setup: impl FnOnce(
                &SequencerState,
                &crate::sequencer::SequencerSnapshot,
                &mut SchedulerLookaheadState,
            )
            + Send
            + 'static,
    ) -> Vec<ObservedTrigger> {
        jaki_instance_observed_with_state(
            owner_rack,
            rows,
            figures,
            mode,
            horizon,
            chunk_frames,
            setup,
            scheduler_setup,
        )
        .0
    }

    /// [`jaki_instance_observed_full`] that also returns the keys of the
    /// instance generator's persistent state map after the run.
    #[allow(clippy::too_many_arguments)]
    fn jaki_instance_observed_with_state(
        owner_rack: Option<(u64, Vec<usize>)>,
        rows: &'static str,
        figures: &'static str,
        mode: &'static str,
        horizon: u64,
        chunk_frames: usize,
        setup: impl FnOnce(&Arc<SequencerState>, u64) + Send + 'static,
        scheduler_setup: impl FnOnce(
                &SequencerState,
                &crate::sequencer::SequencerSnapshot,
                &mut SchedulerLookaheadState,
            )
            + Send
            + 'static,
    ) -> (Vec<ObservedTrigger>, Vec<String>) {
        run_with_scheduler_stack(move || {
            let state = Arc::new(SequencerState::new(
                4,
                (0..4).map(|_| default_empty_effect_chain()).collect(),
            ));
            let mut values = Runtime::new();
            let mut literal = |source: &str| {
                let value = values.eval_str(source).expect("literal").expect("a value");
                crate::process::ProcessLiteral::from_value(&value).expect("portable")
            };
            let kind = lisp_host::KindDefinition {
                routes: Vec::new(),
                tags: Vec::new(),
                id: "alez/jaki:jaki".to_string(),
                name: "jaki".to_string(),
                package: Some("alez/jaki".to_string()),
                module: Some("alez.jaki.kind".to_string()),
                sequencer: None,
                generator: Some(crate::sequencer::PublishedSequencer {
                    id: 0,
                    name: "jaki".to_string(),
                    resolution: crate::sequencer::Timebase::Sixteenth as u8,
                    tick_source: "(alez.jaki.doc/tick-patterns-at self.figures self.rows \
                                  self.row-count self.mode self.offset self.patterns)"
                        .to_string(),
                    requires: vec!["alez.jaki.doc".to_string()],
                    graph: None,
                    owner_rack: None,
                    trigger_source: None,
                    before_steps: false,
                }),
                document: vec![
                    ("figures".to_string(), literal("(list (list :dot :dot :dot :dot))")),
                    ("rows".to_string(), literal("(list)")),
                    ("row-count".to_string(), literal("8")),
                    ("mode".to_string(), literal(":loop")),
                    ("offset".to_string(), literal("0")),
                    ("patterns".to_string(), literal("(list)")),
                ],
                state_fields: Vec::new(),
                has_view: true,
                keymap: None,
            };
            lisp_host::register_kind(kind.clone());
            // The document lives in the current pattern: row 0 plays the
            // first route with `left`, row 1 the second route untouched.
            state
                .write_current_scene_slot(lisp_host::instance_document_slot(5, "rows"), literal(rows))
                .expect("rows");
            state
                .write_current_scene_slot(
                    lisp_host::instance_document_slot(5, "figures"),
                    literal(figures),
                )
                .expect("figures");
            state
                .write_current_scene_slot(lisp_host::instance_document_slot(5, "mode"), literal(mode))
                .expect("mode");
            let owner = owner_rack.as_ref().map(|(group_id, _)| *group_id);
            if let Some((group_id, members)) = &owner_rack {
                state.set_rack_memberships(vec![crate::graph::RackMembership {
                    group_id: *group_id,
                    members: members.clone(),
                }]);
            }
            let published = lisp_host::instance_published_sequencer(&kind, 5, owner)
                .expect("a generator instance");
            assert!(published.graph.is_none());
            assert_eq!(published.owner_rack, owner);

            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(); 4],
                vec![EffectDescriptor::builtin_sampler(); 4],
                0,
                0,
            );
            scratch
                .register_published_sequencer(
                    published.id,
                    published.name.clone(),
                    crate::sequencer::Timebase::from_index(published.resolution as u32),
                    published.tick_source.clone(),
                    &published.requires,
                )
                .expect("register the instance generator");

            setup(&state, published.id);
            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler
                .generator_runtime
                .sync_definitions(&scratch.sequencer_defs(), 0.0);
            if let Some(group_id) = owner {
                scheduler.generator_owner_racks.insert(published.id, group_id);
            }
            let mut scratch_runtime = Some(scratch);
            let snapshot = state.publish_scheduler_snapshot();
            scheduler_setup(&state, &snapshot, &mut scheduler);
            let queue = ScheduledEventQueue::<256>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            // One bar at 24000 samples per quarter.
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                horizon,
                48_000,
                chunk_frames,
                24_000.0,
                0,
                false,
                false,
            );
            let errors: Vec<String> = state
                .drain_generator_tick_errors()
                .into_iter()
                .map(|notice| notice.error)
                .collect();
            assert!(errors.is_empty(), "the instance tick must not fail: {errors:?}");
            let state_keys = scheduler.generator_runtime.instance_state_keys(published.id);
            (observed_triggers(&queue), state_keys)
        })
    }

    /// docs/jaki-trig-modes-spec.md: a neuron routed to a jaki instance
    /// gates it. Track 0's step 0 seeds the neuron once; its self-edge
    /// re-fires it every 4 sixteenths with note +5, velocity 0.5 and a
    /// `dur_steps` gate. The instance's rows play `left` hits on track 1 and
    /// `right` hits on track 2 of `. . . .` (L R L R). Chunks are audio-block
    /// sized, so a fire must reach the instance on its own boundary.
    fn jaki_gated_by_neuron(mode: &'static str, dur_steps: u32) -> Vec<ObservedTrigger> {
        jaki_driven_by_neuron(mode, dur_steps, 4, false)
    }

    /// [`jaki_gated_by_neuron`] with the neuron's re-fire period in
    /// sixteenths, and `restart` routing it to the instance's restart input
    /// (spec §5) instead of its gate.
    fn jaki_driven_by_neuron(
        mode: &'static str,
        dur_steps: u32,
        delay_steps: u32,
        restart: bool,
    ) -> Vec<ObservedTrigger> {
        jaki_driven_by_neuron_with_state(
            r#"(list (dict :route 1 :mods (list "left")) (dict :route 2 :mods (list "right")))"#,
            mode,
            dur_steps,
            delay_steps,
            restart,
            96_000,
        )
        .0
        .into_iter()
        .filter(|trigger| trigger.kind == ScheduledTriggerKind::Network)
        .collect()
    }

    /// [`jaki_driven_by_neuron`] with the instance's rows and the horizon,
    /// returning every observed trigger plus the instance's state keys.
    fn jaki_driven_by_neuron_with_state(
        rows: &'static str,
        mode: &'static str,
        dur_steps: u32,
        delay_steps: u32,
        restart: bool,
        horizon: u64,
    ) -> (Vec<ObservedTrigger>, Vec<String>) {
        jaki_instance_observed_with_state(
            None,
            rows,
            "(list (list :dot :dot :dot :dot))",
            mode,
            horizon,
            512,
            move |state, jaki_id| {
                state.toggle_step_and_clear_plocks(0, 0);
                publish_test_graph_sequencer(
                    Arc::clone(state),
                    &format!(
                        r#"
                        (def-sequencer "jaki-gate-graph"
                          :shape (line 1)
                          :energy-decay 1
                          :reset-every 0
                          :seed-on-reset 0
                          :max-poly 8
                          :max-poly-selection :deterministic
                          :duration (steps {dur_steps})
                          (def-node nrn
                            :resolution :16
                            :delay {delay_steps}
                            :quantize :16
                            :route 3
                            :seed-from 0
                            :reduce :sum
                            :params ((threshold :float 0 4 :default 0.5))
                            :state ((energy :leak (per-step :energy-decay)))
                            :update (if (>= (energy) (param :threshold))
                                      (emit :note 5 :vel 0.5)
                                      false))
                          (edges
                            :from nrn
                            :to nrn
                            :topology (all-to-all)
                            :gather (edge :weight)
                            :params ((weight :float -1 1 :default 0))))
                        "#
                    ),
                );
                let published = state
                    .published_sequencers()
                    .into_iter()
                    .find(|seq| seq.name == "jaki-gate-graph")
                    .expect("published graph");
                let manifest = published.graph.as_ref().expect("graph manifest");
                let edge_group = crate::graph::edge_set_group_id(&manifest.edge_sets[0]);
                state
                    .edit_current_graph_overrides(|graphs| {
                        graphs.push(ProjectGraphOverrides {
                            sequencer_id: published.id,
                            sequencer_name: published.name.clone(),
                            owner_rack: None,
                            node_intrinsics: vec![ProjectGraphNodeIntrinsicOverride { route_variant: None,
                                group: "nrn".to_string(),
                                instance: 0,
                                resolution: None,
                                delay_steps: None,
                                quantize: None,
                                route: Some(if restart {
                                    ProjectGraphRouteOverride::GeneratorRestart(jaki_id)
                                } else {
                                    ProjectGraphRouteOverride::Generator(jaki_id)
                                }),
                                seed_from: Some(ProjectGraphSeedFrom::Tracks(vec![0])),
                                seed_on_reset: None,
                                duration: None,
                                swing: None,
                                neural_group: None,
                                process_chain: None,
                            }],
                            node_params: Vec::new(),
                            edge_params: vec![ProjectGraphEdgeParamOverride {
                                group: edge_group,
                                from: 0,
                                to: 0,
                                param: "weight".to_string(),
                                value: 1.0,
                            }],
                            reset_every_beats: None,
                            max_poly: None,
                            max_poly_selection: None,
                            node_count: None,
                            group_gain: None,
                            group_coupling: None,
                            group_trace_decay: None,
                            group_coupling_scale: None,
                            group_excite_floor: None,
                        });
                        Ok(())
                    })
                    .expect("route the neuron to the jaki instance");
            },
            |state, snapshot, scheduler| {
                let manifests = state
                    .published_sequencers()
                    .into_iter()
                    .filter_map(|seq| seq.graph)
                    .collect::<Vec<_>>();
                reconcile_graph_runtimes(
                    manifests,
                    &snapshot.graph_overrides,
                    &[],
                    &mut scheduler.graph_runtimes,
                    &mut scheduler.graph_manifests,
                    scheduler.clock.total_beats,
                );
                assert_eq!(scheduler.graph_runtimes.len(), 1);
            },
        )
    }

    /// Every `:retrig` fire rewinds the instance (a backward cycle jump that
    /// bumps its seq epoch). A `(seq :hit …)` value's counters restart per
    /// window, and they restart in place: the generator's state map must not
    /// grow by a fresh key set per fire.
    #[test]
    fn retrig_jaki_rewinds_keep_the_seq_counter_state_bounded() {
        const ROWS: &str = r#"(list (dict :route 1 :mods (list (list "vel" (list "seq" ":hit" 0.25 0.5 0.75 1))))
                                   (dict :route 2 :mods (list "right")))"#;
        // Windows of 5 units over a 4-unit cycle: each one reaches cycle 1,
        // so the next fire's rewind to cycle 0 is a backward jump.
        let run = |horizon: u64| {
            let (hits, keys) = jaki_driven_by_neuron_with_state(ROWS, ":retrig", 5, 8, false, horizon);
            let hits: Vec<ObservedTrigger> = hits
                .into_iter()
                .filter(|trigger| trigger.kind == ScheduledTriggerKind::Network && trigger.track == 1)
                .collect();
            let seq_keys = keys.iter().filter(|key| key.starts_with("seq:")).count();
            (hits, seq_keys)
        };
        let (short_hits, short_keys) = run(144_000);
        let (long_hits, long_keys) = run(480_000);
        assert!(short_keys > 0, "the seq value keeps counters");
        let first = long_hits.first().expect("left-hand hits").sample_time;
        // Each window's first left-hand hit restarts the seq at its first value.
        let window_starts: Vec<u32> = long_hits
            .iter()
            .filter(|hit| (hit.sample_time - first) % 48_000 == 0)
            .map(|hit| hit.velocity.to_bits())
            .collect();
        assert!(window_starts.len() >= 6, "many rewinds: {long_hits:#?}");
        assert_eq!(
            window_starts,
            vec![window_starts[0]; window_starts.len()],
            "every window restarts the seq: {long_hits:#?}"
        );
        assert!(long_hits.len() > short_hits.len());
        assert_eq!(long_keys, short_keys, "rewinds must not grow the state map");
    }

    #[test]
    fn a_neuron_routed_to_a_retrig_jaki_restarts_it_on_every_fire() {
        let hits = jaki_gated_by_neuron(":retrig", 2);
        // The fire itself never sounds: the neuron routes to no track.
        assert!(hits.iter().all(|hit| hit.track == 1 || hit.track == 2), "{hits:#?}");
        assert!(hits.len() >= 6, "several two-unit windows: {hits:#?}");
        let first = hits[0].sample_time;
        assert_eq!(first % 6_000, 0, "the first hit lands on the fire's own boundary");
        // The horizon may cut the last window after its first unit.
        for (window, pair) in hits.chunks_exact(2).enumerate() {
            let start = first + window as u64 * 24_000;
            // Each fire rewinds to unit 0: left hand (track 1), then right.
            assert_eq!(
                (pair[0].track, pair[0].sample_time, pair[1].track, pair[1].sample_time),
                (1, start, 2, start + 6_000),
                "window {window}: {hits:#?}"
            );
        }
        assert_eq!(
            hits.chunks_exact(2).map(|pair| pair[0].velocity).collect::<Vec<_>>(),
            vec![hits[0].velocity; hits.len() / 2],
            "a rewind restarts the velocity model too: {hits:#?}"
        );
        for hit in &hits {
            assert_eq!(hit.transpose, 5.0, "the fire's note adds: {hit:?}");
            assert!(hit.velocity > 0.0 && hit.velocity <= 0.5 + 1e-6, "the fire's vel scales: {hit:?}");
        }
    }

    #[test]
    fn a_neuron_routed_to_a_continue_jaki_advances_it_one_window_per_fire() {
        let hits = jaki_gated_by_neuron(":continue", 1);
        assert!(hits.len() >= 3, "{hits:#?}");
        let first = hits[0].sample_time;
        for (k, hit) in hits.iter().enumerate() {
            // One unit per fire, picking up where the last stopped: L R L R.
            assert_eq!(
                (hit.track, hit.sample_time),
                (if k % 2 == 0 { 1 } else { 2 }, first + k as u64 * 24_000),
                "hit {k}: {hits:#?}"
            );
        }
    }

    #[test]
    fn a_neuron_on_a_jaki_restart_input_rewinds_a_looping_pattern() {
        // The neuron is seeded by track 0's downbeat step and fires 3 units
        // later, on beat 0.75, then every 3 units (1.5, 2.25, 3.0, 3.75). The
        // looping `. . . .` (L R L R on tracks 1 / 2) runs free from the
        // downbeat until the first fire, then replays its first three units
        // from every fire, velocity model fresh each time.
        let hits = jaki_driven_by_neuron(":loop", 1, 3, true);
        let tracks: Vec<usize> = hits.iter().map(|hit| hit.track).collect();
        assert_eq!(
            tracks,
            vec![1, 2, 1, 1, 2, 1, 1, 2, 1, 1, 2, 1, 1, 2, 1, 1],
            "rewound on every fire: {hits:#?}"
        );
        for fire_beat in [0.75_f64, 1.5, 2.25, 3.0, 3.75] {
            let hit = hits
                .iter()
                .find(|hit| hit.sample_time == (fire_beat * 24_000.0) as u64)
                .expect("a hit on the fire's boundary");
            assert_eq!((hit.track, hit.velocity), (1, hits[0].velocity), "fresh at {fire_beat}");
        }
        assert!(hits.iter().all(|hit| hit.transpose == 0.0), "a restart carries no payload");
    }

    #[test]
    fn a_looping_jaki_ignores_a_neuron_routed_to_it() {
        let hits = jaki_gated_by_neuron(":loop", 1);
        // The transport clock plays every unit, at the pattern's own velocity.
        assert_eq!(hits.len(), 16, "{hits:#?}");
        assert!(hits.iter().all(|hit| hit.transpose == 0.0), "{hits:#?}");
    }

    #[test]
    fn a_jaki_instance_plays_its_document() {
        let triggers = jaki_instance_triggers(None);
        // `. . . .` alternates hands L R L R: row 0 (`left`) hits units 0 and
        // 2 of every 4-unit cycle on track 0; row 1 hits all four on track 1.
        let on = |track: usize| triggers.iter().filter(|(t, _)| *t == track).count();
        assert_eq!(on(0), 8, "{triggers:?}");
        assert_eq!(on(1), 16, "{triggers:?}");
        assert_eq!(on(2) + on(3), 0, "{triggers:?}");
    }

    #[test]
    fn jaki_hits_take_the_p_locks_of_the_untriggered_step_they_land_on() {
        // Track 1 has no triggers, only off-step sampler-speed p-locks on
        // steps 1 and 4. Row 1 hits every sixteenth, so a hit at sample
        // k*6000 lands on step k: steps 1 and 4 play their locks AT the onset
        // (a per-hit instrument latches there), every other step plays the
        // base value.
        let triggers = jaki_instance_observed(
            None,
            r#"(list (dict :route 0 :mods (list (dict :op "left" :args (list))))
                     (dict :route 1 :mods (list)))"#,
            "(list (list :dot :dot :dot :dot))",
            96_000,
            |state| {
                let slot = &state.pattern.instrument_slots[1];
                slot.apply_descriptor(&EffectDescriptor::builtin_sampler(), 12);
                slot.set_plock(1, 12, 0.5);
                slot.set_plock(4, 12, 2.0);
            },
        );
        let speed_at = |step: u64| {
            triggers
                .iter()
                .find(|trigger| trigger.track == 1 && trigger.sample_time == step * 6_000)
                .and_then(|trigger| trigger.sampler_speed)
        };
        assert_eq!(speed_at(1), Some(0.5), "{triggers:?}");
        assert_eq!(speed_at(2), Some(1.0), "{triggers:?}");
        assert_eq!(speed_at(4), Some(2.0), "{triggers:?}");
        assert_eq!(speed_at(5), Some(1.0), "{triggers:?}");
    }

    #[test]
    fn a_jaki_row_with_every_rev_keeps_playing() {
        // `. . -` (4 units) over four bars = 16 cycles; `(every 4 rev)`
        // reverses every fourth cycle but never silences the row.
        let triggers = jaki_instance_triggers_with(
            None,
            r#"(list (dict :route 0 :mods (list (dict :op "left" :args (list))))
                     (dict :route 1 :mods (list (dict :op "every" :args (list 4 "rev")))))"#,
            "(list (list :dot :dot :dash))",
            384_000,
        );
        let on = |track: usize| triggers.iter().filter(|(t, _)| *t == track).count();
        assert!(on(0) > 0, "{triggers:?}");
        assert!(on(1) >= 16 * 3, "row 1 must play every cycle: {triggers:?}");
    }

    #[test]
    fn a_jaki_row_takes_figure_transforms_like_velocity_words() {
        // Route words fall back to figure transforms: `(split last)` turns the
        // dash into two dots (one more hit per cycle) and the velocity words
        // are accepted instead of silently dropped.
        let triggers = jaki_instance_triggers_with(
            None,
            r#"(list (dict :route 0 :mods (list (dict :op "dotdecay" :args (list 0.5))
                                                (dict :op "minvel" :args (list 0.1))))
                     (dict :route 1 :mods (list (dict :op "split" :args (list "last")))))"#,
            "(list (list :dot :dot :dash))",
            96_000,
        );
        let on = |track: usize| triggers.iter().filter(|(t, _)| *t == track).count();
        assert!(on(0) > 0, "{triggers:?}");
        assert_eq!(on(1), 16, "four dots per 4-unit cycle, four cycles: {triggers:?}");
    }

    #[test]
    fn a_jaki_row_plays_sexp_slot_items_with_per_cycle_lists() {
        // docs/sexp-slot-spec.md §3: a row's mods are the slot's items, and
        // any list in them cycles per cycle. `(fast (1 2))` doubles every
        // other cycle; `(left left right)` picks a hand per cycle;
        // `(every 2 (rev swap))` alternates its word and never silences.
        let triggers = jaki_instance_triggers_with(
            None,
            r#"(list (dict :route 0 :mods (list (list "fast" (list 1 2))))
                     (dict :route 1 :mods (list (list "left" "left" "right")))
                     (dict :route 2 :mods (list (list "every" 2 (list "rev" "swap"))))
                     (dict :route 3 :mods (list (dict :op "left" :args (list)))))"#,
            "(list (list :dot :dot :dot :dot))",
            96_000,
        );
        let on = |track: usize| triggers.iter().filter(|(t, _)| *t == track).count();
        // Four 4-unit cycles: plain would be 16; fast 2 on cycles 1 and 3
        // adds a second pass inside those cycles.
        assert!(on(0) > 16, "fast (1 2) doubles alternate cycles: {triggers:?}");
        // One hand per cycle: two hits a cycle whichever hand it is.
        assert_eq!(on(1), 8, "{triggers:?}");
        assert!(on(2) > 0, "{triggers:?}");
        // A record saved before the slot still reads: `left` halves the
        // plain row's 16 hits.
        assert_eq!(on(3), 8, "{triggers:?}");
    }

    #[test]
    fn a_jaki_figure_count_and_every_fig_row_play() {
        // `. -` ×2 is one 6-unit cycle. Row 0 plays it plain: one hit per
        // unit, 16 over the bar. Row 1 ghosts every 2nd figure, and a ghosted
        // dash drops its first hit: one hit fewer per full cycle (cycles
        // [0,6) and [6,12); [12,16) never reaches figure 1's dash).
        let triggers = jaki_instance_triggers_with(
            None,
            r#"(list (dict :route 0 :mods (list))
                     (dict :route 1 :mods (list (list "every-fig" 2 "ghost"))))"#,
            "(list (list 2 :dot :dash))",
            96_000,
        );
        let on = |track: usize| triggers.iter().filter(|(t, _)| *t == track).count();
        assert_eq!(on(0), 16, "{triggers:?}");
        assert_eq!(on(1), 14, "{triggers:?}");
    }

    #[test]
    fn a_jaki_every_and_every_fig_gate_retiming_and_filter_words() {
        let on = |triggers: &[(usize, u64)], track: usize| {
            triggers.iter().filter(|(t, _)| *t == track).count()
        };
        // `. . . .`, four 4-unit cycles. (every 2 (fast 2)) doubles cycles
        // 1 and 3: 4 + 8 + 4 + 8.
        let triggers = jaki_instance_triggers_with(
            None,
            r#"(list (dict :route 0 :mods (list (list "every" 2 (list "fast" 2)))))"#,
            "(list (list :dot :dot :dot :dot))",
            96_000,
        );
        assert_eq!(on(&triggers, 0), 24, "{triggers:?}");
        // `. .` ×2: (every-fig 2 (fast 2)) doubles figure 1 only, 2 + 4
        // hits per 4-unit cycle. (every-fig 2 left) keeps figure 0 whole and
        // figure 1's left-hand hit: 3 per cycle.
        let triggers = jaki_instance_triggers_with(
            None,
            r#"(list (dict :route 0 :mods (list (list "every-fig" 2 (list "fast" 2))))
                     (dict :route 1 :mods (list (list "every-fig" 2 "left"))))"#,
            "(list (list 2 :dot :dot))",
            96_000,
        );
        assert_eq!(on(&triggers, 0), 24, "{triggers:?}");
        assert_eq!(on(&triggers, 1), 12, "{triggers:?}");
    }

    #[test]
    fn a_jaki_quant_row_lands_every_hit_on_its_grid() {
        // `. .` ×2 on sixteenths (unit k plays at k * 6000). (quant :8) snaps units 0 1 2 3 onto eighths 0 2 2 0: two
        // hits per 4-unit cycle, both on the eighth grid, since hits snapped
        // onto one point sound once. (every-fig 2 (quant :4)) snaps only
        // figure 1 (units 2 3) onto the bar line: units 0 and 1 remain.
        let triggers = jaki_instance_triggers_with(
            None,
            r#"(list (dict :route 0 :mods (list (list "quant" ":8")))
                     (dict :route 1 :mods (list (list "every-fig" 2 (list "quant" ":4")))))"#,
            "(list (list 2 :dot :dot))",
            96_000,
        );
        let times = |track: usize| -> Vec<u64> {
            triggers.iter().filter(|(t, _)| *t == track).map(|(_, time)| *time).collect()
        };
        assert_eq!(times(0), vec![0, 12_000, 24_000, 36_000, 48_000, 60_000, 72_000, 84_000]);
        assert_eq!(times(1), vec![0, 6_000, 24_000, 30_000, 48_000, 54_000, 72_000, 78_000]);
    }

    /// [`jaki_instance_observed`] with the instance clock offset (eseq-jrrq)
    /// in sixteenths, as (track, sample time, transpose, velocity) tuples.
    fn jaki_offset_triggers(
        rows: &'static str,
        figures: &'static str,
        offset: i64,
        horizon: u64,
    ) -> Vec<(usize, u64, f32, f32)> {
        jaki_instance_observed(None, rows, figures, horizon, move |state| {
            let mut values = Runtime::new();
            let value = values
                .eval_str(&offset.to_string())
                .expect("literal")
                .expect("a value");
            state
                .write_current_scene_slot(
                    lisp_host::instance_document_slot(5, "offset"),
                    crate::process::ProcessLiteral::from_value(&value).expect("portable"),
                )
                .expect("offset");
        })
        .into_iter()
        .map(|t| (t.track, t.sample_time, t.transpose, t.velocity))
        .collect()
    }

    #[test]
    fn a_jaki_clock_offset_translates_the_whole_stream_in_time() {
        // eseq-jrrq: an offset plays the identical stream earlier, not a
        // rotation inside the cycle. Per-cycle variation — (slow 2) on one
        // hand, (every 3 (fast 2)), a cycled transpose — must line up hit for
        // hit: offset -2 at time T is offset 0 at T + 2 sixteenths.
        const ROWS: &str = r#"(list (dict :route 0 :mods (list "right" (list "slow" 2)))
                                    (dict :route 1 :mods (list (list "every" 3 (list "fast" 2))))
                                    (dict :route 2 :mods (list (list "note" (list 0 7 12)))))"#;
        const FIGURES: &str = "(list (list :dot :dash :dot) (list :dot :dash :dot))";
        const SIXTEENTH: u64 = 6_000;
        const HORIZON: u64 = 192_000;
        let plain = jaki_offset_triggers(ROWS, FIGURES, 0, HORIZON);
        let early = jaki_offset_triggers(ROWS, FIGURES, -2, HORIZON);
        let shift = 2 * SIXTEENTH;
        let expected: Vec<_> = plain
            .iter()
            .filter(|(_, time, _, _)| *time >= shift)
            .map(|(track, time, note, vel)| (*track, time - shift, *note, *vel))
            .collect();
        let compared: Vec<_> = early
            .iter()
            .filter(|(_, time, _, _)| *time < HORIZON - shift)
            .copied()
            .collect();
        assert!(expected.len() > 20, "{plain:?}");
        assert_eq!(compared, expected);
        // A positive offset delays it; its pre-roll is silent.
        let late = jaki_offset_triggers(ROWS, FIGURES, 2, HORIZON);
        assert!(late.iter().all(|(_, time, _, _)| *time >= shift), "{late:?}");
        let delayed: Vec<_> = plain
            .iter()
            .filter(|(_, time, _, _)| *time < HORIZON - shift)
            .map(|(track, time, note, vel)| (*track, time + shift, *note, *vel))
            .collect();
        assert_eq!(late, delayed);
    }

    #[test]
    fn a_jaki_clock_offset_keeps_seq_counters_on_their_hits() {
        // eseq-jrrq, the reported case: (seq :hit …) notes and (seq :fig …)
        // velocities are stateful counters. Offset -6 starts the stream six
        // sixteenths in, so without the muted pre-roll each counter began on
        // the wrong hit and the notes played rotated against the rhythm.
        const ROWS: &str = r#"(list
            (dict :route 0 :mods (list "left"
                (list "note" (list "seq" ":hit" -9 -9 (list -12 -14) -10 -13))
                (list "every" 2 "accent") (list "on" "dot" "stac") (list "slow" 2)))
            (dict :route 1 :mods (list "right"
                (list "note" (list "seq" ":hit" -6 -8 3 -1)) (list "shift" 2)
                (list "vel*" (list "seq" ":fig" 0.5 0.15)) (list "slow" 4)))
            (dict :route 2 :mods (list "right" (list "every-fig" 3 (list "vel*" 0.55))
                (list "on" "dot" (list "note+" 4)) (list "slow" (list 1 2)))))"#;
        const FIGURES: &str = "(list (list :dot :dash :dot) (list :dot :dash :dot))";
        const HORIZON: u64 = 288_000;
        let shift = 6 * 6_000;
        let plain = jaki_offset_triggers(ROWS, FIGURES, 0, HORIZON);
        let early = jaki_offset_triggers(ROWS, FIGURES, -6, HORIZON);
        let expected: Vec<_> = plain
            .iter()
            .filter(|(_, time, _, _)| *time >= shift)
            .map(|(track, time, note, vel)| (*track, time - shift, *note, *vel))
            .collect();
        let compared: Vec<_> = early
            .iter()
            .filter(|(_, time, _, _)| *time < HORIZON - shift)
            .copied()
            .collect();
        assert!(expected.len() > 20, "{plain:?}");
        assert_eq!(compared, expected);
    }

    #[test]
    fn a_jaki_quant_snaps_on_the_transport_grid_under_an_offset() {
        // eseq-jrrq: (quant :8) under offset -1 still lands on transport
        // eighths, not on eighths of the shifted pattern.
        let triggers = jaki_offset_triggers(
            r#"(list (dict :route 0 :mods (list (list "quant" ":8"))))"#,
            "(list (list :dot :dot :dot :dot))",
            -1,
            96_000,
        );
        assert!(!triggers.is_empty());
        assert!(triggers.iter().all(|(_, time, _, _)| time % 12_000 == 0), "{triggers:?}");
    }

    #[test]
    fn a_jaki_quant_snaps_on_the_transport_grid_across_odd_cycles() {
        // `. -` is a 3-unit cycle: cycle starts drift off the quarter grid
        // (0, 3, 6, 9 …). (quant :4) lands every hit on a transport quarter.
        let triggers = jaki_offset_triggers(
            r#"(list (dict :route 0 :mods (list (list "quant" ":4"))))"#,
            "(list (list :dot :dash))",
            0,
            96_000,
        );
        let times: Vec<u64> = triggers.iter().map(|(_, time, _, _)| *time).collect();
        assert!(!times.is_empty());
        assert!(times.iter().all(|time| time % 24_000 == 0), "{times:?}");
    }

    #[test]
    fn a_jaki_every_fig_note_transposes_only_the_picked_figures() {
        // `. .` ×2 = one 4-unit cycle; (note 5) then (every-fig 2 (note (12
        // 7))): figure 0 keeps 5, figure 1 plays 12 on cycle 0, 7 on cycle 1.
        let triggers = jaki_instance_observed(
            None,
            r#"(list (dict :route 0 :mods (list (list "note" 5)
                                                (list "every-fig" 2 (list "note" (list 12 7))))))"#,
            "(list (list 2 :dot :dot))",
            48_000,
            |_| {},
        );
        let notes: Vec<f32> = triggers.iter().map(|trigger| trigger.transpose).collect();
        assert_eq!(notes, vec![5.0, 5.0, 12.0, 12.0, 5.0, 5.0, 7.0, 7.0], "{triggers:?}");
    }

    #[test]
    fn a_jaki_on_row_scopes_retiming_drops_and_transpose() {
        // Figures `. .` `. .` = one 4-unit cycle, four cycles. Row 0 doubles
        // figure 2 only: 2 + 4 per cycle. Row 1 drops figure 2 every other
        // time it plays: 4 2 4 2. Row 2 raises figure 1's left hit by 7
        // over the route's note 5.
        let triggers = jaki_instance_observed(
            None,
            r#"(list (dict :route 0 :mods (list (list "on" (list "fig" 2) (list "fast" 2))))
                     (dict :route 1 :mods (list (list "on" (list "nth" 2 (list "fig" 2)) "rest")))
                     (dict :route 2 :mods (list (list "note" 5)
                                                (list "on" (list "and" (list "fig" 1) "left")
                                                      (list "note+" 7)))))"#,
            "(list (list :dot :dot) (list :dot :dot))",
            96_000,
            |_| {},
        );
        let on = |track: usize| triggers.iter().filter(|t| t.track == track).count();
        assert_eq!(on(0), 24, "{triggers:?}");
        assert_eq!(on(1), 12, "{triggers:?}");
        let notes: Vec<f32> =
            triggers.iter().filter(|t| t.track == 2).map(|t| t.transpose).collect();
        assert_eq!(notes, [12.0, 5.0, 5.0, 5.0].repeat(4), "{triggers:?}");
    }

    /// A generator instance whose `:trigger` names track 0 (eseq-hvni):
    /// every step played there opens its gate on that step's own boundary.
    /// The tick emits one hit on track 1 per new gate epoch; returns the
    /// samples of track 0's steps and of track 1's hits over two bars, one
    /// sixteenth per lookahead call like the live driver, and the generator
    /// errors reported.
    fn generator_triggered_by_track(trigger_source: &'static str) -> (Vec<u64>, Vec<u64>, Vec<String>) {
        let (steps, hits, _, errors) = generator_triggered_with_driver(trigger_source, None);
        (steps, hits, errors)
    }

    /// [`generator_triggered_by_track`] plus an optional ungated `driver`
    /// generator (its tick source) registered ahead of the gated one; also
    /// returns track 2's samples.
    fn generator_triggered_with_driver(
        trigger_source: &'static str,
        driver: Option<&'static str>,
    ) -> (Vec<u64>, Vec<u64>, Vec<u64>, Vec<String>) {
        generator_triggered_with_driver_in_chunks(trigger_source, driver, 6_000)
    }

    /// [`generator_triggered_with_driver`], `chunk` samples per lookahead
    /// call.
    fn generator_triggered_with_driver_in_chunks(
        trigger_source: &'static str,
        driver: Option<&'static str>,
        chunk: u64,
    ) -> (Vec<u64>, Vec<u64>, Vec<u64>, Vec<String>) {
        run_with_scheduler_stack(move || {
            let state = Arc::new(SequencerState::new(
                4,
                (0..4).map(|_| default_empty_effect_chain()).collect(),
            ));
            for step in [0, 4] {
                state.toggle_step_and_clear_plocks(0, step);
            }
            let mut values = Runtime::new();
            let mut literal = |source: &str| {
                let value = values.eval_str(source).expect("literal").expect("a value");
                crate::process::ProcessLiteral::from_value(&value).expect("portable")
            };
            let kind = lisp_host::KindDefinition {
                routes: Vec::new(),
                tags: Vec::new(),
                id: "test:gated".to_string(),
                name: "gated".to_string(),
                package: None,
                module: None,
                sequencer: None,
                generator: Some(crate::sequencer::PublishedSequencer {
                    id: 0,
                    name: "gated".to_string(),
                    resolution: crate::sequencer::Timebase::Sixteenth as u8,
                    tick_source: "(let ((epoch (get (gen-gate) :epoch))) \
                                  (if (> epoch (state-get \"epoch\" 0)) \
                                    (do (state-set! \"epoch\" epoch) \
                                        (seq-emit :track 1 :at :now :note 0 :vel 1 :dur 0.1)) \
                                    nil))"
                        .to_string(),
                    requires: Vec::new(),
                    graph: None,
                    owner_rack: None,
                    trigger_source: Some(trigger_source.to_string()),
                    before_steps: false,
                }),
                document: vec![("src".to_string(), literal("0"))],
                state_fields: Vec::new(),
                has_view: true,
                keymap: None,
            };
            lisp_host::register_kind(kind.clone());
            state
                .write_current_scene_slot(lisp_host::instance_document_slot(5, "src"), literal("0"))
                .expect("src");
            let published = lisp_host::instance_published_sequencer(&kind, 5, None).expect("generator");
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(); 4],
                vec![EffectDescriptor::builtin_sampler(); 4],
                0,
                0,
            );
            scratch
                .register_published_sequencer(
                    published.id,
                    published.name.clone(),
                    crate::sequencer::Timebase::from_index(published.resolution as u32),
                    published.tick_source.clone(),
                    &published.requires,
                )
                .expect("register");
            scratch
                .set_sequencer_trigger(published.id, published.trigger_source.as_deref())
                .expect("trigger");
            if let Some(driver) = driver {
                scratch
                    .register_published_sequencer(
                        9,
                        "driver".to_string(),
                        crate::sequencer::Timebase::Sixteenth,
                        driver.to_string(),
                        &[],
                    )
                    .expect("register driver");
            }
            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler.generator_runtime.sync_definitions(&scratch.sequencer_defs(), 0.0);
            let mut scratch_runtime = Some(scratch);
            let snapshot = state.publish_scheduler_snapshot();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            // 24000 samples per quarter: a sixteenth is 6000, a bar 96000.
            let (mut now, mut until) = (0u64, 0u64);
            let mut observed = Vec::new();
            while now < 2 * 96_000 {
                let queue = ScheduledEventQueue::<256>::new();
                let result = schedule_playing_lookahead(
                    &mut scheduler,
                    &state,
                    &snapshot,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    snapshot.transport.pattern_epoch,
                    now,
                    now + chunk,
                    48_000,
                    6_000,
                    24_000.0,
                    until,
                    false,
                    false,
                );
                until = result.scheduled_until_sample;
                observed.extend(observed_triggers(&queue));
                now += chunk;
            }
            let errors: Vec<String> =
                state.drain_generator_tick_errors().into_iter().map(|notice| notice.error).collect();
            let on = |track| {
                // The lookahead runs ahead of `now`: keep the two bars.
                let mut samples: Vec<u64> = observed
                    .iter()
                    .filter(|t| t.track == track && t.sample_time < 2 * 96_000)
                    .map(|t| t.sample_time)
                    .collect();
                samples.sort();
                samples
            };
            (on(0), on(1), on(2), errors)
        })
    }

    #[test]
    fn a_generators_trigger_track_opens_its_gate_on_each_steps_own_boundary() {
        let (steps, hits, errors) = generator_triggered_by_track("self.src");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(steps, [0, 24_000, 96_000, 120_000], "track 0 plays steps 0 and 4 each bar");
        assert_eq!(hits, steps, "each step gates the generator on its own boundary, downbeats included");
    }

    #[test]
    fn a_generator_without_a_trigger_track_stays_closed() {
        let (steps, hits, errors) = generator_triggered_by_track("-1");
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(steps.len(), 4);
        assert!(hits.is_empty(), "{hits:?}");
    }

    #[test]
    fn a_trigger_that_errors_is_reported_once_and_parked() {
        let (steps, hits, errors) = generator_triggered_by_track("(no-such-function self.src)");
        assert_eq!(steps.len(), 4, "the track still plays");
        assert!(hits.is_empty(), "{hits:?}");
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].starts_with("trigger:"), "{errors:?}");
    }

    /// Perf probe: a five-row jaki instance (two `. -` figures, modifier-heavy
    /// rows) ticked for 16 bars, one sixteenth per lookahead call like the
    /// live driver. Prints per-call percentiles; ~1.5 ms of each call is the
    /// harness clock, not the generator (compare `JAKI_TICK='(+ 1 2)'`).
    /// `JAKI_TICK` replaces the tick source, `JAKI_DUMP=<path>` writes every
    /// scheduled event for before/after output diffs.
    /// cargo nextest run --release -p sequencer --run-ignored only -E 'test(jaki_tick_cost_probe)' --no-capture
    #[test]
    #[ignore]
    fn jaki_tick_cost_probe() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                8,
                (0..8).map(|_| default_empty_effect_chain()).collect(),
            ));
            let mut values = Runtime::new();
            let mut literal = |source: &str| {
                let value = values.eval_str(source).expect("literal").expect("a value");
                crate::process::ProcessLiteral::from_value(&value).expect("portable")
            };
            let kind = lisp_host::KindDefinition {
                routes: Vec::new(),
                tags: Vec::new(),
                id: "alez/jaki:jaki".to_string(),
                name: "jaki".to_string(),
                package: Some("alez/jaki".to_string()),
                module: Some("alez.jaki.kind".to_string()),
                sequencer: None,
                generator: Some(crate::sequencer::PublishedSequencer {
                    id: 0,
                    name: "jaki".to_string(),
                    resolution: crate::sequencer::Timebase::Sixteenth as u8,
                    tick_source: std::env::var("JAKI_TICK").unwrap_or_else(|_| {
                        "(alez.jaki.doc/tick self.figures self.rows self.row-count self.mode)".to_string()
                    }),
                    requires: vec!["alez.jaki.doc".to_string()],
                    graph: None,
                    owner_rack: None,
                    trigger_source: None,
                    before_steps: false,
                }),
                document: vec![
                    ("figures".to_string(), literal("(list (list :dot :dot :dot :dot))")),
                    ("rows".to_string(), literal("(list)")),
                    ("row-count".to_string(), literal("8")),
                    ("mode".to_string(), literal(":loop")),
                ],
                state_fields: Vec::new(),
                has_view: true,
                keymap: None,
            };
            lisp_host::register_kind(kind.clone());
            let rows = r#"(list
                (dict :route 0 :mods (list (list "minvel" 0.21) (list "dotdecay" 0.13)
                  (list "dashdecay" 0.25) (list "every" 4 "rev") "left" (list "slow" 1)))
                (dict :route 1 :mods (list (list "minvel" 0.06) (list "dotdecay" 0.02)
                  (list "dashdecay" 0.58) (list "shift" 2) (list "every" 2 "ghost")))
                (dict :route 3 :mods (list (list "dotdecay" 0.0) (list "shift" 2) "right"
                  (list "every" 4 "swap") (list "slow" (list 1 1 1 2)) "stac"))
                (dict :route 2 :mods (list (list "minvel" 0.22) (list "dotdecay" 0.17) "left"
                  (list "every" 4 "rev") (list "fast" 1)))
                (dict :route 4 :mods (list (list "shift" 0) "left" (list "every" 2 "rev")
                  (list "dotdecay" 0.0) (list "minvel" 0.0) (list "dashdecay" 0.0)
                  (list "slow" 2))))"#;
            state
                .write_current_scene_slot(lisp_host::instance_document_slot(5, "rows"), literal(rows))
                .expect("rows");
            state
                .write_current_scene_slot(
                    lisp_host::instance_document_slot(5, "figures"),
                    literal("(list (list :dot :dash) (list :dot :dash))"),
                )
                .expect("figures");
            let published =
                lisp_host::instance_published_sequencer(&kind, 5, None).expect("generator");
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(); 8],
                vec![EffectDescriptor::builtin_sampler(); 8],
                0,
                0,
            );
            scratch
                .register_published_sequencer(
                    published.id,
                    published.name.clone(),
                    crate::sequencer::Timebase::from_index(published.resolution as u32),
                    published.tick_source.clone(),
                    &published.requires,
                )
                .expect("register");
            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler
                .generator_runtime
                .sync_definitions(&scratch.sequencer_defs(), 0.0);
            let mut scratch_runtime = Some(scratch);
            let snapshot = state.publish_scheduler_snapshot();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            // 24000 samples per quarter: one bar = 96000, 16 ticks per bar.
            let bars = 16u64;
            let chunk = 6_000u64; // one sixteenth per call, like the live driver
            let mut events = 0usize;
            let mut worst = Duration::ZERO;
            let mut chunks: Vec<Duration> = Vec::new();
            let mut dump = String::new();
            let started = Instant::now();
            let mut now = 0u64;
            let mut until = 0u64;
            while now < bars * 96_000 {
                let queue = ScheduledEventQueue::<256>::new();
                let t = Instant::now();
                let result = schedule_playing_lookahead(
                    &mut scheduler,
                    &state,
                    &snapshot,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    snapshot.transport.pattern_epoch,
                    now,
                    now + chunk,
                    48_000,
                    6_000,
                    24_000.0,
                    until,
                    false,
                    false,
                );
                until = result.scheduled_until_sample;
                chunks.push(t.elapsed());
                worst = worst.max(t.elapsed());
                while let Some(event) = queue.pop_owned() {
                    events += 1;
                    dump.push_str(&format!("{event:?}\n"));
                }
                now += chunk;
            }
            let elapsed = started.elapsed();
            let ticks = bars * 16;
            let errors: Vec<String> = state
                .drain_generator_tick_errors()
                .into_iter()
                .map(|notice| notice.error)
                .collect();
            assert!(errors.is_empty(), "{errors:?}");
            if let Ok(path) = std::env::var("JAKI_DUMP") {
                std::fs::write(path, &dump).expect("dump");
            }
            chunks.sort();
            let pct = |q: f64| chunks[((chunks.len() - 1) as f64 * q) as usize];
            eprintln!(
                "chunks p10 {:?} p50 {:?} p90 {:?} p99 {:?}",
                pct(0.1),
                pct(0.5),
                pct(0.9),
                pct(0.99)
            );
            eprintln!(
                "jaki probe: {ticks} ticks in {elapsed:?} = {:?}/tick, worst chunk {worst:?}, {events} events",
                elapsed / ticks as u32
            );
        });
    }

    /// The jammingjaki project's live scene (its exact jaki document,
    /// tests/fixtures/jaki/jammingjaki-scene.json) as instance 1 of a
    /// five-pad rack (group 1, members = tracks 0..5), like the project.
    fn jammingjaki_fixture() -> (Arc<SequencerState>, crate::sequencer::PublishedSequencer) {
        const RACK: u64 = 1;
        const TRACKS: usize = 5;
        let fixture: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/jaki/jammingjaki-scene.json"),
            )
            .expect("fixture"),
        )
        .expect("fixture json");
        let slot = |key: &str| -> crate::process::ProcessLiteral {
            serde_json::from_value(fixture[key].clone()).expect("literal")
        };
        let state = Arc::new(SequencerState::new(
            TRACKS,
            (0..TRACKS).map(|_| default_empty_effect_chain()).collect(),
        ));
        let mut values = Runtime::new();
        let mut literal = |source: &str| {
            let value = values.eval_str(source).expect("literal").expect("a value");
            crate::process::ProcessLiteral::from_value(&value).expect("portable")
        };
        let kind = lisp_host::KindDefinition {
            routes: Vec::new(),
            tags: Vec::new(),
            id: "alez/jaki:jaki".to_string(),
            name: "jaki".to_string(),
            package: Some("alez/jaki".to_string()),
            module: Some("alez.jaki.kind".to_string()),
            sequencer: None,
            generator: Some(crate::sequencer::PublishedSequencer {
                id: 0,
                name: "jaki".to_string(),
                resolution: crate::sequencer::Timebase::Sixteenth as u8,
                // JAKI_TICK replaces the tick, e.g. '(+ 1 2)' for the
                // scheduler's own cost without the jaki evaluator
                tick_source: std::env::var("JAKI_TICK").unwrap_or_else(|_| {
                    "(alez.jaki.doc/tick self.figures self.rows self.row-count self.mode)".to_string()
                }),
                requires: vec!["alez.jaki.doc".to_string()],
                graph: None,
                owner_rack: None,
                trigger_source: None,
                before_steps: false,
            }),
            document: vec![
                ("figures".to_string(), literal("(list (list :dot :dot :dot :dot))")),
                ("rows".to_string(), literal("(list)")),
                ("row-count".to_string(), literal("8")),
                ("mode".to_string(), literal(":loop")),
            ],
            state_fields: Vec::new(),
            has_view: true,
            keymap: None,
        };
        lisp_host::register_kind(kind.clone());
        state
            .write_current_scene_slot(lisp_host::instance_document_slot(1, "rows"), slot("rows"))
            .expect("rows");
        state
            .write_current_scene_slot(
                lisp_host::instance_document_slot(1, "figures"),
                slot("figures"),
            )
            .expect("figures");
        state.set_rack_memberships(vec![crate::graph::RackMembership {
            group_id: RACK,
            members: (0..TRACKS).collect(),
        }]);
        let published = lisp_host::instance_published_sequencer(&kind, 1, Some(RACK))
            .expect("generator");
        (state, published)
    }

    /// Perf probe: the jammingjaki project's live scene (its exact jaki
    /// document, tests/fixtures/jaki/jammingjaki-scene.json) on a five-pad
    /// rack at 120 BPM, scheduled the way the live worker does — one
    /// lookahead call per 512-sample audio block with a 2048-sample horizon.
    /// Prints total scheduler time per second of audio and per-call
    /// percentiles. `JAKI_BARS` sets the length (default 32), `JAKI_DUMP`
    /// writes every scheduled event for before/after output diffs.
    /// cargo nextest run --release -p sequencer --run-ignored only -E 'test(jammingjaki_scheduler_cost_probe)' --no-capture
    #[test]
    #[ignore]
    fn jammingjaki_scheduler_cost_probe() {
        run_with_scheduler_stack(|| {
            const RACK: u64 = 1;
            const TRACKS: usize = 5;
            const BLOCK: u64 = 512;
            const HORIZON: u64 = 2_048;
            let (state, published) = jammingjaki_fixture();
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(); TRACKS],
                vec![EffectDescriptor::builtin_sampler(); TRACKS],
                0,
                0,
            );
            scratch
                .register_published_sequencer(
                    published.id,
                    published.name.clone(),
                    crate::sequencer::Timebase::from_index(published.resolution as u32),
                    published.tick_source.clone(),
                    &published.requires,
                )
                .expect("register");
            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler
                .generator_runtime
                .sync_definitions(&scratch.sequencer_defs(), 0.0);
            scheduler.generator_owner_racks.insert(published.id, RACK);
            let mut scratch_runtime = Some(scratch);
            let snapshot = state.publish_scheduler_snapshot();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let queue = ScheduledEventQueue::<4096>::new();
            // 24000 samples per quarter at 48 kHz = 120 BPM; one bar = 96000.
            let bars: u64 = std::env::var("JAKI_BARS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(32);
            let end = bars * 96_000;
            let mut calls: Vec<Duration> = Vec::new();
            let mut busy = Duration::ZERO;
            let mut events = 0usize;
            let mut dump = String::new();
            let mut rendered = 0u64;
            let mut until = 0u64;
            // JAKI_LISP_PROFILE=1: per-Lisp-function timings of the ticks
            let lisp_profile = std::env::var_os("JAKI_LISP_PROFILE").is_some();
            if lisp_profile {
                scratch_runtime.as_mut().expect("runtime").begin_lisp_profile();
            }
            while rendered < end {
                let t = Instant::now();
                let result = schedule_playing_lookahead(
                    &mut scheduler,
                    &state,
                    &snapshot,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    snapshot.transport.pattern_epoch,
                    rendered,
                    HORIZON,
                    48_000,
                    BLOCK as usize,
                    24_000.0,
                    until,
                    false,
                    false,
                );
                let took = t.elapsed();
                until = result.scheduled_until_sample;
                calls.push(took);
                busy += took;
                while let Some(event) = queue.pop_owned() {
                    events += 1;
                    dump.push_str(&format!("{event:?}\n"));
                }
                rendered += BLOCK;
            }
            if lisp_profile {
                let timings = scratch_runtime.as_mut().expect("runtime").finish_lisp_profile();
                for t in timings.iter().take(45) {
                    eprintln!(
                        "{:>9.3}ms self {:>9.3}ms incl {:>9} calls  {}",
                        t.self_time.as_secs_f64() * 1e3,
                        t.inclusive_time.as_secs_f64() * 1e3,
                        t.calls,
                        t.function
                    );
                }
            }
            let errors: Vec<String> = state
                .drain_generator_tick_errors()
                .into_iter()
                .map(|notice| notice.error)
                .collect();
            assert!(errors.is_empty(), "{errors:?}");
            if let Ok(path) = std::env::var("JAKI_DUMP") {
                std::fs::write(path, &dump).expect("dump");
            }
            let audio_secs = end as f64 / 48_000.0;
            let ticks = bars * 16;
            calls.sort();
            let pct = |q: f64| calls[((calls.len() - 1) as f64 * q) as usize];
            eprintln!(
                "calls p50 {:?} p90 {:?} p99 {:?} max {:?}",
                pct(0.5),
                pct(0.9),
                pct(0.99),
                pct(1.0)
            );
            eprintln!(
                "jammingjaki: {bars} bars ({audio_secs:.1}s audio), {} calls, {events} events, \
                 busy {busy:?} = {:.3} ms per audio second, {:?} per 16th tick",
                calls.len(),
                busy.as_secs_f64() * 1_000.0 / audio_secs,
                busy / ticks as u32,
            );
            // after the numbers, so an ablation (a stubbed stage) still reports
            assert!(events > 0 || std::env::var_os("JAKI_TICK").is_some(), "the scene must sound");
        });
    }

    /// Perf probe: [`jammingjaki_fixture`] through the production
    /// `SchedulerDriver` (its own scheduler runtime, built the way the live
    /// worker builds it), polled like `spawn_scheduler_thread`: every ~1 ms
    /// against a render cursor that moves one 512-sample block at a time,
    /// horizon = cursor + 4 blocks. Prints scheduler-thread busy time per
    /// audio second. `JAKI_BARS` sets the length (default 32), `JAKI_DUMP`
    /// writes every scheduled event.
    /// cargo nextest run --release -p sequencer --run-ignored only -E 'test(jammingjaki_driver_cost_probe)' --no-capture
    #[test]
    #[ignore]
    fn jammingjaki_driver_cost_probe() {
        run_with_scheduler_stack(|| {
            const BLOCK: u64 = 512;
            // 512 samples at 48 kHz = 10.7 ms; the worker sleeps 1 ms a poll
            const POLLS_PER_BLOCK: usize = 10;
            let (state, published) = jammingjaki_fixture();
            state.publish_sequencer(published);
            state.transport.playing.store(true, Ordering::Relaxed);
            state.publish_scheduler_snapshot();
            let queue = Arc::new(ScheduledEventQueue::<4096>::new());
            let mut driver =
                super::worker::SchedulerDriver::new(Arc::clone(&state), 48_000, BLOCK as usize, queue.clone());
            // The first advance builds the scheduler runtime; keep it out of
            // the steady-state numbers.
            let t = Instant::now();
            driver.advance(0, 4 * BLOCK, super::worker::SchedulerInput::Offline);
            let build = t.elapsed();
            let bars: u64 = std::env::var("JAKI_BARS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(32);
            let end = bars * 96_000; // 120 BPM at 48 kHz
            let mut blocks: Vec<Duration> = Vec::new();
            let mut busy = Duration::ZERO;
            let mut events = 0usize;
            let mut dump = String::new();
            let mut rendered = 0u64;
            while rendered < end {
                let mut block = Duration::ZERO;
                for _ in 0..POLLS_PER_BLOCK {
                    let t = Instant::now();
                    let advanced =
                        driver.advance(rendered, rendered + 4 * BLOCK, super::worker::SchedulerInput::Offline);
                    block += t.elapsed();
                    assert_eq!(advanced.queue_rejections, 0);
                }
                busy += block;
                blocks.push(block);
                while let Some(event) = queue.pop_owned() {
                    events += 1;
                    dump.push_str(&format!("{event:?}\n"));
                }
                rendered += BLOCK;
            }
            let errors = driver.take_runtime_errors();
            assert!(errors.is_empty(), "{errors:?}");
            let ticks: Vec<String> =
                state.drain_generator_tick_errors().into_iter().map(|n| n.error).collect();
            assert!(ticks.is_empty(), "{ticks:?}");
            if let Ok(path) = std::env::var("JAKI_DUMP") {
                std::fs::write(path, &dump).expect("dump");
            }
            let audio_secs = end as f64 / 48_000.0;
            blocks.sort();
            let pct = |q: f64| blocks[((blocks.len() - 1) as f64 * q) as usize];
            eprintln!(
                "per block p50 {:?} p90 {:?} p99 {:?} max {:?} (runtime build {build:?})",
                pct(0.5),
                pct(0.9),
                pct(0.99),
                pct(1.0)
            );
            eprintln!(
                "jammingjaki driver: {bars} bars ({audio_secs:.1}s audio), {} polls, {events} events, \
                 busy {busy:?} = {:.3} ms per audio second, {:?} per 16th tick",
                blocks.len() * POLLS_PER_BLOCK,
                busy.as_secs_f64() * 1_000.0 / audio_secs,
                busy / (bars * 16) as u32,
            );
            // after the numbers, so an ablation (a stubbed stage) still reports
            assert!(events > 0 || std::env::var_os("JAKI_TICK").is_some(), "the scene must sound");
        });
    }

    #[test]
    fn a_rack_owned_jaki_instance_routes_through_rack_members() {
        // Member 0 is track 3; the rack has no member 1, so row 1 is silent.
        let triggers = jaki_instance_triggers(Some((77, vec![3])));
        assert!(!triggers.is_empty());
        assert!(triggers.iter().all(|(track, _)| *track == 3), "{triggers:?}");
        assert_eq!(triggers.len(), 8, "{triggers:?}");
    }

    /// docs/jaki-mixer-control-routes-spec.md §2: control holds emitted from
    /// a generator tick ride the production lookahead into the mixer-control
    /// mailbox with absolute engage/release sample times.
    #[test]
    fn sequenced_mixer_controls_reach_the_mailbox_with_sample_times() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(
                    r#"(__register-sequencer "mute-gate"
                         :resolution :4
                         :tick (lambda ()
                           (do
                             (seq-emit-control :op "mute" :track 0 :at 0 :dur 0.25)
                             (seq-emit-control :op "solo" :group "Drums" :at 0.125 :dur 0.5))))"#,
                )
                .expect("register control generator");

            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler
                .generator_runtime
                .sync_definitions(&scratch.sequencer_defs(), 0.0);
            let mut scratch_runtime = Some(scratch);

            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<32>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                24_000,
                48_000,
                6_000,
                24_000.0,
                0,
                false,
                false,
            );

            // One :4 boundary (the downbeat, sample 0) fires inside the
            // horizon; both holds land in the mailbox stamped from it.
            let due = state.scheduled_mixer_controls().drain_due(u64::MAX);
            assert_eq!(due.len(), 2, "{due:?}");
            assert_eq!(due[0].op, crate::mixer_control::MixerControlOp::Mute);
            assert_eq!(
                due[0].target,
                crate::mixer_control::MixerControlTarget::Track(0)
            );
            assert_eq!(due[0].engage_sample, 0);
            assert_eq!(due[0].release_sample, 6_000);
            assert_eq!(due[1].op, crate::mixer_control::MixerControlOp::Solo);
            assert_eq!(
                due[1].target,
                crate::mixer_control::MixerControlTarget::Group("Drums".to_string())
            );
            assert_eq!(due[1].engage_sample, 3_000);
            assert_eq!(due[1].release_sample, 15_000);
        });
    }

    /// docs/audio-slice-events-spec.md §3: slices emitted from a generator
    /// tick are resolved against their clip and reach the event queue
    /// stamped with the exact sample they start on. One the track cannot
    /// play is dropped and reported once; its generator runs on.
    #[test]
    fn sequenced_slices_reach_the_queue_resolved_and_sample_stamped() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(2, vec![default_empty_effect_chain(), default_empty_effect_chain()]));
            // Track 1 is an audio track holding clip 5: a section of its
            // source from frame 10 000 to 58 000, 6 dB down, a fifth up.
            let slots = state.audio_player_slots();
            slots.set_track_slots([(1, 0)]);
            slots.board.add_pending(1, 5, "samples/stem.wav", "Verse", None);
            slots.board.edit(5, |clip| {
                clip.start_frame = 10_000;
                clip.loop_start = 10_000;
                clip.loop_end = 58_000;
                clip.gain_db = -6.0;
                clip.transpose = 7.0;
            });
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(); 2],
                vec![EffectDescriptor::builtin_sampler(); 2],
                0,
                0,
            );
            scratch
                .eval(
                    r#"(__register-sequencer "chops"
                         :resolution :4
                         :tick (lambda ()
                           (do
                             (seq-emit-slice :track 1 :clip 5 :at 0 :offset 2400 :len 14400 :fade 0)
                             (seq-emit-slice :track 1 :clip 5 :at 0.3 :dur 0.125 :gain 0.5))))
                       (__register-sequencer "lost"
                         :resolution :4
                         :tick (lambda () (seq-emit-slice :track 0 :clip 5)))
                       (__register-sequencer "stale"
                         :resolution :4
                         :tick (lambda ()
                           (do (seq-emit-slice :track 1 :clip 99)
                               (seq-emit-slice :track 1 :clip 5 :at 0.5 :fade 0))))"#,
                )
                .expect("register slice generators");

            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler
                .generator_runtime
                .sync_definitions(&scratch.sequencer_defs(), 0.0);
            let mut scratch_runtime = Some(scratch);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<32>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            // 120 bpm at 48 kHz: a beat is 24 000 samples; the horizon holds
            // the downbeat's tick only.
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                24_000,
                48_000,
                6_000,
                24_000.0,
                0,
                false,
                false,
            );

            let mut slices = Vec::new();
            while let Some(event) = queue.pop_owned() {
                if let ScheduledEventKind::AudioSlice { track, slice } = event.kind {
                    assert_eq!(event.sample_time, slice.sample_time);
                    slices.push((track, slice));
                }
            }
            // "stale" still plays the slice it could: only the bad one drops.
            assert_eq!(slices.len(), 3, "{slices:?}");
            assert_eq!(slices[2].1.sample_time, 12_000);
            let (track, first) = slices[0];
            assert_eq!(track, 1);
            assert_eq!(first.sample_time, 0);
            assert_eq!(first.clip, 5);
            // From the clip's start, bounded by its end.
            assert_eq!((first.start_frame, first.frames, first.limit_frame), (12_400.0, 14_400.0, 58_000.0));
            assert_eq!(first.max_host_frames, 0);
            assert!((first.rate - 2f32.powf(7.0 / 12.0)).abs() < 1e-6, "{}", first.rate);
            assert!((first.gain - 10f32.powf(-0.3)).abs() < 1e-6, "{}", first.gain);
            assert_eq!((first.fade_in_seconds, first.fade_out_seconds), (0.0, 0.0));
            let (_, second) = slices[1];
            // 0.3 beats in, to the sample; capped at an eighth of a beat.
            assert_eq!(second.sample_time, 7_200);
            assert_eq!((second.start_frame, second.frames, second.max_host_frames), (10_000.0, 0.0, 3_000));
            assert!((second.gain - 0.5 * 10f32.powf(-0.3)).abs() < 1e-6);

            let mut errors: Vec<(String, String)> = state
                .drain_generator_tick_errors()
                .into_iter()
                .map(|notice| (notice.name, notice.error))
                .collect();
            errors.sort();
            assert_eq!(
                errors,
                vec![
                    ("lost".to_string(), "seq-emit-slice: track 0 is not an audio track".to_string()),
                    ("stale".to_string(), "seq-emit-slice: track 1 has no clip 99".to_string()),
                ]
            );
            assert!(scheduler.parked_generators.is_empty(), "a bad slice does not stop its generator");
            assert_eq!(scheduler.slice_errors_reported.len(), 2);
        });
    }

    /// docs/voice-pool-spec.md §2: a slice emitted into a combo plays on a
    /// pool voice claimed for its chop, reading the clip from the track
    /// that owns it. Chops of one combo get a voice each, more of a chop
    /// plays on the voice it has, and with the pool full the oldest
    /// one-shot is cut for the next chop.
    #[test]
    fn slices_emitted_into_a_combo_claim_pool_voices() {
        use crate::audio_track::voice_pool::{ComboConfig, PoolVoiceConfig, StealPolicy};
        run_with_scheduler_stack(|| {
            let effects = || (0..4).map(|_| default_empty_effect_chain()).collect::<Vec<_>>();
            let state = Arc::new(SequencerState::new(4, effects()));
            // Track 1 holds the clips (slot 0); tracks 2 and 3 are the pool.
            let slots = state.audio_player_slots();
            slots.set_track_slots([(1, 0), (2, 1), (3, 2)]);
            slots.board.add_pending(1, 5, "samples/stem.wav", "Verse", None);
            slots.board.edit(5, |clip| clip.loop_end = 48_000);
            slots.pool.configure(
                &[PoolVoiceConfig { track: 2, track_id: 20 }, PoolVoiceConfig { track: 3, track_id: 30 }],
                &[ComboConfig { id: 1, name: "verse".to_string(), bus: 4, value: None }],
                StealPolicy::Oldest,
            );
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(); 4],
                vec![EffectDescriptor::builtin_sampler(); 4],
                0,
                0,
            );
            scratch
                .eval(
                    r#"(__register-sequencer "combo"
                         :resolution :4
                         :tick (lambda ()
                           (do
                             (seq-emit-slice :track 1 :clip 5 :combo "verse" :voice :drums :len 4800)
                             (seq-emit-slice :track 1 :clip 5 :combo 1 :voice :vocals :at 0.1)
                             (seq-emit-slice :track 1 :clip 5 :combo 1 :voice "drums" :at 0.2 :len 4800)
                             (seq-emit-slice :track 1 :clip 5 :combo 1 :voice 3 :at 0.3)
                             (seq-emit-slice :track 1 :clip 5 :at 0.4))))
                       (__register-sequencer "nowhere"
                         :resolution :4
                         :tick (lambda () (seq-emit-slice :track 1 :clip 5 :combo "bridge")))"#,
                )
                .expect("register combo generators");

            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler.generator_runtime.sync_definitions(&scratch.sequencer_defs(), 0.0);
            let mut scratch_runtime = Some(scratch);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<32>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                24_000,
                48_000,
                6_000,
                24_000.0,
                0,
                false,
                false,
            );

            let mut slices = Vec::new();
            while let Some(event) = queue.pop_owned() {
                if let ScheduledEventKind::AudioSlice { track, slice } = event.kind {
                    slices.push((track, slice.sample_time, slice.source_slot, slice.cut));
                }
            }
            assert_eq!(
                slices,
                vec![
                    // Drums take the first voice; the clip is read from its
                    // owner's slot (slot 0, named as 1).
                    (2, 0, 1, false),
                    // Vocals: a chop of its own, the second voice.
                    (3, 2_400, 1, false),
                    // More drums: the voice the chop already has.
                    (2, 4_800, 1, false),
                    // A third chop with both voices sounding: the oldest
                    // (drums) is cut for it.
                    (2, 7_200, 1, true),
                    // No :combo: on its own track, from its own slot.
                    (1, 9_600, 0, false),
                ]
            );
            // The claims ran ahead of the audio: the drums keep their
            // voice's strip until the slice that cuts them starts.
            let pool = slots.pool.snapshot(0, |track| slots.slice_activity(track));
            assert_eq!(pool.voice_of(1, "drums").map(|voice| voice.track), Some(2));
            assert_eq!(pool.voice_of(1, "vocals").map(|voice| voice.track), Some(3));
            let pool = slots.pool.snapshot(7_200, |track| slots.slice_activity(track));
            assert_eq!(pool.voice_of(1, "3").map(|voice| voice.track), Some(2));
            assert_eq!(pool.voice_of(1, "drums"), None);
            assert_eq!(pool.stolen, 1);

            let errors: Vec<(String, String)> = state
                .drain_generator_tick_errors()
                .into_iter()
                .map(|notice| (notice.name, notice.error))
                .collect();
            assert_eq!(
                errors,
                vec![(
                    "nowhere".to_string(),
                    "seq-emit-slice: there is no combo \"bridge\" (combo-ensure)".to_string()
                )]
            );
        });
    }

    #[test]
    fn zero_span_slice_does_not_steal_a_pool_voice() {
        use crate::audio_track::voice_pool::{ComboConfig, PoolVoiceConfig, StealPolicy};
        run_with_scheduler_stack(|| {
            let effects = || (0..3).map(|_| default_empty_effect_chain()).collect::<Vec<_>>();
            let state = Arc::new(SequencerState::new(3, effects()));
            let slots = state.audio_player_slots();
            slots.set_track_slots([(1, 0), (2, 1)]);
            slots.board.add_pending(1, 5, "samples/stem.wav", "Verse", None);
            slots.board.edit(5, |clip| clip.loop_end = 48_000);
            slots.board.replace_source_infos(std::collections::HashMap::from([(
                "samples/stem.wav".to_string(),
                (48_000, 48_000),
            )]));
            slots.pool.configure(
                &[PoolVoiceConfig { track: 2, track_id: 20 }],
                &[ComboConfig { id: 1, name: "verse".to_string(), bus: 4, value: None }],
                StealPolicy::Oldest,
            );
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(); 3],
                vec![EffectDescriptor::builtin_sampler(); 3],
                0,
                0,
            );
            scratch
                .eval(
                    r#"(__register-sequencer "combo"
                         :resolution :4
                         :tick (lambda ()
                           (do
                             (seq-emit-slice :track 1 :clip 5 :combo "verse" :voice :drums :len 24000)
                             (seq-emit-slice :track 1 :clip 5 :combo "verse" :voice :silent :at 0.1 :offset 48000))))"#,
                )
                .expect("register combo generator");

            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler.generator_runtime.sync_definitions(&scratch.sequencer_defs(), 0.0);
            let mut scratch_runtime = Some(scratch);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<32>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                24_000,
                48_000,
                6_000,
                24_000.0,
                0,
                false,
                false,
            );

            let pool = slots.pool.snapshot(0, |track| slots.slice_activity(track));
            assert_eq!(pool.stolen, 0, "an inaudible zero-span slice must not steal a busy voice");
            assert_eq!(pool.voice_of(1, "drums").map(|voice| voice.track), Some(2));
        });
    }

    /// docs/jaki-plock-spec.md §3 fixture: track 0 is a sampler (speed
    /// p-locked to 0.5 on every step) through a Filter in fx slot 1 (mode
    /// p-locked to 1). A `:4` generator emits, each beat, one hit carrying
    /// `params` and a plain hit a sixteenth later. Returns every trigger as
    /// (sample, speed, filter mode, pan, rack macro 1).
    fn named_param_generator_hits(params: &str) -> Vec<(u64, f32, f32, f32, Option<f32>)> {
        named_param_generator_hits_on(params, None)
    }

    /// [`named_param_generator_hits`] with the generator optionally owned by
    /// a rack whose only member is track 1: the sampler + Filter setup then
    /// lives on track 1, and track 0 (what `:track 0` would mean unmapped)
    /// has neither.
    fn named_param_generator_hits_on(
        params: &str,
        rack_member: Option<usize>,
    ) -> Vec<(u64, f32, f32, f32, Option<f32>)> {
        let params = params.to_string();
        run_with_scheduler_stack(move || {
            let state = Arc::new(SequencerState::new(
                2,
                (0..2).map(|_| default_empty_effect_chain()).collect(),
            ));
            let dest = rack_member.unwrap_or(0);
            state.pattern.track_params[dest].set_num_steps(16);
            let sampler_desc = EffectDescriptor::builtin_sampler();
            let filter_desc = EffectDescriptor::builtin_filter();
            let speed_idx = sampler_desc
                .params
                .iter()
                .position(|param| param.name == "speed")
                .expect("sampler speed param");
            let mode_idx = filter_desc
                .params
                .iter()
                .position(|param| param.name == "mode")
                .expect("filter mode param");
            state.pattern.instrument_slots[dest].apply_descriptor(&sampler_desc, 12);
            state.pattern.effect_chains[dest][0].apply_descriptor(&filter_desc, 42);
            for step in 0..16 {
                state.pattern.instrument_slots[dest].set_plock(step, speed_idx, 0.5);
                state.pattern.effect_chains[dest][0].set_plock(step, mode_idx, 1.0);
            }
            let mut effect_descriptors = vec![EffectDescriptor::default_full_chain(); 2];
            effect_descriptors[dest][0] = filter_desc;
            let instrument_descriptors = vec![sampler_desc; 2];
            state.set_scratch_runtime_descriptors(
                effect_descriptors.clone(),
                instrument_descriptors.clone(),
            );
            if let Some(member) = rack_member {
                state.set_rack_memberships(vec![crate::graph::RackMembership {
                    group_id: 77,
                    members: vec![member],
                }]);
            }
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                effect_descriptors,
                instrument_descriptors,
                0,
                0,
            );
            scratch
                .eval(&format!(
                    r#"(__register-sequencer "plocker"
                         :resolution :4
                         :tick (lambda ()
                           (do
                             (seq-emit :track 0 :at :now :params (list {params}))
                             (seq-emit :track 0 :at 0.25))))"#
                ))
                .expect("register plock generator");

            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let defs = scratch.sequencer_defs();
            scheduler.generator_runtime.sync_definitions(&defs, 0.0);
            if rack_member.is_some() {
                scheduler.generator_owner_racks.insert(defs[0].id, 77);
            }
            let mut scratch_runtime = Some(scratch);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<64>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                48_000,
                48_000,
                6_000,
                24_000.0,
                0,
                false,
                false,
            );
            let errors: Vec<_> = state
                .drain_generator_tick_errors()
                .into_iter()
                .map(|notice| notice.error)
                .collect();
            assert!(errors.is_empty(), "{errors:?}");

            let mut hits = Vec::new();
            while let Some(event) = queue.pop_owned() {
                if let ScheduledEventKind::NetworkTrigger {
                    track,
                    resolved,
                    effect_params,
                    sampler_params,
                    rack_macro_values,
                    ..
                } = event.kind
                {
                    assert_eq!(track, dest);
                    let mode = effect_params
                        .iter()
                        .find(|param| {
                            param.logical_id == 42
                                && param.idx == crate::effects::filter::FILTER_PARAM_MODE as u64
                        })
                        .map(|param| param.value)
                        .expect("filter mode is stamped on every hit");
                    hits.push((
                        event.sample_time,
                        sampler_params.playback_speed,
                        mode,
                        resolved.pan,
                        rack_macro_values[0],
                    ));
                }
            }
            hits.sort_by(|a, b| a.0.cmp(&b.0));
            hits
        })
    }

    #[test]
    fn generator_named_params_beat_the_step_plock_for_that_hit_only() {
        let hits = named_param_generator_hits(
            r#""instrument:speed" 2 "fx1:filter:mode" 7 "step-param:pan" -0.5"#,
        );
        assert!(hits.len() >= 2, "{hits:?}");
        for (sample, speed, mode, pan, _) in &hits {
            if sample % 24_000 == 0 {
                // The hit carrying :params: named values win over the step's
                // stored p-locks; mode 7 clamps to the Filter's 0..3.
                assert!((speed - 2.0).abs() < 1e-6, "{hits:?}");
                assert!((mode - 3.0).abs() < 1e-6, "{hits:?}");
                assert!((pan + 0.5).abs() < 1e-6, "{hits:?}");
            } else {
                // The next hit plays the step's own p-locks: nothing leaks.
                assert_eq!(sample % 24_000, 6_000, "{hits:?}");
                assert!((speed - 0.5).abs() < 1e-6, "{hits:?}");
                assert!((mode - 1.0).abs() < 1e-6, "{hits:?}");
                assert_eq!(*pan, 0.0, "{hits:?}");
            }
        }
        assert!(hits.iter().any(|hit| hit.0 % 24_000 == 0), "{hits:?}");
        assert!(hits.iter().any(|hit| hit.0 % 24_000 != 0), "{hits:?}");
    }

    #[test]
    fn generator_named_params_unknown_on_destination_drop_only_that_param() {
        // No `nosuch` instrument param, slot 2 is not a Filter, and a plain
        // sampler track has no rack macros: each drops silently, the note
        // still plays, and the slot-free spelling finds the Filter in slot 1.
        let hits = named_param_generator_hits(
            r#""instrument:nosuch" 1 "fx2:filter:mode" 2 "rack-macro:macro_1" 0.5
               "effect-param:Filter:mode" 2 "send:A" 0.3"#,
        );
        let named: Vec<_> = hits.iter().filter(|hit| hit.0 % 24_000 == 0).collect();
        assert!(!named.is_empty(), "{hits:?}");
        for (_, speed, mode, _, macro_1) in named {
            assert!((speed - 0.5).abs() < 1e-6, "{hits:?}");
            assert!((mode - 2.0).abs() < 1e-6, "{hits:?}");
            assert_eq!(*macro_1, None, "{hits:?}");
        }
    }

    #[test]
    fn rack_owned_generator_named_params_resolve_against_the_member_track() {
        // `:track 0` is rack member 0 = track 1, the only track with the
        // Filter; named params resolve there, after the member mapping.
        let hits = named_param_generator_hits_on(
            r#""instrument:speed" 2 "fx1:filter:mode" 3"#,
            Some(1),
        );
        let named: Vec<_> = hits.iter().filter(|hit| hit.0 % 24_000 == 0).collect();
        assert!(!named.is_empty(), "{hits:?}");
        for (_, speed, mode, _, _) in named {
            assert!((speed - 2.0).abs() < 1e-6, "{hits:?}");
            assert!((mode - 3.0).abs() < 1e-6, "{hits:?}");
        }
    }

    /// A `:before-steps` generator holds `instrument:speed 2` on track 0 for
    /// the first sixteenth of every beat (`seq-emit :lock`); track 0 steps on
    /// every eighth with speed p-locked to 0.5, and a plain generator hits
    /// track 0 at +0.1 and +0.6 beats. Returns (sample, speed, is_step).
    fn lock_hold_hits(before_steps: bool) -> Vec<(u64, f32, bool)> {
        let (hits, errors) = lock_hold_hits_and_errors(before_steps);
        assert!(errors.is_empty(), "{errors:?}");
        hits
    }

    fn lock_hold_hits_and_errors(before_steps: bool) -> (Vec<(u64, f32, bool)>, Vec<String>) {
        lock_hold_run(
            before_steps,
            r#"(seq-emit :track 0 :at :now :dur 0.25 :lock true
                         :params (list "instrument:speed" 2))"#,
        )
    }

    /// [`lock_hold_hits_and_errors`] with `locker_tick` as the locker's tick
    /// body. The errors include the scheduler VM's status message, where a
    /// native's error lands.
    fn lock_hold_run(
        before_steps: bool,
        locker_tick: &'static str,
    ) -> (Vec<(u64, f32, bool)>, Vec<String>) {
        run_with_scheduler_stack(move || {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(16);
            let sampler_desc = EffectDescriptor::builtin_sampler();
            let speed_idx = sampler_desc
                .params
                .iter()
                .position(|param| param.name == "speed")
                .expect("sampler speed param");
            state.pattern.instrument_slots[0].apply_descriptor(&sampler_desc, 12);
            for step in (0..16).step_by(2) {
                state.pattern.patterns[0].set_step_active(step, true);
                state.pattern.instrument_slots[0].set_plock(step, speed_idx, 0.5);
            }
            let effect_descriptors = vec![EffectDescriptor::default_full_chain()];
            let instrument_descriptors = vec![sampler_desc];
            state.set_scratch_runtime_descriptors(
                effect_descriptors.clone(),
                instrument_descriptors.clone(),
            );
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                effect_descriptors,
                instrument_descriptors,
                0,
                0,
            );
            scratch
                .eval(&format!(
                    r#"(__register-sequencer "locker"
                         :resolution :4
                         :before-steps {before_steps}
                         :tick (lambda () {locker_tick}))"#
                ))
                .expect("register locker");
            scratch
                .eval(
                    r#"(__register-sequencer "player"
                         :resolution :4
                         :tick (lambda ()
                           (do
                             (seq-emit :track 0 :at 0.1)
                             (seq-emit :track 0 :at 0.6))))"#,
                )
                .expect("register player");

            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let defs = scratch.sequencer_defs();
            scheduler.generator_runtime.sync_definitions(&defs, 0.0);
            if before_steps {
                let locker = defs.iter().find(|def| def.name == "locker").expect("locker");
                scheduler.generator_before_steps.insert(locker.id);
            }
            let mut scratch_runtime = Some(scratch);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<64>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                48_000,
                48_000,
                6_000,
                24_000.0,
                0,
                false,
                false,
            );
            let errors: Vec<_> = state
                .drain_generator_tick_errors()
                .into_iter()
                .map(|notice| notice.error)
                .chain(scratch_runtime.as_mut().and_then(|runtime| runtime.take_status_message()))
                .collect();

            let mut hits = Vec::new();
            while let Some(event) = queue.pop_owned() {
                match event.kind {
                    ScheduledEventKind::ResolvedTrigger { sampler_params, .. } => {
                        hits.push((event.sample_time, sampler_params.playback_speed, true))
                    }
                    ScheduledEventKind::NetworkTrigger { sampler_params, .. } => {
                        hits.push((event.sample_time, sampler_params.playback_speed, false))
                    }
                    _ => {}
                }
            }
            hits.sort_by(|a, b| a.0.cmp(&b.0));
            (hits, errors)
        })
    }

    #[test]
    fn lock_hold_appends_params_to_other_sources_hits_inside_its_window() {
        let hits = lock_hold_hits(true);
        // Steps at every eighth (12_000 samples) plus two generator hits a
        // beat, over two beats; the lock emits no hit of its own.
        assert_eq!(hits.iter().filter(|hit| hit.2).count(), 4, "{hits:?}");
        assert_eq!(hits.iter().filter(|hit| !hit.2).count(), 4, "{hits:?}");
        for (sample, speed, _) in &hits {
            // The window is the first sixteenth (6_000 samples) of each beat:
            // the on-beat step and the +0.1 hit; the off-beat step and the
            // +0.6 hit keep the step's own lock / the base value.
            if sample % 24_000 < 6_000 {
                assert!((speed - 2.0).abs() < 1e-6, "{hits:?}");
            } else {
                assert!((speed - 2.0).abs() > 1e-6, "{hits:?}");
            }
        }
    }

    #[test]
    fn lock_hold_skips_the_locking_generators_own_hits() {
        let (hits, errors) = lock_hold_run(
            true,
            r#"(do
                 (seq-emit :track 0 :at :now :dur 0.25 :lock true
                           :params (list "instrument:speed" 2))
                 (seq-emit :track 0 :at 0.05))"#,
        );
        assert!(errors.is_empty(), "{errors:?}");
        // The locker's own +0.05 hit (1_200 samples into the beat) sits in
        // its window but keeps the base speed; the player's +0.1 hit locks.
        let own: Vec<_> = hits.iter().filter(|hit| hit.0 % 24_000 == 1_200).collect();
        assert_eq!(own.len(), 2, "{hits:?}");
        assert!(own.iter().all(|hit| (hit.1 - 2.0).abs() > 1e-6), "{hits:?}");
        assert!(
            hits.iter()
                .filter(|hit| hit.0 % 24_000 == 2_400)
                .all(|hit| (hit.1 - 2.0).abs() < 1e-6),
            "{hits:?}"
        );
    }

    #[test]
    fn lock_zero_is_false_and_lock_needs_an_explicit_dur() {
        // eseqlisp's 0 is false: `:lock 0` plays a hit with its own params.
        let (hits, errors) = lock_hold_run(
            true,
            r#"(seq-emit :track 0 :at :now :lock 0 :params (list "instrument:speed" 2))"#,
        );
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(hits.iter().filter(|hit| !hit.2).count(), 6, "{hits:?}");
        // No :dur: a hit's one-beat default is not a lock window, so the
        // seq-emit fails and nothing locks.
        let (hits, errors) = lock_hold_run(
            true,
            r#"(seq-emit :track 0 :at :now :lock true :params (list "instrument:speed" 2))"#,
        );
        assert!(errors.iter().any(|error| error.contains(":dur")), "{errors:?}");
        assert!(hits.iter().all(|hit| (hit.1 - 2.0).abs() > 1e-6), "{hits:?}");
    }

    #[test]
    fn lock_hold_from_an_after_steps_generator_is_a_tick_error() {
        // Ticking after the step stage, its hold would cover this chunk's
        // steps only past the chunk edge, so it is refused and nothing locks.
        let (hits, errors) = lock_hold_hits_and_errors(false);
        assert!(errors.iter().any(|error| error.contains(":before-steps")), "{errors:?}");
        assert!(hits.iter().all(|hit| (hit.1 - 2.0).abs() > 1e-6), "{hits:?}");
    }

    /// The step hits of a run where a self-firing graph emits a quarter-note
    /// `:lock true` speed hold over a track stepping every eighth, as
    /// `(sample, speed)`, plus the samples the graph's lock stamps landed on.
    fn graph_lock_hold_step_hits(before_steps: bool) -> (Vec<(u64, f32)>, Vec<u64>) {
        run_with_scheduler_stack(move || {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(16);
            let sampler_desc = EffectDescriptor::builtin_sampler();
            let speed_idx = sampler_desc
                .params
                .iter()
                .position(|param| param.name == "speed")
                .expect("sampler speed param");
            state.pattern.instrument_slots[0].apply_descriptor(&sampler_desc, 12);
            for step in (0..16).step_by(2) {
                state.pattern.patterns[0].set_step_active(step, true);
                state.pattern.instrument_slots[0].set_plock(step, speed_idx, 0.5);
            }
            let effect_descriptors = vec![EffectDescriptor::default_full_chain()];
            let instrument_descriptors = vec![sampler_desc];
            state.set_scratch_runtime_descriptors(
                effect_descriptors.clone(),
                instrument_descriptors.clone(),
            );
            let scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                effect_descriptors,
                instrument_descriptors,
                0,
                0,
            );
            publish_test_graph_sequencer(
                Arc::clone(&state),
                &format!(
                    r#"(def-sequencer "locker"
                         :shape (line 1)
                         :energy-decay 1.0
                         :reset-every (bars 4)
                         :seed-on-reset 1
                         :before-steps {before_steps}
                         (def-node n
                           :resolution :4
                           :delay 1
                           :route 0
                           :seed-from ()
                           :params ((threshold :float 0 4 :default 0.5))
                           :update (if (>= (energy) (param :threshold))
                             (emit :lock true :dur 0.25
                                   :params (list "instrument:speed" 2))
                             nil))
                         (edges :from n :to n :topology (all-to-all)
                           :params ((weight :float 0 1 :default 1.0))))"#
                ),
            );
            let manifests: Vec<_> = state
                .published_sequencers()
                .into_iter()
                .filter_map(|seq| seq.graph)
                .collect();
            assert_eq!(manifests.len(), 1);
            assert_eq!(manifests[0].before_steps, before_steps);
            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler.graph_manifests = manifests.clone();
            scheduler.graph_runtimes = manifests.iter().map(|m| m.materialize()).collect();
            let mut scratch_runtime = Some(scratch);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<256>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                96_000,
                48_000,
                // Chunks that do not end on the beat, so the lock's boundary
                // and the step on it fall inside one chunk.
                10_000,
                24_000.0,
                0,
                false,
                false,
            );
            let mut steps = Vec::new();
            let mut stamps = Vec::new();
            while let Some(event) = queue.pop_owned() {
                match event.kind {
                    ScheduledEventKind::ResolvedTrigger { sampler_params, .. } => {
                        steps.push((event.sample_time, sampler_params.playback_speed))
                    }
                    ScheduledEventKind::InstrumentParams { .. } => stamps.push(event.sample_time),
                    _ => {}
                }
            }
            steps.sort_by(|a, b| a.0.cmp(&b.0));
            stamps.sort();
            stamps.dedup();
            (steps, stamps)
        })
    }

    #[test]
    fn a_before_steps_graph_lock_covers_the_steps_on_its_boundary() {
        let (steps, stamps) = graph_lock_hold_step_hits(true);
        assert!(!stamps.is_empty(), "the graph must emit its locks");
        let on_boundary: Vec<_> =
            steps.iter().filter(|(sample, _)| stamps.contains(sample)).collect();
        assert!(!on_boundary.is_empty(), "steps {steps:?} stamps {stamps:?}");
        // The step on the lock's own boundary takes the held speed; the
        // off-beat steps, outside the sixteenth window, keep their p-lock.
        assert!(on_boundary.iter().all(|(_, speed)| (speed - 2.0).abs() < 1e-6), "{steps:?}");
        assert!(
            steps
                .iter()
                .filter(|(sample, _)| sample % 24_000 == 12_000)
                .all(|(_, speed)| (speed - 2.0).abs() > 1e-6),
            "{steps:?}"
        );

        // Without :before-steps the graph runs after the step stage, so a
        // step sharing a chunk with the lock's boundary is already enqueued
        // with its own p-lock.
        let (steps, stamps) = graph_lock_hold_step_hits(false);
        assert!(!stamps.is_empty());
        assert!(steps.iter().all(|(_, speed)| (speed - 2.0).abs() > 1e-6), "{steps:?}");
    }

    #[test]
    fn graph_seed_from_listens_to_other_graph_and_emits_trigless_locks_with_aux() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            let sampler_desc = EffectDescriptor::builtin_sampler();
            state.pattern.instrument_slots[0].apply_descriptor(&sampler_desc, 12);
            let effect_descriptors = vec![EffectDescriptor::default_full_chain()];
            let instrument_descriptors = vec![sampler_desc];
            state.set_scratch_runtime_descriptors(
                effect_descriptors.clone(),
                instrument_descriptors.clone(),
            );
            let scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                effect_descriptors,
                instrument_descriptors,
                0,
                0,
            );
            // Graph A: self-firing note sequencer on track 0 (no steps on track 0!).
            // Graph B: listens via `:seed-from 0`, propagates aux0/aux1 + persistent
            // node state, and emits `:lock true` trigless InstrumentParams without
            // adding any extra note triggers.
            publish_test_graph_sequencer(
                Arc::clone(&state),
                r#"(def-sequencer "driver"
                         :shape (line 1)
                         :energy-decay 1.0
                         :reset-every (bars 4)
                         :seed-on-reset 1
                         (def-node n
                           :resolution :4
                           :delay 1
                           :route 0
                           :seed-from ()
                           :params ((threshold :float 0 4 :default 0.5))
                           :update (if (>= (energy) (param :threshold))
                             (emit :note 7 :vel 0.9 :dur 0.25)
                             nil))
                         (edges :from n :to n :topology (all-to-all)
                           :params ((weight :float 0 1 :default 1.0))))
                       (def-sequencer "cascade"
                         :shape (line 2)
                         :energy-decay 1.0
                         :reset-every (bars 0)
                         :seed-on-reset 0
                         (def-node n
                           :resolution :16
                           :delay 1
                           :route 0
                           :seed-from 0
                           :params ((threshold :float 0 4 :default 0.5))
                           :update (if (>= (energy) (param :threshold))
                             (let ((acc (+ (in-aux 0 0) 0.25))
                                   (hits (+ 1 (get-state :hits 0))))
                               (do
                                 (set-state! :hits hits)
                                 (emit :lock true :dur 0.25 :aux0 acc :aux1 (* (in-aux 1 1) 0.5)
                                       :params (list "instrument:speed" (+ 1.0 acc)))))
                             nil))
                         (edges :from n :to n :topology (all-to-all)
                           :params ((weight :float 0 1 :default 1.0))))"#,
            );

            let manifests: Vec<_> = state
                .published_sequencers()
                .into_iter()
                .filter_map(|seq| seq.graph)
                .collect();
            assert_eq!(manifests.len(), 2);
            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler.graph_manifests = manifests.clone();
            scheduler.graph_runtimes = manifests.iter().map(|m| m.materialize()).collect();

            let mut scratch_runtime = Some(scratch);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<256>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());

            // Run in 1/16th chunks over 2 beats so cross-graph seeding + propagation occurs.
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                48_000,
                48_000,
                6_000,
                24_000.0,
                0,
                false,
                false,
            );

            let mut note_triggers = 0usize;
            let mut trigless_inst_speeds = Vec::new();
            while let Some(ev) = queue.pop_owned() {
                match ev.kind {
                    ScheduledEventKind::NetworkTrigger { .. } => note_triggers += 1,
                    ScheduledEventKind::InstrumentParams { instrument_params, .. } => {
                        for p in instrument_params {
                            trigless_inst_speeds.push((ev.sample_time, p.value));
                        }
                    }
                    _ => {}
                }
            }
            assert!(note_triggers >= 2, "driver graph must play notes: {note_triggers}");
            assert!(
                !trigless_inst_speeds.is_empty(),
                "cascade graph must wake up from driver graph's track-0 hits and emit trigless InstrumentParams"
            );
            // aux0 accumulates across hops (1.25 -> 1.5 -> ...)
            assert!(
                trigless_inst_speeds.iter().any(|(_, v)| (*v - 1.25).abs() < 1e-4)
                    && trigless_inst_speeds.iter().any(|(_, v)| *v > 1.4),
                "aux0 must accumulate across graph hops: {trigless_inst_speeds:?}"
            );
        });
    }

    #[test]
    fn gen_track_events_and_sustain_lock_react_to_graph_hits_without_retrigger() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            let sampler_desc = EffectDescriptor::builtin_sampler();
            state.pattern.instrument_slots[0].apply_descriptor(&sampler_desc, 12);
            let effect_descriptors = vec![EffectDescriptor::default_full_chain()];
            let instrument_descriptors = vec![sampler_desc];
            state.set_scratch_runtime_descriptors(
                effect_descriptors.clone(),
                instrument_descriptors.clone(),
            );
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                effect_descriptors,
                instrument_descriptors,
                0,
                0,
            );
            publish_test_graph_sequencer(
                Arc::clone(&state),
                r#"(def-sequencer "src"
                         :shape (line 1)
                         :energy-decay 1.0
                         :reset-every (bars 4)
                         :seed-on-reset 1
                         (def-node n
                           :resolution :4
                           :delay 1
                           :route 0
                           :seed-from ()
                           :params ((threshold :float 0 4 :default 0.5))
                           :update (if (>= (energy) (param :threshold))
                             (emit :note 5 :vel 0.8 :dur 0.25)
                             nil))
                         (edges :from n :to n :topology (all-to-all)
                           :params ((weight :float 0 1 :default 1.0))))"#,
            );
            scratch
                .eval(
                    r#"(__register-sequencer "wake-test"
                         :resolution :16
                         :tick (lambda ()
                           (let ((evs (gen-track-events 0)))
                             (if (> (len evs) 0)
                               (seq-emit :track 0 :at :now :dur 0.25 :lock :sustain
                                         :params (list "instrument:speed" 1.75))
                               nil))))"#,
                )
                .expect("register wake-test generator");

            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let manifests: Vec<_> = state
                .published_sequencers()
                .into_iter()
                .filter_map(|seq| seq.graph)
                .collect();
            scheduler.graph_manifests = manifests.clone();
            scheduler.graph_runtimes = manifests.iter().map(|m| m.materialize()).collect();
            let defs = scratch.sequencer_defs();
            scheduler.generator_runtime.sync_definitions(&defs, 0.0);

            let mut scratch_runtime = Some(scratch);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<256>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());

            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                48_000,
                48_000,
                6_000,
                24_000.0,
                0,
                false,
                false,
            );
            let errors = state.drain_generator_tick_errors();
            assert!(errors.is_empty(), "sustain lock on after-steps generator must not error: {errors:?}");

            let mut saw_sustain_stamp = false;
            while let Some(ev) = queue.pop_owned() {
                if let ScheduledEventKind::InstrumentParams { instrument_params, .. } = ev.kind {
                    if instrument_params.iter().any(|p| (p.value - 1.75).abs() < 1e-4) {
                        saw_sustain_stamp = true;
                    }
                }
            }
            assert!(
                saw_sustain_stamp,
                "after-steps generator must read graph hits via gen-track-events and emit trigless InstrumentParams"
            );
        });
    }

    /// End-to-end scheduler check for the real shipped Lisp modules of all four
    /// parallel p-lock sequencers (`alez.neural.cascade`, `alez.phasor.kind`,
    /// `alez.cells.kind`, `alez.wake.kind`): each imports cleanly into the
    /// scheduler VM and emits live trigless `InstrumentParams` with zero tick errors.
    #[test]
    fn shipped_plock_sequencer_modules_emit_trigless_locks_without_errors() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                4,
                vec![
                    default_empty_effect_chain(),
                    default_empty_effect_chain(),
                    default_empty_effect_chain(),
                    default_empty_effect_chain(),
                ],
            ));
            let sampler_desc = EffectDescriptor::builtin_sampler();
            let speed_desc_idx = sampler_desc
                .params
                .iter()
                .position(|p| p.name == "speed")
                .expect("sampler speed param");
            let speed_param_idx = sampler_desc.params[speed_desc_idx].node_param_idx;
            for t in 0..4 {
                state.pattern.instrument_slots[t].apply_descriptor(&sampler_desc, 12);
                state.pattern.track_params[t].set_num_steps(16);
            }
            // Seed steps on track 0 so `cascade` (seed-from 0) and `wake` (watching track 0)
            // observe live hits, while `phasor` targets track 0 directly (verifying route=0
            // isn't treated as falsy). Also populate every 16th step on track 1 to prove
            // `cascade` (`:before-steps true`, delay=1) p-locks same-beat step hits directly.
            state.pattern.patterns[0].set_step_active(0, true);
            state.pattern.patterns[0].set_step_active(4, true);
            for step in 0..8 {
                state.pattern.patterns[1].set_step_active(step, true);
            }

            let effect_descriptors = vec![
                EffectDescriptor::default_full_chain(),
                EffectDescriptor::default_full_chain(),
                EffectDescriptor::default_full_chain(),
                EffectDescriptor::default_full_chain(),
            ];
            let instrument_descriptors = vec![
                sampler_desc.clone(),
                sampler_desc.clone(),
                sampler_desc.clone(),
                sampler_desc,
            ];
            state.set_scratch_runtime_descriptors(
                effect_descriptors.clone(),
                instrument_descriptors.clone(),
            );
            let mut scratch = lisp_host::ScratchControlRuntime::new_scheduler(
                Arc::clone(&state),
                effect_descriptors,
                instrument_descriptors,
                0,
                0,
            );
            // Import all four packages' pure scheduler core modules.
            scratch
                .import_required_modules(
                    "plock-test",
                    1,
                    &[
                        "alez.neural.cascade-core".to_string(),
                        "alez.phasor.core".to_string(),
                        "alez.cells.core".to_string(),
                        "alez.wake.core".to_string(),
                    ],
                )
                .expect("import cascade, phasor, cells, wake core modules on scheduler VM");

            publish_test_graph_sequencer(
                Arc::clone(&state),
                r#"(def-sequencer "cascade-e2e"
                     :shape (line 2)
                     :energy-decay 0.99
                     :reset-every (bars 4)
                     :seed-on-reset 1
                     :before-steps true
                     :requires (alez.neural.cascade-core)
                     (def-node n
                       :resolution :16
                       :delay 1
                       :route 1
                       :seed-from 0
                       :params ((threshold :float 0 4 :default 0.5)
                         (acc-delta :float -1 1 :default 0.27)
                         (acc-mode :int 0 3 :default 0)
                         (dec-decay :float 0 2 :default 0.85)
                         (dec-reset :int 0 1 :default 0)
                         (dur-factor :float 0 8 :default 1.0)
                         (dampening :float 0 1 :default 0.1)
                         (recovery :float 0 1 :default 0.9))
                       :update (alez.neural.cascade-core/csc-update
                                 (dict :targets (list
                                   (list
                                     (dict :track 1 :param "instrument:speed" :carrier "acc" :lo 0.5 :hi 2.0 :curve "lin")
                                     (dict :track 1 :param "instrument:attack" :carrier "dec" :lo 1.0 :hi 20.0 :curve "lin"))
                                   (list
                                     (dict :track 1 :param "instrument:speed" :carrier "dec" :lo 0.5 :hi 2.0 :curve "lin")
                                     (dict :track 2 :param "instrument:attack" :carrier "acc" :lo 2.0 :hi 40.0 :curve "lin"))))))
                     (edges :from n :to n :topology (all-to-all)
                       :params ((weight :float 0 1 :default 1.0))))"#,
            );

            scratch
                .eval(
                    r#"(__register-sequencer "phasor-e2e"
                         :resolution :16
                         :before-steps true
                         :tick (lambda ()
                           (alez.phasor.core/ph-tick
                             (dict :count 4 :coupling 0.45 :reset-bars 0 :hold-steps 1
                                   :oscs (list (dict :route 0 :param "instrument:speed" :rate 0.5 :offset 0.1 :mode "interf" :every 1 :lo 0.5 :hi 2.0 :curve "lin")
                                               (dict :route 0 :param "" :rate 0.75 :offset 0.3 :mode "sin" :every 1 :lo 0.5 :hi 2.0 :curve "lin")
                                               (dict :route 0 :param "" :rate 1.0 :offset 0.6 :mode "tri" :every 1 :lo 0.5 :hi 2.0 :curve "lin")
                                               (dict :route 0 :param "" :rate 1.5 :offset 0.2 :mode "diff" :every 1 :lo 0.5 :hi 2.0 :curve "lin"))
                                   :matrix (alez.phasor.core/ph-default-matrix)))))
                       (__register-sequencer "cells-e2e"
                         :resolution :16
                         :before-steps true
                         :tick (lambda ()
                           (alez.cells.core/cl-tick
                             (dict :count 8 :spread 0.6 :asym 0.25 :threshold 0.4 :cool 0.8 :recover 0.7
                                   :every 1 :auto-bars 0 :hold-steps 1
                                   :poke-cell -1 :poke-seq 0
                                   :cells (map (lambda (i)
                                                 (dict :route 2
                                                       :param (if (= i 4) "instrument:speed" "")
                                                       :mode "heat" :lo 0.5 :hi 2.0 :curve "lin"
                                                       :seed (if (= i 4) 0 -1)))
                                               (range 0 8))))))
                       (__register-sequencer "wake-e2e"
                         :resolution :16
                         :tick (lambda ()
                           (alez.wake.core/wk-tick
                             (dict :count 1
                                   :lanes (list (dict :src 0 :dst 3 :param "instrument:speed"
                                                      :extract "env" :delay 1 :slew 0.2 :decay 0.8
                                                      :hold 1 :lo 0.5 :hi 2.0 :curve "lin"))))))"#,
                )
                .expect("register phasor, cells, and wake e2e sequencers");

            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let manifests: Vec<_> = state
                .published_sequencers()
                .into_iter()
                .filter_map(|seq| seq.graph)
                .collect();
            scheduler.graph_manifests = manifests.clone();
            scheduler.graph_runtimes = manifests.iter().map(|m| m.materialize()).collect();
            let defs = scratch.sequencer_defs();
            scheduler.generator_runtime.sync_definitions(&defs, 0.0);
            for def in &defs {
                if def.name == "phasor-e2e" || def.name == "cells-e2e" {
                    scheduler.generator_before_steps.insert(def.id);
                }
            }
            let mut scratch_runtime = Some(scratch);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<512>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());

            // Advance in realistic 16th-note chunks (6000 samples @ 120 BPM / 48 kHz)
            // so cross-chunk track hits (e.g., track 0 seeding cells row 4) behave
            // identically to live playback.
            let mut saw_live_cascade_speed = false;
            let mut saw_live_cascade_attack = false;
            for step in 0..8u64 {
                let from = step * 6_000;
                let to = (step + 1) * 6_000;
                schedule_playing_lookahead(
                    &mut scheduler,
                    &state,
                    &snapshot,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    snapshot.transport.pattern_epoch,
                    from,
                    to,
                    48_000,
                    6_000,
                    24_000.0,
                    0,
                    false,
                    false,
                );
                let active = state.active_live_lock_values_at(from);
                if active.contains_key(&crate::sequencer::LiveLockTarget::Instrument {
                    track: 1,
                    param_idx: speed_desc_idx,
                }) {
                    saw_live_cascade_speed = true;
                }
                if active.contains_key(&crate::sequencer::LiveLockTarget::Instrument {
                    track: 2,
                    param_idx: 0,
                }) {
                    saw_live_cascade_attack = true;
                }
            }
            let errors = state.drain_generator_tick_errors();
            assert!(errors.is_empty(), "generator tick errors: {errors:?}");

            let mut per_track: [Vec<f32>; 4] = Default::default();
            let mut cascade_step_hit_speeds: Vec<f32> = Vec::new();
            let mut cascade_track2_attacks: Vec<f32> = Vec::new();
            while let Some(ev) = queue.pop_owned() {
                match ev.kind {
                    ScheduledEventKind::InstrumentParams { track, instrument_params, .. } => {
                        if track < 4 {
                            for p in instrument_params {
                                per_track[track].push(p.value);
                                if track == 2 && p.idx == 0 {
                                    cascade_track2_attacks.push(p.value);
                                }
                            }
                        }
                    }
                    ScheduledEventKind::ResolvedTrigger { track: 1, instrument_params, .. } => {
                        if let Some(speed) = instrument_params.iter().find(|p| p.idx == speed_param_idx as u64) {
                            cascade_step_hit_speeds.push(speed.value);
                        }
                    }
                    _ => {}
                }
            }
            assert!(
                !cascade_track2_attacks.is_empty(),
                "expected cascade node 1 to emit cross-track multi-target attack p-locks onto track 2"
            );
            assert!(
                cascade_step_hit_speeds.len() >= 4,
                "expected track-1 step hits to carry resolved speed params: {cascade_step_hit_speeds:?}"
            );
            let hit_min = cascade_step_hit_speeds.iter().copied().fold(f32::INFINITY, f32::min);
            let hit_max = cascade_step_hit_speeds.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            assert!(
                hit_max - hit_min > 0.05,
                "expected cascade (:before-steps true, delay=1) to p-lock consecutive step hits on track 1, got {cascade_step_hit_speeds:?}"
            );
            for (track, name) in [(0, "phasor"), (1, "cascade"), (2, "cells"), (3, "wake")] {
                let vals = &per_track[track];
                assert!(
                    vals.len() >= 2,
                    "expected >= 2 trigless InstrumentParams from {name} on track {track}, got {:?}",
                    vals
                );
                let min = vals.iter().copied().fold(f32::INFINITY, f32::min);
                let max = vals.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                assert!(
                    max - min > 0.01,
                    "expected varying p-lock values from {name} on track {track}, got {:?}",
                    vals
                );
            }
            assert!(
                state.has_live_lock_holds(),
                "scheduler must mirror active trigless lock holds to SequencerState for live knob feedback"
            );
            assert!(
                saw_live_cascade_speed && saw_live_cascade_attack,
                "expected active_live_lock_values_at during playback to expose cascade's track-1 speed ({saw_live_cascade_speed}) and track-2 attack ({saw_live_cascade_attack}) lock holds"
            );
        });
    }


    /// takes spec 10 × defscene: a scene-latched manual launch suspends the
    /// song's scene-level authority, so shipped ticks must resolve scene
    /// slots against the SESSION's current scene — not the governing row's.
    /// Regression: the latched merge swapped lane content but kept the row's
    /// `current_pattern`, so a performer's launched scene kept playing the
    /// row's slot values (and live slot writes looked inert) until stop.
    #[test]
    fn scene_latched_launch_resolves_scene_slots_from_the_session_scene() {
        run_with_scheduler_stack(|| {
            let (state, _) = song_mode_fixture();
            // Per-scene slot values: scene 0 → 0.25, scene 1 → 0.75.
            state.publish_scene_slot_declaration(
                "vel".to_string(),
                crate::process::ProcessLiteral::Number(0.1),
            );
            let (scene0_id, scene1_id) = state.with_scenes_mut(|scenes| {
                (scenes.scenes[0].id, scenes.scenes[1].id)
            });
            state
                .set_scene_slot_override(
                    scene0_id,
                    "vel",
                    Some(crate::process::ProcessLiteral::Number(0.25)),
                )
                .expect("write scene 0 slot");
            state
                .set_scene_slot_override(
                    scene1_id,
                    "vel",
                    Some(crate::process::ProcessLiteral::Number(0.75)),
                )
                .expect("write scene 1 slot");

            let mut scratch = lisp_host::ScratchControlRuntime::new_scheduler(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(
                    r#"(__register-sequencer "slot-reader"
                         :resolution :4
                         :tick (lambda ()
                           (seq-emit :track 0 :at :now
                                     :vel (__defscene-resolve "vel"))))"#,
                )
                .expect("register slot-reading generator");

            // A song whose single row plays scene 0.
            song_mode_commit(
                &state,
                vec![song_mode_row(10, 0.0, 0, Vec::new())],
                16.0,
                false,
            );
            let song = state.preflight_runtime_song().expect("preflight song");
            state.transport.playing.store(true, Ordering::Relaxed);
            let mut base = state.publish_scheduler_snapshot();
            let samples_per_quarter = 48_000.0 * 60.0 / base.transport.bpm as f64;
            let queue = Box::new(ScheduledEventQueue::<128>::new());
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler.song = Some(
                crate::sequencer::SongPlaybackRuntime::new(song, 0.0, samples_per_quarter)
                    .expect("song playback runtime"),
            );
            scheduler
                .generator_runtime
                .sync_definitions(&scratch.sequencer_defs(), 0.0);
            let mut scratch_runtime = Some(scratch);
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());

            let block = 4_800_usize;
            let mut scheduled_until = 0_u64;
            let mut rendered = 0_u64;
            let mut velocities: Vec<(u64, f32)> = Vec::new();
            let switch_at = (2.0 * samples_per_quarter) as u64;
            let end_sample = (4.0 * samples_per_quarter) as u64;
            let mut switched = false;

            while rendered < end_sample {
                let result = schedule_playing_lookahead(
                    &mut scheduler,
                    &state,
                    &base,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    base.transport.pattern_epoch,
                    rendered,
                    (block * 4) as u64,
                    48_000,
                    block,
                    samples_per_quarter,
                    scheduled_until,
                    false,
                    false,
                );
                scheduled_until = result.scheduled_until_sample;
                while let Some(event) = queue.pop_owned() {
                    if let ScheduledEventKind::NetworkTrigger { resolved, .. } = event.kind {
                        velocities.push((event.sample_time, resolved.velocity));
                    }
                }
                rendered += block as u64;

                if !switched && rendered >= switch_at {
                    // Manual scene launch to scene 1 mid-song, as the app
                    // mirrors it: track + scene latches engage, the session's
                    // current scene moves, and the base snapshot republishes
                    // (no epoch bump).
                    state.latch_song_manual_override_all(2);
                    state.latch_song_scene_override();
                    let names = vec!["a".to_string(), "b".to_string()];
                    let instrument_types =
                        vec![
                        crate::sequencer::InstrumentType::Sampler,
                        crate::sequencer::InstrumentType::Sampler,
                    ];
                    state
                        .switch_pattern(1, 2, &[-1, -1], &[48_000, 48_000], &names, &instrument_types)
                        .expect("live scene switch");
                    base = state.latest_scheduler_snapshot();
                    switched = true;
                }
            }

            velocities.sort_by_key(|(sample, _)| *sample);
            assert!(
                velocities.len() >= 3,
                "expected boundaries on both sides of the switch: {velocities:?}"
            );
            let horizon = switch_at + (block * 4) as u64;
            let before: Vec<f32> = velocities
                .iter()
                .filter(|(sample, _)| *sample < switch_at)
                .map(|(_, vel)| *vel)
                .collect();
            let after: Vec<f32> = velocities
                .iter()
                .filter(|(sample, _)| *sample > horizon)
                .map(|(_, vel)| *vel)
                .collect();
            assert!(
                before.iter().all(|vel| (vel - 0.25).abs() < 1e-6),
                "row scene 0 slots before the launch: {velocities:?}"
            );
            assert!(
                !after.is_empty()
                    && after.iter().all(|vel| (vel - 0.75).abs() < 1e-6),
                "scene-latched launch must resolve the session scene's slots: {velocities:?}"
            );
        });
    }

    /// docs/jaki-row-processes-spec.md §13: `(harmony :track 1)` holds a jaki
    /// route to the chord track 1 is on, read straight from the generator
    /// tick (gen-track-harmony), same boundary, no channel.
    #[test]
    fn jaki_harmony_word_holds_a_route_to_another_tracks_step_chord() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                2,
                vec![default_empty_effect_chain(), default_empty_effect_chain()],
            ));
            state.pattern.track_params[1].set_num_steps(8);
            for step in 0..8 {
                state.pattern.patterns[1].set_step_active(step, true);
                let chord: &[f32] = if step < 4 { &[0.0, 4.0, 7.0] } else { &[2.0, 5.0, 9.0] };
                for note in chord {
                    assert!(state.pattern.chord_data[1].add_note(step, *note));
                }
            }
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(), Vec::new()],
                vec![
                    EffectDescriptor::builtin_sampler(),
                    EffectDescriptor::builtin_sampler(),
                ],
                0,
                0,
            );
            scratch
                .eval(
                    r#"(import alez.jaki.surface :refer (jak))
                       (jak "follow" :16 . . . .
                         -> 0 (note (seq :hit 1 3 6 11)) (harmony :track 1 :amount 1))"#,
                )
                .expect("define jaki");
            state.transport.playing.store(true, Ordering::Relaxed);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<64>::new();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler.generator_runtime.sync_definitions(&scratch.sequencer_defs(), 0.0);
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut scratch_runtime = Some(scratch);
            // two beats = 8 sixteenths: steps 0-3 on C E G, 4-7 on D F A
            schedule_playing_lookahead(
                &mut scheduler, &state, &snapshot, &queue, &mut scratch_runtime,
                &live_midi_fx_tracks, snapshot.transport.pattern_epoch,
                0, 48_000, 48_000, 6_000, 24_000.0, 0, false, false,
            );
            let mut hits = Vec::new();
            while let Some(event) = queue.pop_owned() {
                if let ScheduledEventKind::NetworkTrigger { track: 0, resolved, .. } = event.kind {
                    hits.push((event.sample_time, resolved.transpose));
                }
            }
            hits.sort_by(|a, b| a.0.cmp(&b.0));
            let got: Vec<f32> = hits.iter().map(|h| h.1).take(8).collect();
            // 1 3 6 11 on C E G → 0 4 7 12; once the source moves to D F A
            // every note lands on one of its pitch classes
            assert_eq!(&got[..4], &[0.0, 4.0, 7.0, 12.0], "{got:?}");
            assert!(got[4..].iter().all(|t| [2.0, 5.0, 9.0, 14.0].iter().any(|c| (t - c).rem_euclid(12.0) == 0.0)), "{got:?}");
        });
    }

    /// Two cycles of a 4-hit jaki route harmonized against track 1 holding
    /// C E G on every step; `harmony` is the authored `(harmony …)` word.
    fn jaki_harmony_two_cycles(harmony: &'static str) -> Vec<f32> {
        run_with_scheduler_stack(move || {
            let state = Arc::new(SequencerState::new(
                2,
                vec![default_empty_effect_chain(), default_empty_effect_chain()],
            ));
            state.pattern.track_params[1].set_num_steps(8);
            for step in 0..8 {
                state.pattern.patterns[1].set_step_active(step, true);
                for note in [0.0, 4.0, 7.0] {
                    assert!(state.pattern.chord_data[1].add_note(step, note));
                }
            }
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(), Vec::new()],
                vec![
                    EffectDescriptor::builtin_sampler(),
                    EffectDescriptor::builtin_sampler(),
                ],
                0,
                0,
            );
            scratch
                .eval(&format!(
                    r#"(import alez.jaki.surface :refer (jak))
                       (jak "follow" :16 . . . .
                         -> 0 (note (seq :hit 1 3 6 11)) {harmony})"#
                ))
                .expect("define jaki");
            state.transport.playing.store(true, Ordering::Relaxed);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<64>::new();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler.generator_runtime.sync_definitions(&scratch.sequencer_defs(), 0.0);
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut scratch_runtime = Some(scratch);
            schedule_playing_lookahead(
                &mut scheduler, &state, &snapshot, &queue, &mut scratch_runtime,
                &live_midi_fx_tracks, snapshot.transport.pattern_epoch,
                0, 48_000, 48_000, 6_000, 24_000.0, 0, false, false,
            );
            let mut hits = Vec::new();
            while let Some(event) = queue.pop_owned() {
                if let ScheduledEventKind::NetworkTrigger { track: 0, resolved, .. } = event.kind {
                    hits.push((event.sample_time, resolved.transpose));
                }
            }
            hits.sort_by(|a, b| a.0.cmp(&b.0));
            hits.into_iter().take(8).map(|h| h.1).collect()
        })
    }

    /// `(harmony …)` args cycle like every other slot: `:amount (0 1)` is
    /// amount 0 on cycle 0 and amount 1 on cycle 1, not cycle 0's forever.
    #[test]
    fn jaki_harmony_amount_list_cycles_per_cycle() {
        let loose = jaki_harmony_two_cycles("(harmony :track 1 :amount 0)");
        let strict = jaki_harmony_two_cycles("(harmony :track 1 :amount 1)");
        assert_eq!(loose.len(), 8, "{loose:?}");
        assert_eq!(strict.len(), 8, "{strict:?}");
        assert_ne!(loose[4..], strict[4..], "the tiers must differ for this to test anything");
        let cycling = jaki_harmony_two_cycles("(harmony :track 1 :amount (0 1))");
        assert_eq!(&cycling[..4], &loose[..4], "cycle 0 plays amount 0: {cycling:?}");
        assert_eq!(&cycling[4..], &strict[4..], "cycle 1 plays amount 1: {cycling:?}");
    }

    /// jaki's `(harmony :track n :amount a)` against lane-harmony's own
    /// C-major fixture: same source chords, same follower notes, same answers
    /// at every strictness.
    fn jaki_harmony_in_c_major(amount: f32) -> Vec<f32> {
        run_with_scheduler_stack(move || {
            let state = Arc::new(SequencerState::new(
                2,
                vec![default_empty_effect_chain(), default_empty_effect_chain()],
            ));
            state.pattern.track_params[1].set_num_steps(8);
            for (step, chord) in [(0, [0.0, 4.0, 7.0]), (4, [5.0, 9.0, 12.0]), (6, [7.0, 11.0, 14.0])] {
                state.pattern.patterns[1].set_step_active(step, true);
                for note in chord {
                    assert!(state.pattern.chord_data[1].add_note(step, note));
                }
            }
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(), Vec::new()],
                vec![
                    EffectDescriptor::builtin_sampler(),
                    EffectDescriptor::builtin_sampler(),
                ],
                0,
                0,
            );
            scratch
                .eval(&format!(
                    r#"(import alez.jaki.surface :refer (jak))
                       (jak "follow" :16 . . . . . . . .
                         -> 0 (note (seq :hit 0 1 2 3 5 6 8 11)) (harmony :track 1 :amount {amount}))"#
                ))
                .expect("define jaki");
            state.transport.playing.store(true, Ordering::Relaxed);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<64>::new();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler.generator_runtime.sync_definitions(&scratch.sequencer_defs(), 0.0);
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut scratch_runtime = Some(scratch);
            schedule_playing_lookahead(
                &mut scheduler, &state, &snapshot, &queue, &mut scratch_runtime,
                &live_midi_fx_tracks, snapshot.transport.pattern_epoch,
                0, 102_000, 48_000, 6_000, 24_000.0, 0, false, false,
            );
            let mut hits = Vec::new();
            while let Some(event) = queue.pop_owned() {
                if let ScheduledEventKind::NetworkTrigger { track: 0, resolved, .. } = event.kind {
                    hits.push((event.sample_time, resolved.transpose));
                }
            }
            hits.sort_by(|a, b| a.0.cmp(&b.0));
            hits.into_iter().take(8).map(|h| h.1).collect()
        })
    }

    #[test]
    fn jaki_harmony_amount_matches_lane_harmony_tiers() {
        let lane = |amount: f32| run_with_scheduler_stack(move || track_roster_harmony_in_c_major(amount));
        for amount in [1.0, 0.5, 0.3, 0.0] {
            assert_eq!(jaki_harmony_in_c_major(amount), lane(amount), "amount {amount}");
        }
    }

    #[test]
    #[ignore = "diagnostic: what harmony :amount does against a jaki-played source"]
    fn jaki_harmony_amount_against_jaki_source_probe() {
        for amount in ["1", "0.5", "0.3"] {
            let observed = jaki_instance_observed(
                Some((77, vec![0, 1])),
                Box::leak(format!(r#"(list (dict :route 0
                       :mods (list (list "minvel" 0) (list "dotdecay" 0.53) (list "dashdecay" 0))
                       :procs (list (list "left" (list "acc" ":by" 4 ":min" 0 ":max" 16) (list "note+" "$1"))
                                    (list "any" (list "scale" ":minor" ":root" "C"))))
                 (dict :route 1 :mods (list "right" (list "note" (list 1 3 5)))
                       :procs (list (list "any" (list "harmony" ":track" "0" ":amount" {amount})))))"#).into_boxed_str()),
                "(list (list :dot :dot :dash) (list :dot :dash))",
                384_000,
                |_| {},
            );
            let pcs = |track: usize| {
                let mut v: Vec<(u64, i32)> = observed.iter().filter(|t| t.track == track)
                    .map(|t| (t.sample_time, (t.transpose.round() as i32))).collect();
                v.sort();
                v.into_iter().map(|x| x.1).collect::<Vec<_>>()
            };
            eprintln!("PROBE amount {amount}\n  source   {:?}\n  follower {:?}", pcs(0), pcs(1));
        }
    }

    /// The jakiridering setup: a rack-owned jaki instance, row 0 plays the
    /// source with rules, row 1's rule holds it to track 0's harmony.
    #[test]
    fn jaki_instance_rule_harmony_follows_the_other_row_in_a_rack() {
        let observed = jaki_instance_observed(
            Some((77, vec![0, 1])),
            r#"(list (dict :route 0
                           :mods (list (list "minvel" 0) (list "dotdecay" 0.53) (list "dashdecay" 0))
                           :procs (list (list "left" (list "acc" ":by" 4 ":min" 0 ":max" 16)
                                              (list "note+" "$1"))
                                        (list "any" (list "scale" ":minor" ":root" "C"))))
                     (dict :route 1
                           :mods (list "right" (list "note" (list 1 3 5)))
                           :procs (list (list "any" (list "harmony" ":track" "0" ":amount" 0.95)))))"#,
            "(list (list :dot :dot :dash) (list :dot :dash))",
            192_000,
            |_| {},
        );
        let mut source: Vec<(u64, f32)> = observed.iter().filter(|t| t.track == 0)
            .map(|t| (t.sample_time, t.transpose)).collect();
        let mut follower: Vec<(u64, f32)> = observed.iter().filter(|t| t.track == 1)
            .map(|t| (t.sample_time, t.transpose)).collect();
        source.sort_by_key(|h| h.0);
        follower.sort_by_key(|h| h.0);
        assert!(!source.is_empty() && !follower.is_empty(), "{source:?} {follower:?}");
        // after the first beat, every follower note shares a pitch class
        // with a source note that has already sounded
        let pc = |t: f32| (t.round() as i32).rem_euclid(12);
        let late: Vec<&(u64, f32)> = follower.iter().filter(|h| h.0 > 48_000).collect();
        assert!(!late.is_empty());
        for (time, note) in late {
            let sounded: Vec<i32> = source.iter().filter(|s| s.0 <= *time).map(|s| pc(s.1)).collect();
            assert!(sounded.contains(&pc(*note)), "follower {note} at {time} not in {sounded:?}\nsource {source:?}\nfollower {follower:?}");
        }
    }

    /// A harmony source played only by a jaki route (no steps, no graphs):
    /// its sounded notes must reach the reads, or `harmony` is a no-op.
    #[test]
    fn jaki_harmony_follows_a_track_another_jaki_route_plays() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                2,
                vec![default_empty_effect_chain(), default_empty_effect_chain()],
            ));
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(), Vec::new()],
                vec![
                    EffectDescriptor::builtin_sampler(),
                    EffectDescriptor::builtin_sampler(),
                ],
                0,
                0,
            );
            // tracks only jaki plays: no clip in the scene, so the step clock
            // emits no triggers for them (the step loop never feeds reads)
            state.set_scene_silenced(0, true);
            state.set_scene_silenced(1, true);
            // track 0 holds an E (4) on every hit; track 1 plays 1 3 6 11
            // held to track 0's harmony at full strictness
            scratch
                .eval(
                    r#"(import alez.jaki.surface :refer (jak))
                       (jak "src" :16 . . . . -> 0 (note 4))
                       (jak "follow" :16 . . . .
                         -> 1 (note (seq :hit 1 3 6 11)) (harmony :track 0 :amount 1))"#,
                )
                .expect("define jaki");
            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler.generator_runtime.sync_definitions(&scratch.sequencer_defs(), 0.0);
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut scratch_runtime = Some(scratch);
            let mut follower = Vec::new();
            // several lookahead calls, as the worker makes them
            for call in 0..4u64 {
                let snapshot = state.publish_scheduler_snapshot();
                let queue = ScheduledEventQueue::<64>::new();
                schedule_playing_lookahead(
                    &mut scheduler, &state, &snapshot, &queue, &mut scratch_runtime,
                    &live_midi_fx_tracks, snapshot.transport.pattern_epoch,
                    call * 24_000, (call + 1) * 24_000, 48_000, 6_000, 24_000.0,
                    call * 24_000, false, false,
                );
                while let Some(event) = queue.pop_owned() {
                    if let ScheduledEventKind::NetworkTrigger { track: 1, resolved, .. } = event.kind {
                        follower.push((event.sample_time, resolved.transpose));
                    }
                }
            }
            follower.sort_by(|a, b| a.0.cmp(&b.0));
            let late: Vec<f32> = follower.iter().skip(4).map(|h| h.1).collect();
            assert!(!late.is_empty(), "follower emitted nothing");
            // a one-note E chord: every note lands on pitch class 4
            assert!(
                late.iter().all(|t| (t - 4.0).rem_euclid(12.0) == 0.0),
                "follower ignored the jaki-played source: {follower:?}"
            );
        });
    }

    /// docs/jaki-row-processes-spec.md §11: alez.jaki.harmony publishes track
    /// 1's chord as a pitch-class mask; a jaki route on track 0 snaps to it
    /// once the channel write has crossed to the generator.
    #[test]
    fn jaki_harmony_channel_snaps_a_jaki_route_to_another_tracks_chord() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                2,
                vec![default_empty_effect_chain(), default_empty_effect_chain()],
            ));
            state.pattern.track_params[1].set_num_steps(8);
            for step in 0..8 {
                state.pattern.patterns[1].set_step_active(step, true);
                for note in [0.0, 4.0, 7.0] {
                    assert!(state.pattern.chord_data[1].add_note(step, note));
                }
            }
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(), Vec::new()],
                vec![
                    EffectDescriptor::builtin_sampler(),
                    EffectDescriptor::builtin_sampler(),
                ],
                0,
                0,
            );
            scratch
                .eval(
                    r#"(import alez.jaki.harmony :refer (harmony))
                       (import alez.jaki.surface :refer (jak))
                       (harmony "chord" :track 1)
                       (jak "follow" :16 . . . . -> 0 (note (seq :hit 1 3 6 11)) (snap "chord"))"#,
                )
                .expect("publish harmony and define jaki");

            let transposes = |scheduler: &mut SchedulerLookaheadState,
                              scratch_runtime: &mut Option<lisp_host::ScratchControlRuntime>,
                              rendered: u64| {
                let snapshot = state.publish_scheduler_snapshot();
                let queue = ScheduledEventQueue::<64>::new();
                let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                    std::array::from_fn(|_| LiveMidiFxTrackState::default());
                schedule_playing_lookahead(
                    scheduler,
                    &state,
                    &snapshot,
                    &queue,
                    scratch_runtime,
                    &live_midi_fx_tracks,
                    snapshot.transport.pattern_epoch,
                    rendered,
                    rendered + 24_000,
                    48_000,
                    6_000,
                    24_000.0,
                    rendered,
                    false,
                    false,
                );
                let mut out = Vec::new();
                while let Some(event) = queue.pop_owned() {
                    if let ScheduledEventKind::NetworkTrigger { track, resolved, .. } = event.kind {
                        if track == 0 {
                            out.push(resolved.transpose);
                        }
                    }
                }
                out
            };

            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler
                .generator_runtime
                .sync_definitions(&scratch.sequencer_defs(), 0.0);
            scheduler
                .process_runtime
                .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
            let mut scratch_runtime = Some(scratch);

            let mut chunks = Vec::new();
            for chunk in 0..4 {
                chunks.push(transposes(&mut scheduler, &mut scratch_runtime, chunk * 24_000));
            }
            assert_eq!(
                state.process_channel_value("chord"),
                Some(crate::process::ProcessLiteral::Number(145.0)),
                "C E G as a pitch-class mask"
            );
            let last = chunks.last().unwrap();
            assert!(!last.is_empty(), "jaki emitted nothing: {chunks:?}");
            // 1 → 0, 3 → 4, 6 → 7, 11 → 12
            assert!(
                last.iter().all(|t| [0.0, 4.0, 7.0, 12.0].contains(t)),
                "snapped once the mask crossed: {chunks:?}"
            );
        });
    }

    /// docs/jaki-live-channel-widgets-spec.md 7 and 8.1: control-thread
    /// channel writes reach `chan-get` on the next chunk, while a process write
    /// is mirrored back through the same channel handle for inline UI polling.
    #[test]
    fn channel_writes_cross_the_scheduler_boundary_in_both_directions() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(
                    r#"(def warp (defchan warp 0.25))
                       (__register-sequencer "warp-reader"
                         :resolution :4
                         :tick (lambda () (seq-emit :track 0 :at :now :vel (chan-get "warp" 0.25))))
                       (def drive (defchan drive 0))
                       (def-process drive-warp
                         :listen ((event (channel drive)))
                         :on-event (lambda (value) (send warp 0.8)))
                       (start (drive-warp))
                       (def wave (defchan wave 0))
                       (def-process "wave-driver"
                         :state ((phase 0))
                         :every (beats 0.25)
                         :run (do
                           (send :wave phase)
                           (set! phase (+ phase 1))))
                       (def wave-driver-h (wave-driver))
                       (start wave-driver-h)"#,
                )
                .expect("declare channel and generator");

            let velocities = |scheduler: &mut SchedulerLookaheadState,
                              scratch_runtime: &mut Option<lisp_host::ScratchControlRuntime>,
                              rendered: u64| {
                let snapshot = state.publish_scheduler_snapshot();
                let queue = ScheduledEventQueue::<32>::new();
                let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                    std::array::from_fn(|_| LiveMidiFxTrackState::default());
                schedule_playing_lookahead(
                    scheduler,
                    &state,
                    &snapshot,
                    &queue,
                    scratch_runtime,
                    &live_midi_fx_tracks,
                    snapshot.transport.pattern_epoch,
                    rendered,
                    rendered + 24_000,
                    48_000,
                    6_000,
                    24_000.0,
                    rendered,
                    false,
                    false,
                );
                let mut out = Vec::new();
                while let Some(event) = queue.pop_owned() {
                    if let ScheduledEventKind::NetworkTrigger { resolved, .. } = event.kind {
                        out.push(resolved.velocity);
                    }
                }
                out
            };

            state.transport.playing.store(true, Ordering::Relaxed);
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler
                .generator_runtime
                .sync_definitions(&scratch.sequencer_defs(), 0.0);
            scheduler
                .process_runtime
                .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
            let mut scratch_runtime = Some(scratch);

            let before = velocities(&mut scheduler, &mut scratch_runtime, 0);
            assert!(!before.is_empty(), "generator emitted nothing");
            assert!(
                before.iter().all(|vel| (vel - 0.25).abs() < 1e-6),
                "expected the defchan initial before any write, got {before:?}"
            );
            let wave_after_first = state
                .process_channel_value("wave")
                .expect("standalone process should publish its channel");

            // The stubbed handle used to swallow this call entirely.
            let handle = scratch_runtime
                .as_mut()
                .expect("scratch runtime")
                .eval("(warp :set 0.9)")
                .expect("write the channel through its handle");
            assert_eq!(handle, Some(Value::Bool(true)));

            let after = velocities(&mut scheduler, &mut scratch_runtime, 24_000);
            assert!(!after.is_empty(), "generator emitted nothing after the write");
            assert!(
                after.iter().all(|vel| (vel - 0.9).abs() < 1e-6),
                "expected the written channel value, got {after:?}"
            );
            let wave_after_second = state
                .process_channel_value("wave")
                .expect("standalone process should keep publishing");
            assert_ne!(
                wave_after_second, wave_after_first,
                "a started :every process must advance its mirrored value autonomously"
            );
            assert!(
                state.take_process_channel_writes().is_empty(),
                "the scheduler drain should have consumed the queue"
            );

            let version_before_process_write = state.process_channel_values_version();
            scratch_runtime
                .as_mut()
                .expect("scratch runtime")
                .eval("(drive :set 1)")
                .expect("wake the process that contends with the UI write");
            let driven = velocities(&mut scheduler, &mut scratch_runtime, 48_000);
            assert!(
                state.process_channel_values_version() > version_before_process_write,
                "a changed scheduler channel snapshot must wake the event-driven UI"
            );
            assert!(
                !driven.is_empty(),
                "generator emitted nothing after process write"
            );
            // The tap runs in the process stage, after the chunk's generator
            // tick, so the hit on the write's own chunk still reads 0.9 and
            // every later one the process-driven 0.8.
            let (first, rest) = driven.split_first().expect("a hit");
            assert!((first - 0.9).abs() < 1e-6, "{driven:?}");
            assert!(
                !rest.is_empty() && rest.iter().all(|vel| (vel - 0.8).abs() < 1e-6),
                "expected the process-driven channel value, got {driven:?}"
            );
            assert_eq!(
                scratch_runtime
                    .as_mut()
                    .expect("scratch runtime")
                    .eval("(warp :__inline-read :set)")
                    .expect("poll contended channel mirror"),
                Some(Value::Number(0.8)),
                "the process's later write should visibly win over the UI echo"
            );
        });
    }

    fn run_sparse_process_accumulator_fixture() -> (Arc<SequencerState>, Vec<ObservedTrigger>) {
        run_sparse_process_accumulator_fixture_impl(false)
    }

    fn run_sparse_process_accumulator_fixture_via_lisp_attach(
    ) -> (Arc<SequencerState>, Vec<ObservedTrigger>) {
        run_sparse_process_accumulator_fixture_impl(true)
    }

    fn run_sparse_process_accumulator_fixture_impl(
        attach_via_lisp: bool,
    ) -> (Arc<SequencerState>, Vec<ObservedTrigger>) {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.track_params[0].set_num_steps(8);
        for step in 0..8 {
            state.pattern.patterns[0].set_step_active(step, true);
        }

        let mut scratch = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new()],
            vec![EffectDescriptor::builtin_sampler()],
            0,
            0,
        );
        scratch
            .eval(
                r#"
                (def-accumulator sparse-transpose
                  :target (step-param :transpose)
                  :amount (amount :lane true :default 0)
                  :range (-128 128)
                  :mode :clip)
                "#,
            )
            .expect("define process accumulator");

        if attach_via_lisp {
            scratch
                .eval(
                    r#"
                    (processes :track 0
                      (sparse-transpose :amount (lane 0 1 0 0 1 0 0 0)))
                    "#,
                )
                .expect("attach process chain via lisp");
            let chain = state.track_process_chain(0).expect("track 0 process chain");
            assert_eq!(chain.slots.len(), 1);
            assert_eq!(chain.slots[0].class_name, "sparse-transpose");
        } else {
            assert!(state.set_track_process_chain(
                0,
                crate::process::TrackProcessChain {
                    slots: vec![crate::process::TrackProcessSlot {
                        instance_id: crate::process::ProcessInstanceId(1),
                        instance_name: None,
                        class_name: "sparse-transpose".to_string(),
                        enabled: true,
                        project_layer: false,
                        inlets: std::collections::BTreeMap::new(),
                        lanes: std::collections::BTreeMap::from([(
                            "amount".to_string(),
                            crate::process::ProcessLane {
                                values: vec![0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0],
                            },
                        )]),
                        fanout: Default::default(),
                        unbound_ports: Default::default(),
                        expr_source: None,
                        owner_instance: None,
                        bindings: std::collections::BTreeMap::new(),
                    }],
                },
            ));
        }

        state.transport.playing.store(true, Ordering::Relaxed);
        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<32>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        scheduler
            .process_runtime
            .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = Some(scratch);

        schedule_playing_lookahead(
            &mut scheduler,
            &state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            102_000,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );

        (state, observed_triggers(&queue))
    }

    fn run_default_inert_process_accumulator_fixture(
        attach_default_process: bool,
    ) -> (Arc<SequencerState>, Vec<ObservedTrigger>) {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.track_params[0].set_num_steps(8);
        let base_transposes = [0.0, 7.0, -3.0, 12.0, 0.0, 5.0, -5.0, 2.0];
        let base_durations = [1.0, 0.5, 2.0, 1.5, 0.75, 1.25, 0.5, 2.0];
        for step in 0..8 {
            state.pattern.patterns[0].set_step_active(step, true);
            state.set_step_param(0, step, StepParam::Transpose, base_transposes[step]);
            state.set_step_param(0, step, StepParam::Duration, base_durations[step]);
        }

        let mut scratch = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new()],
            vec![EffectDescriptor::builtin_sampler()],
            0,
            0,
        );
        scratch
            .eval(
                r#"
                (def-accumulator default-transpose
                  :target (step-param :transpose)
                  :amount (amount :lane true :default 0)
                  :range (-128 128)
                  :mode :clip)
                "#,
            )
            .expect("define default-inert process accumulator");
        if attach_default_process {
            scratch
                .eval("(processes :track 0 (default-transpose))")
                .expect("attach default process accumulator");
            let chain = state.track_process_chain(0).expect("track 0 process chain");
            assert_eq!(chain.slots.len(), 1);
            assert_eq!(chain.slots[0].class_name, "default-transpose");
            assert!(
                chain.slots[0].lanes.is_empty(),
                "default attachment should not persist any lane overrides"
            );
        }

        state.transport.playing.store(true, Ordering::Relaxed);
        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<32>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        scheduler
            .process_runtime
            .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = Some(scratch);

        schedule_playing_lookahead(
            &mut scheduler,
            &state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            102_000,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );

        (state, observed_triggers(&queue))
    }

    fn run_with_scheduler_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        std::thread::Builder::new()
            .name("scheduler-process-accumulator-harness".to_string())
            .stack_size(super::SCHEDULER_THREAD_STACK_SIZE)
            .spawn(f)
            .expect("spawn scheduler process accumulator harness")
            .join()
            .expect("scheduler process accumulator harness panicked")
    }

    fn project_performance_cascade_fixture(
        cache_enabled: bool,
    ) -> (
        Arc<SequencerState>,
        Option<lisp_host::ScratchControlRuntime>,
        crate::process::ProcessRuntime,
    ) {
        const TRACKS: usize = 4;
        let state = Arc::new(SequencerState::new(
            TRACKS,
            (0..TRACKS).map(|_| default_empty_effect_chain()).collect(),
        ));
        for track in 0..TRACKS {
            state.pattern.track_params[track].set_num_steps(16);
            for step in 0..16 {
                state.pattern.patterns[track].set_step_active(step, true);
            }
        }

        let mut scratch = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            (0..TRACKS).map(|_| Vec::new()).collect(),
            (0..TRACKS)
                .map(|_| EffectDescriptor::builtin_sampler())
                .collect(),
            0,
            0,
        );
        let script_path = crate::app_paths::app_paths().scripts_dir().join("processes/process-project-performance-lanes-demo.lisp");
        let source = std::fs::read_to_string(&script_path)
            .expect("read project process performance lanes demo");
        scratch
            .eval_source_at_path(script_path, &source)
            .expect("evaluate project process performance lanes demo");
        scratch.set_process_run_cache_enabled(cache_enabled);

        let mut process_runtime = crate::process::ProcessRuntime::default();
        process_runtime.sync_authoring(scratch.process_authoring_snapshot(), 0.0);
        (state, Some(scratch), process_runtime)
    }

    fn run_project_performance_cascade_pass(
        state: &SequencerState,
        scratch: &mut Option<lisp_host::ScratchControlRuntime>,
        process_runtime: &mut crate::process::ProcessRuntime,
        cycle: u64,
    ) -> usize {
        let mut invocation_count = 0;
        for step in 0..16 {
            for track in 0..4 {
                let chain = state
                    .composed_track_process_chain(track)
                    .expect("composed project process chain");
                for slot in &chain.slots {
                    let Some(invocation) = process_runtime.step_process_invocation(
                        slot,
                        crate::process::ProcessStepRunContext {
                            track,
                            step,
                            cycle,
                            beat: cycle as f64 * 4.0 + step as f64 * 0.25,
                            sample_time: cycle * 96_000 + step as u64 * 6_000,
                            step_beats: 0.25,
                            resolved: test_resolved_step(),
                            note: 0.0,
                            event: Value::Nil,
                            fire_seed: None,
                            after_reset: false,
                            delay_offset_steps: 0.0,
                        },
                    ) else {
                        continue;
                    };
                    invocation_count += 1;
                    assert!(invoke_process_cascade(
                        scratch,
                        process_runtime,
                        invocation,
                        false,
                        |_, _, _, _| {},
                    ));
                }
            }
        }
        invocation_count
    }

    fn profile_project_performance_cascade(cache_enabled: bool) -> (Duration, usize) {
        let (state, mut scratch, mut process_runtime) =
            project_performance_cascade_fixture(cache_enabled);
        let warmup_invocations =
            run_project_performance_cascade_pass(&state, &mut scratch, &mut process_runtime, 0);
        let started = Instant::now();
        let measured_invocations =
            run_project_performance_cascade_pass(&state, &mut scratch, &mut process_runtime, 1);
        assert_eq!(warmup_invocations, measured_invocations);
        (started.elapsed(), measured_invocations)
    }

    #[test]
    #[ignore = "eseq-4tl: manual release-mode performance profile"]
    fn profile_invoke_process_cascade_project_performance_lanes() {
        let (uncached, uncached_invocations) = profile_project_performance_cascade(false);
        let (cached, cached_invocations) = profile_project_performance_cascade(true);
        assert_eq!(uncached_invocations, 128);
        assert_eq!(cached_invocations, uncached_invocations);
        let speedup = uncached.as_secs_f64() / cached.as_secs_f64();
        eprintln!(
            "invoke_process_cascade profile: invocations={} uncached={:?} cached={:?} speedup={:.2}x",
            cached_invocations, uncached, cached, speedup
        );
        assert!(
            speedup >= 10.0,
            "expected at least 10x invoke_process_cascade speedup, measured {speedup:.2}x"
        );
    }

    fn schedule_process_fixture(
        state: &Arc<SequencerState>,
        scratch: lisp_host::ScratchControlRuntime,
    ) -> Vec<ScheduledEventKind> {
        state.transport.playing.store(true, Ordering::Relaxed);
        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<64>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        scheduler
            .process_runtime
            .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = Some(scratch);

        schedule_playing_lookahead(
            &mut scheduler,
            state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            24_000,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );

        let mut events = Vec::new();
        while let Some(event) = queue.pop_owned() {
            events.push(event.kind);
        }
        events
    }

    fn schedule_process_observed_fixture(
        state: &Arc<SequencerState>,
        scratch: lisp_host::ScratchControlRuntime,
        lookahead_target_samples: u64,
    ) -> Vec<ObservedTrigger> {
        schedule_process_observed_fixture_with(state, scratch, lookahead_target_samples, |_| {})
            .0
    }

    /// Like `schedule_process_observed_fixture`, but hands the scheduler
    /// back so a test can drive a second pass (a transport restart).
    fn schedule_process_observed_fixture_with(
        state: &Arc<SequencerState>,
        scratch: lisp_host::ScratchControlRuntime,
        lookahead_target_samples: u64,
        before_second_pass: impl FnOnce(&mut SchedulerLookaheadState),
    ) -> (Vec<ObservedTrigger>, Vec<ObservedTrigger>) {
        state.transport.playing.store(true, Ordering::Relaxed);
        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<64>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        scheduler
            .process_runtime
            .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = Some(scratch);

        schedule_playing_lookahead(
            &mut scheduler,
            state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            lookahead_target_samples,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );
        let first = observed_triggers(&queue);

        // Second pass from sample 0 again, as the worker does after a
        // stop→play transition (queue cleared, clock reset).
        queue.clear();
        scheduler.clock.reset();
        before_second_pass(&mut scheduler);
        schedule_playing_lookahead(
            &mut scheduler,
            state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            lookahead_target_samples,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );
        (first, observed_triggers(&queue))
    }

    fn first_resolved_trigger(events: &[ScheduledEventKind]) -> &ScheduledEventKind {
        events
            .iter()
            .find(|event| matches!(event, ScheduledEventKind::ResolvedTrigger { .. }))
            .expect("resolved trigger event")
    }

    #[test]
    fn scheduler_process_accumulator_folds_sparse_lane_into_transpose() {
        let (_state, events) = run_with_scheduler_stack(run_sparse_process_accumulator_fixture);
        let transposes = events
            .iter()
            .take(8)
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        assert_eq!(transposes, vec![0.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 2.0]);
    }

    #[test]
    fn scheduler_project_layer_runs_on_every_track_with_independent_state() {
        let events = run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                2,
                vec![default_empty_effect_chain(), default_empty_effect_chain()],
            ));
            for track in 0..2 {
                state.pattern.track_params[track].set_num_steps(8);
                for step in 0..8 {
                    state.pattern.patterns[track].set_step_active(step, true);
                }
            }

            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(), Vec::new()],
                vec![
                    EffectDescriptor::builtin_sampler(),
                    EffectDescriptor::builtin_sampler(),
                ],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process count-up
                      :target (step-param :transpose)
                      :state ((acc 0))
                      :run (do
                        (set! acc (+ acc 1))
                        (target-add! acc)))

                    (def-accumulator sparse-transpose
                      :target (step-param :transpose)
                      :amount (amount :lane true :default 0)
                      :range (-128 128)
                      :mode :clip)

                    (processes :project (count-up))
                    (processes :track 1
                      (sparse-transpose :amount (lane 10 0 0 0 0 0 0 0)))
                    "#,
                )
                .expect("attach project layer and track chain");

            let project_chain = state.project_process_chain();
            assert_eq!(project_chain.slots.len(), 1);
            assert!(project_chain.slots[0].project_layer);

            schedule_process_observed_fixture(&state, scratch, 102_000)
        });

        let track_transposes = |track: usize| {
            events
                .iter()
                .filter(|event| event.track == track)
                .take(8)
                .map(|event| event.transpose)
                .collect::<Vec<_>>()
        };
        // The project counter runs on both tracks with independent state:
        // shared configuration, per-(instance, track) runtime state. A shared
        // state cell would interleave to 1..16 across the two tracks.
        assert_eq!(
            track_transposes(0),
            vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0],
            "track 0 runs its own copy of the project counter"
        );
        // Track 1 composes its own chain after the project layer: the sparse
        // accumulator holds +10 from step 0 onward on top of the counter.
        assert_eq!(
            track_transposes(1),
            vec![11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0],
            "track 1 = project counter + its own accumulator"
        );
    }

    /// The default lane layer (docs/default-process-lanes-spec.md) as a
    /// project chain on a single 8-step track, with the builtin library
    /// evaluated so every `lane-*` class exists.
    fn default_lanes_fixture(
        edit: impl FnOnce(&mut crate::process::TrackProcessChain),
    ) -> Vec<ObservedTrigger> {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.track_params[0].set_num_steps(8);
        for step in 0..8 {
            state.pattern.patterns[0].set_step_active(step, true);
        }
        let mut scratch = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new()],
            vec![EffectDescriptor::builtin_sampler()],
            0,
            0,
        );
        scratch
            .eval(&lisp_host::load_process_library_source())
            .expect("builtin process library");
        let mut chain = crate::process::default_project_layer();
        edit(&mut chain);
        assert!(state.set_project_process_chain(chain));
        schedule_process_observed_fixture(&state, scratch, 102_000)
    }

    fn default_lane_slot_mut<'a>(
        chain: &'a mut crate::process::TrackProcessChain,
        name: &str,
    ) -> &'a mut crate::process::TrackProcessSlot {
        chain
            .slots
            .iter_mut()
            .find(|slot| slot.instance_name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("default lane {name}"))
    }

    fn lane(values: &[f32]) -> crate::process::ProcessLane {
        crate::process::ProcessLane {
            values: values.to_vec(),
        }
    }

    #[test]
    fn scheduler_default_lanes_tacc_accumulates_shared_reset_and_prob_vetoes() {
        let events = run_with_scheduler_stack(|| {
            default_lanes_fixture(|chain| {
                default_lane_slot_mut(chain, "tacc")
                    .lanes
                    .insert("amount".to_string(), lane(&[1.0; 8]));
                // The shared reset lane clears tacc through its wired `a`
                // port before step 4 plays, so the ramp restarts there.
                default_lane_slot_mut(chain, "reset")
                    .lanes
                    .insert("reset".to_string(), lane(&[0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0]));
                // prob 0 on step 3 vetoes that step; the accumulator behind
                // it still advances (state moves under a masked trig).
                default_lane_slot_mut(chain, "prob")
                    .lanes
                    .insert("prob".to_string(), lane(&[1.0, 1.0, 1.0, 0.0, 1.0, 1.0, 1.0, 1.0]));
            })
        });
        let transposes = events
            .iter()
            .take(7)
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        assert_eq!(
            transposes,
            vec![1.0, 2.0, 3.0, 1.0, 2.0, 3.0, 4.0],
            "step 3 vetoed, reset before step 4"
        );
    }

    /// Bind `from`'s `wire` port to `to`'s inlet, both default project lanes.
    fn wire_default_lane(
        chain: &mut crate::process::TrackProcessChain,
        from: &str,
        to: &str,
        inlet: &str,
    ) {
        let target = {
            let slot = default_lane_slot_mut(chain, to);
            crate::process::ParamTarget::ProcessInlet {
                process: slot.class_name.clone(),
                inlet: inlet.to_string(),
                instance_id: Some(slot.instance_id),
            }
        };
        default_lane_slot_mut(chain, from)
            .bindings
            .insert("wire".to_string(), Some(target));
    }

    fn trigger_sample_times(events: &[ObservedTrigger]) -> Vec<u64> {
        events.iter().map(|event| event.sample_time).collect()
    }

    #[test]
    fn scheduler_default_lanes_count_cmp_veto_silences_from_a_threshold() {
        let events = run_with_scheduler_stack(|| {
            default_lanes_fixture(|chain| {
                // count runs 1..8 then wraps to 0; cmp A sends 1 once the
                // count reaches 3 and veto silences those steps. All three
                // land on the same fire because the logic lanes sit after
                // every generator in the chain.
                default_lane_slot_mut(chain, "count")
                    .lanes
                    .insert("step".to_string(), lane(&[1.0; 8]));
                wire_default_lane(chain, "count", "cmp A", "a");
                let cmp = default_lane_slot_mut(chain, "cmp A");
                cmp.inlets
                    .insert("op".to_string(), crate::process::ProcessLiteral::Number(2.0)); // >=
                cmp.inlets
                    .insert("value".to_string(), crate::process::ProcessLiteral::Number(3.0));
                wire_default_lane(chain, "cmp A", "veto", "gate");
            })
        });
        // Steps 0-1 (count 1, 2) play; 2-7 are vetoed; the wrap to 0 on
        // step 8 lets 8-10 (count 0, 1, 2) through; step 16 (count 8) is
        // vetoed again.
        assert_eq!(
            trigger_sample_times(&events),
            vec![0, 6_000, 48_000, 54_000, 60_000],
            "count -> cmp A (>= 3) -> veto"
        );
    }

    /// A second cable out of a lane is a fan-out entry on its `wire` port.
    /// count (no lo/hi set, so its source range defaults to 0..1) feeds
    /// cmp A over the primary wire and acc A (pass mode, onto retrig) over
    /// an identity fan-out entry: both must see the raw count on the same
    /// fire, so retrig reads 2 on step 1 rather than a copy clamped to 1.
    #[test]
    fn scheduler_default_lanes_wire_fanout_carries_the_raw_value_to_a_second_reader() {
        let events = run_with_scheduler_stack(|| {
            default_lanes_fixture(|chain| {
                default_lane_slot_mut(chain, "count")
                    .lanes
                    .insert("step".to_string(), lane(&[1.0; 8]));
                wire_default_lane(chain, "count", "cmp A", "a");
                let acc_target = {
                    let acc = default_lane_slot_mut(chain, "acc A");
                    acc.inlets
                        .insert("mode".to_string(), crate::process::ProcessLiteral::Number(1.0));
                    crate::process::ParamTarget::ProcessInlet {
                        process: acc.class_name.clone(),
                        inlet: "amount".to_string(),
                        instance_id: Some(acc.instance_id),
                    }
                };
                default_lane_slot_mut(chain, "count").fanout.insert(
                    "wire".to_string(),
                    vec![crate::process::ProcessPortFanout {
                        target: acc_target,
                        lo: 0.0,
                        hi: 1.0,
                    }],
                );
                let cmp = default_lane_slot_mut(chain, "cmp A");
                cmp.inlets
                    .insert("op".to_string(), crate::process::ProcessLiteral::Number(2.0)); // >=
                cmp.inlets
                    .insert("value".to_string(), crate::process::ProcessLiteral::Number(3.0));
                wire_default_lane(chain, "cmp A", "veto", "gate");
            })
        });
        let observed = events
            .iter()
            .map(|event| (event.sample_time, event.retrig))
            .collect::<Vec<_>>();
        // count 1, 2 play with retrig 1, 2; 3..8 are vetoed; the wrap to 0
        // lets 0, 1, 2 through again on steps 8-10.
        assert_eq!(
            observed,
            vec![(0, 1.0), (6_000, 2.0), (48_000, 0.0), (54_000, 1.0), (60_000, 2.0)],
            "fan-out cable carries the raw count; primary wire vetoes from 3"
        );
    }

    /// count sends only on its high step; cmp A `>= 1` behind it. With hold
    /// 0 a quiet fire compares the painted lane (unpainted = 0), so only the
    /// fires count spoke on are vetoed; with hold 1 the last wired input
    /// (1, then 2) is held and every step is vetoed.
    fn cmp_after_sparse_count_fixture(hold: f64) -> Vec<u64> {
        run_with_scheduler_stack(move || {
            let events = default_lanes_fixture(move |chain| {
                default_lane_slot_mut(chain, "count")
                    .lanes
                    .insert("step".to_string(), lane(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
                wire_default_lane(chain, "count", "cmp A", "a");
                let cmp = default_lane_slot_mut(chain, "cmp A");
                cmp.inlets
                    .insert("op".to_string(), crate::process::ProcessLiteral::Number(2.0)); // >=
                cmp.inlets
                    .insert("value".to_string(), crate::process::ProcessLiteral::Number(1.0));
                cmp.inlets
                    .insert("hold".to_string(), crate::process::ProcessLiteral::Number(hold));
                wire_default_lane(chain, "cmp A", "veto", "gate");
            });
            trigger_sample_times(&events)
        })
    }

    #[test]
    fn scheduler_default_lanes_cmp_compares_the_lane_on_quiet_fires() {
        let expected = (0..17u64)
            .filter(|step| step % 8 != 0)
            .map(|step| step * 6_000)
            .collect::<Vec<_>>();
        assert_eq!(
            cmp_after_sparse_count_fixture(0.0),
            expected,
            "only the steps count spoke on are vetoed; quiet fires compare the lane's 0"
        );
    }

    #[test]
    fn scheduler_default_lanes_cmp_hold_keeps_the_last_wired_input() {
        assert_eq!(
            cmp_after_sparse_count_fixture(1.0),
            Vec::<u64>::new(),
            "hold 1 compares the held input on every fire, so every step is vetoed"
        );
    }

    #[test]
    fn scheduler_default_lanes_roll_lane_loops_the_step_then_releases() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(8);
            for step in 0..8 {
                state.pattern.patterns[0].set_step_active(step, true);
            }
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(&lisp_host::load_process_library_source())
                .expect("builtin process library");
            let mut chain = crate::process::default_project_layer();
            // Step 0 rolls at 1/32 for its own length: one 16th step.
            let roll = default_lane_slot_mut(&mut chain, "roll");
            roll.lanes
                .insert("gate".to_string(), lane(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
            roll.inlets
                .insert("rate".to_string(), crate::process::ProcessLiteral::Number(6.0));
            assert!(state.set_project_process_chain(chain));

            state.transport.playing.store(true, Ordering::Relaxed);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<64>::new();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler
                .process_runtime
                .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut scratch_runtime = Some(scratch);
            // Small blocks: a process roll engages after the chunk whose
            // step fired it, so the block size bounds the engage latency.
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                24_000,
                48_000,
                300,
                24_000.0,
                0,
                false,
                false,
            );
            let mut hits = Vec::new();
            while let Some(event) = queue.pop_owned() {
                if let ScheduledEventKind::ResolvedTrigger { step, .. } = event.kind {
                    hits.push((event.sample_time, step));
                }
            }
            assert_eq!(
                hits,
                vec![(0, 0), (3_000, 0), (6_000, 1), (12_000, 2), (18_000, 3)],
                "step 0 repeats once on the 1/32 grid, then the roll releases on the step boundary"
            );
            assert!(scheduler.roll.process_roll.is_none());
            assert!(
                !state.transport.roll_mode.load(Ordering::Relaxed),
                "auto-armed roll mode is restored on release"
            );
            assert!(!state.transport.sequence_rolling.load(Ordering::Relaxed));
        });
    }

    /// One 8-step track on `timebase` with every step on, the default layer
    /// plus a per-track `length` lane edited by `edit`, scheduled from zero
    /// to `horizon` samples at 120 bpm (24 000 samples per beat). Returns
    /// (sample, step) for every resolved trigger.
    fn length_lane_fixture(
        timebase: Timebase,
        horizon: u64,
        edit: impl FnOnce(&mut crate::process::TrackProcessChain) + Send + 'static,
    ) -> Vec<(u64, usize)> {
        run_with_scheduler_stack(move || {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(8);
            state.pattern.track_params[0].set_timebase(timebase);
            for step in 0..MAX_STEPS {
                state.pattern.patterns[0].set_step_active(step, true);
            }
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(&lisp_host::load_process_library_source())
                .expect("builtin process library");
            let mut chain = crate::process::default_project_layer();
            chain.slots.push(crate::process::TrackProcessSlot {
                instance_id: crate::process::ProcessInstanceId(1 << 40),
                instance_name: Some("length".to_string()),
                class_name: "lane-length".to_string(),
                enabled: true,
                project_layer: true,
                inlets: Default::default(),
                lanes: Default::default(),
                fanout: Default::default(),
                unbound_ports: Default::default(),
                expr_source: None,
                owner_instance: None,
                bindings: Default::default(),
            });
            edit(&mut chain);
            assert!(state.set_project_process_chain(chain));

            state.transport.playing.store(true, Ordering::Relaxed);
            let snapshot = state.publish_scheduler_snapshot();
            let queue = ScheduledEventQueue::<64>::new();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler
                .process_runtime
                .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut scratch_runtime = Some(scratch);
            // Blocks that do not divide the bar, so a length boundary has to
            // split a chunk to land exactly.
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                horizon,
                48_000,
                7_000,
                24_000.0,
                0,
                false,
                false,
            );
            let mut hits = Vec::new();
            while let Some(event) = queue.pop_owned() {
                if let ScheduledEventKind::ResolvedTrigger { step, .. } = event.kind {
                    hits.push((event.sample_time, step));
                }
            }
            hits
        })
    }

    #[test]
    fn scheduler_length_lane_changes_prh_subdivision_each_bar() {
        // count (lo 2, hi 4, +1 on step 0) wired into length: bar 1 plays
        // the authored 8, then 4, 2, 3 steps per bar. Under Prh every cycle
        // is one bar (96 000 samples), so each bar is its own subdivision.
        let hits = length_lane_fixture(Timebase::Polyrhythm, 384_000, |chain| {
            let count = default_lane_slot_mut(chain, "count");
            count
                .lanes
                .insert("step".to_string(), lane(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
            count
                .inlets
                .insert("lo".to_string(), crate::process::ProcessLiteral::Number(2.0));
            count
                .inlets
                .insert("hi".to_string(), crate::process::ProcessLiteral::Number(4.0));
            wire_default_lane(chain, "count", "length", "steps");
        });
        let mut expected: Vec<(u64, usize)> = (0..8).map(|s| (s as u64 * 12_000, s)).collect();
        expected.extend((0..4).map(|s| (96_000 + s as u64 * 24_000, s)));
        expected.extend((0..2).map(|s| (192_000 + s as u64 * 48_000, s)));
        expected.extend((0..3).map(|s| (288_000 + s as u64 * 32_000, s)));
        assert_eq!(hits.len(), expected.len(), "{hits:?}");
        for (hit, want) in hits.iter().zip(&expected) {
            // Thirds of a bar are not exact in f64 beats; the clock fires on
            // the first sample at or past the boundary.
            assert!(
                hit.1 == want.1 && hit.0.abs_diff(want.0) <= 1,
                "{hit:?} vs {want:?} in {hits:?}"
            );
        }
    }

    #[test]
    fn scheduler_length_lane_restarts_a_fixed_timebase_cycle_on_step_zero() {
        // 1/16 steps (6 000 samples). Step 0 asks for 3 steps: the authored
        // 8-step cycle finishes, then the 3-step cycle starts on step 0 at
        // the boundary even though 48 000 is not a multiple of its length.
        let hits = length_lane_fixture(Timebase::Sixteenth, 84_000, |chain| {
            default_lane_slot_mut(chain, "length")
                .lanes
                .insert("steps".to_string(), lane(&[3.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
        });
        let mut expected: Vec<(u64, usize)> = (0..8).map(|s| (s as u64 * 6_000, s)).collect();
        expected.extend((0..6).map(|i| (48_000 + i as u64 * 6_000, i % 3)));
        assert_eq!(hits, expected);
    }

    #[test]
    fn pattern_length_override_rewinds_across_its_boundary_and_clears_on_reset() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.track_params[0].set_num_steps(8);
        state.pattern.track_params[0].set_timebase(Timebase::Polyrhythm);
        state.toggle_play();
        let snapshot = state.publish_scheduler_snapshot();
        let mut clock = SnapshotSequencerClock::new(48_000);
        clock.seek_beats(1.0);
        clock.was_playing = true;
        clock.adopt_track_source(0, &snapshot);

        clock.request_pattern_length(&snapshot, 0, 5, 0.5);
        assert_eq!(clock.next_pattern_length_boundary(1), Some(4.0), "end of the bar");
        clock.apply_due_pattern_lengths(&snapshot);
        assert_eq!(clock.pattern_length_override(0), None, "not due before the bar line");

        clock.seek_beats(4.0);
        clock.apply_due_pattern_lengths(&snapshot);
        assert_eq!(clock.pattern_length_override(0), Some(5));
        assert_eq!(clock.pattern_length_marker(0), Some(5));
        let patched = clock.patch_pattern_lengths(&snapshot).expect("patched snapshot");
        assert_eq!(patched.tracks[0].params.num_steps, 5);
        assert!(
            Arc::ptr_eq(
                &patched.tracks[0],
                &clock.patch_pattern_lengths(&snapshot).unwrap().tracks[0]
            ),
            "the patched track is cached per source"
        );

        // A re-seek back into the old bar replays it at the old length and
        // re-arms the change at the same bar line.
        clock.seek_beats(4.5);
        clock.seek_to_rendered_position(&snapshot, 0, 24_000);
        assert!((clock.total_beats - 3.5).abs() < 1.0e-9);
        assert_eq!(clock.pattern_length_override(0), None);
        assert_eq!(clock.pattern_length_marker(0), None, "marker rewinds too");
        assert_eq!(clock.next_pattern_length_boundary(1), Some(4.0));

        // Asking for the authored length installs no override but still
        // marks the step for the grid.
        clock.seek_beats(4.0);
        clock.request_pattern_length(&snapshot, 0, 8, 4.0);
        clock.seek_beats(8.0);
        clock.apply_due_pattern_lengths(&snapshot);
        assert_eq!(clock.pattern_length_override(0), None);
        assert_eq!(clock.pattern_length_marker(0), Some(8));

        clock.reset();
        assert_eq!(clock.next_pattern_length_boundary(1), None, "stop drops it");
        assert!(clock.patch_pattern_lengths(&snapshot).is_none());
    }

    #[test]
    fn process_roll_engages_once_arms_roll_mode_and_releases_on_its_deadline() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.track_params[0].set_num_steps(8);
        state.toggle_play();
        let snapshot = state.publish_scheduler_snapshot();
        let mut clock = SnapshotSequencerClock::new(48_000);
        clock.seek_beats(0.9);
        clock.was_playing = true;
        let mut roll = RollState::new();
        let request = super::roll::PendingProcessRoll {
            beat: 0.75,
            length_beats: 0.25,
            grid_beats: 0.125,
        };

        assert!(roll.engage_process_roll(request, &mut clock, &snapshot, &state));
        assert_eq!(
            roll.window_start[0],
            Some(0.75),
            "anchored on the firing step, not the 0.9 frontier"
        );
        assert!(state.transport.roll_mode.load(Ordering::Relaxed), "auto-armed");
        assert!(state.transport.sequence_rolling.load(Ordering::Relaxed));
        assert!((roll.active_grid_beats(&state) - 0.125).abs() < 1.0e-9);
        assert!(
            !roll.engage_process_roll(
                super::roll::PendingProcessRoll { beat: 0.875, ..request },
                &mut clock,
                &snapshot,
                &state
            ),
            "a running roll ignores retriggers"
        );
        assert!(!roll.release_process_roll_if_due(0.99, &state));
        assert!(roll.release_process_roll_if_due(1.0, &state));
        assert!(roll.process_roll.is_none());
        assert!(roll.window_start.iter().all(Option::is_none));
        assert!(
            !state.transport.roll_mode.load(Ordering::Relaxed),
            "roll mode restored to off"
        );
        assert!(!state.transport.sequence_rolling.load(Ordering::Relaxed));
        assert!(
            (roll.active_grid_beats(&state) - Timebase::Sixteenth.step_beats(MAX_STEPS)).abs()
                < 1.0e-9,
            "grid falls back to the transport rate"
        );

        // Roll mode the user armed stays armed after ClearAll cancels the
        // process roll.
        state.transport.roll_mode.store(true, Ordering::Relaxed);
        assert!(roll.engage_process_roll(request, &mut clock, &snapshot, &state));
        roll.cancel_process_roll_for_commands(&[RollCommand::ClearAll], &state);
        assert!(roll.process_roll.is_none());
        assert!(state.transport.roll_mode.load(Ordering::Relaxed));
        assert!(!state.transport.sequence_rolling.load(Ordering::Relaxed));

        // A manual MIDI start can arrive after the scheduler drained commands
        // but before this process roll reaches its deadline. Releasing the
        // process must preserve that new owner's published held state.
        assert!(roll.engage_process_roll(request, &mut clock, &snapshot, &state));
        let source = crate::sequencer::SequenceRollSource::MidiNote { port: 0, channel: 0, note: 27 };
        state.set_sequence_roll_held(source.clone(), true);
        assert!(roll.release_process_roll_if_due(1.0, &state));
        assert!(state.transport.sequence_rolling.load(Ordering::Acquire));
        roll.apply_commands_with_clock(&state.drain_roll_commands(), &mut clock, &snapshot);
        assert!(roll.sequence_rolling());
        state.set_sequence_roll_held(source, false);
        roll.apply_commands_with_clock(&state.drain_roll_commands(), &mut clock, &snapshot);
        assert!(!roll.sequence_rolling());
    }

    fn tacc_ramp_restart_fixture(
        before_second_pass: impl FnOnce(&mut SchedulerLookaheadState) + Send + 'static,
    ) -> (Vec<f32>, Vec<f32>) {
        run_with_scheduler_stack(move || {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(8);
            for step in 0..8 {
                state.pattern.patterns[0].set_step_active(step, true);
            }
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(&lisp_host::load_process_library_source())
                .expect("builtin process library");
            let mut chain = crate::process::default_project_layer();
            default_lane_slot_mut(&mut chain, "tacc")
                .lanes
                .insert("amount".to_string(), lane(&[1.0; 8]));
            assert!(state.set_project_process_chain(chain));
            let (first, second) =
                schedule_process_observed_fixture_with(&state, scratch, 51_000, before_second_pass);
            let ramp = |events: &[ObservedTrigger]| {
                events.iter().take(4).map(|event| event.transpose).collect::<Vec<_>>()
            };
            (ramp(&first), ramp(&second))
        })
    }

    #[test]
    fn scheduler_play_from_stopped_restarts_lane_accumulators() {
        // Without the reset the ramp carries on from where it stopped —
        // the bug: accumulators survived Stop/Play.
        let (first, carried) = tacc_ramp_restart_fixture(|_| {});
        assert_eq!(first, vec![1.0, 2.0, 3.0, 4.0]);
        assert!(
            carried[0] > 4.0 && carried[1] == carried[0] + 1.0,
            "state cells persist across passes: {carried:?}"
        );

        // What the worker now does on the stop→play transition.
        let (_, restarted) = tacc_ramp_restart_fixture(|scheduler| {
            scheduler.process_runtime.reset_step_process_states();
        });
        assert_eq!(restarted, vec![1.0, 2.0, 3.0, 4.0], "Play from stopped restarts at 0");
    }

    #[test]
    fn scheduler_default_lanes_fanout_rescales_count_into_duration() {
        let events = run_with_scheduler_stack(|| {
            default_lanes_fixture(|chain| {
                default_lane_slot_mut(chain, "tacc").enabled = false;
                let count = default_lane_slot_mut(chain, "count");
                count.lanes.insert("step".to_string(), lane(&[1.0; 8]));
                count
                    .inlets
                    .insert("lo".to_string(), crate::process::ProcessLiteral::Number(0.0));
                count
                    .inlets
                    .insert("hi".to_string(), crate::process::ProcessLiteral::Number(4.0));
                // count 0..4 → transpose raw (primary), duration 0.1..0.5 (fan-out).
                count.bindings.insert(
                    "out".to_string(),
                    Some(crate::process::ParamTarget::StepParam {
                        param: "transpose".to_string(),
                    }),
                );
                count.fanout.insert(
                    "out".to_string(),
                    vec![crate::process::ProcessPortFanout {
                        target: crate::process::ParamTarget::StepParam {
                            param: "duration".to_string(),
                        },
                        lo: 0.1,
                        hi: 0.5,
                    }],
                );
            })
        });
        let pairs = events
            .iter()
            .take(4)
            .map(|event| (event.transpose, event.duration))
            .collect::<Vec<(f32, f32)>>();
        let expected = [1.0f32, 2.0, 3.0, 4.0]
            .iter()
            .map(|count| (*count, 0.1 + (count / 4.0) * 0.4))
            .collect::<Vec<(f32, f32)>>();
        for ((transpose, duration), (want_t, want_d)) in pairs.iter().zip(expected.iter()) {
            assert_eq!(transpose, want_t);
            assert!((duration - want_d).abs() < 1e-5, "duration {duration} vs {want_d}");
        }
    }

    #[test]
    fn scheduler_disconnected_port_writes_nothing_but_fanout_still_runs() {
        // Same setup as the fan-out test, but `out` is disconnected: the
        // primary transpose write must stop while the duration fan-out row
        // keeps rescaling. The disconnect also has to beat the hint path,
        // so the binding is dropped the way `unbind_process_port` does.
        let events = run_with_scheduler_stack(|| {
            default_lanes_fixture(|chain| {
                default_lane_slot_mut(chain, "tacc").enabled = false;
                let count = default_lane_slot_mut(chain, "count");
                count.lanes.insert("step".to_string(), lane(&[1.0; 8]));
                count
                    .inlets
                    .insert("lo".to_string(), crate::process::ProcessLiteral::Number(0.0));
                count
                    .inlets
                    .insert("hi".to_string(), crate::process::ProcessLiteral::Number(4.0));
                count.bindings.remove("out");
                count.unbound_ports.insert("out".to_string());
                count.fanout.insert(
                    "out".to_string(),
                    vec![crate::process::ProcessPortFanout {
                        target: crate::process::ParamTarget::StepParam {
                            param: "duration".to_string(),
                        },
                        lo: 0.1,
                        hi: 0.5,
                    }],
                );
            })
        });
        let expected = [1.0f32, 2.0, 3.0, 4.0]
            .iter()
            .map(|count| 0.1 + (count / 4.0) * 0.4)
            .collect::<Vec<f32>>();
        for (event, want_d) in events.iter().take(4).zip(expected.iter()) {
            assert_eq!(event.transpose, 0.0, "disconnected port must not write");
            assert!((event.duration - want_d).abs() < 1e-5, "duration {} vs {want_d}", event.duration);
        }
    }

    #[test]
    fn scheduler_default_lanes_are_inert_on_a_fresh_layer() {
        // A fresh project: default layer installed, every lane untouched.
        // Nothing may move: transpose stays 0 and retrig/rate keep their
        // step defaults across two full cycles (the accumulators' `amount`
        // lanes default to 0, so their state must stay 0).
        let events = run_with_scheduler_stack(|| default_lanes_fixture(|_| {}));
        assert!(events.len() >= 16, "two cycles of 8 steps, got {}", events.len());
        for event in events.iter().take(16) {
            assert_eq!(event.transpose, 0.0);
            assert_eq!(event.retrig, StepParam::Retrig.default_value());
            assert_eq!(event.retrig_rate, StepParam::RetrigRate.default_value());
        }
    }

    /// Two 8-step tracks with the default lane layer; track 1 is the grab
    /// source. `edit_state` paints the patterns, `edit_chain` the lanes.
    /// Returns track 0's first eight triggers in time order.
    fn grab_lanes_fixture(
        edit_state: impl FnOnce(&SequencerState),
        edit_chain: impl FnOnce(&mut crate::process::TrackProcessChain),
    ) -> Vec<ObservedTrigger> {
        let state = Arc::new(SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        for track in 0..2 {
            state.pattern.track_params[track].set_num_steps(8);
            for step in 0..8 {
                state.pattern.patterns[track].set_step_active(step, true);
            }
        }
        edit_state(&state);
        let mut scratch = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new(), Vec::new()],
            vec![
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
            ],
            0,
            0,
        );
        scratch
            .eval(&lisp_host::load_process_library_source())
            .expect("builtin process library");
        let mut chain = crate::process::default_project_layer();
        {
            let grab = default_lane_slot_mut(&mut chain, "grab");
            grab.inlets.insert(
                "source".to_string(),
                crate::process::ProcessLiteral::Number(1.0),
            );
        }
        edit_chain(&mut chain);
        assert!(state.set_project_process_chain(chain));
        let mut events = schedule_process_observed_fixture(&state, scratch, 102_000)
            .into_iter()
            .filter(|event| event.track == 0)
            .collect::<Vec<_>>();
        events.sort_by_key(|event| event.sample_time);
        events.truncate(8);
        events
    }

    fn paint_transposes(state: &SequencerState, track: usize, values: &[f32]) {
        for (step, value) in values.iter().enumerate() {
            state.pattern.step_data[track].set(step, StepParam::Transpose, *value);
        }
    }

    const SOURCE_SCALE: [f32; 8] = [0.0, 2.0, 4.0, 5.0, 7.0, 9.0, 11.0, 12.0];

    /// The Cirklon manual's "A Quick Grab": a flat pattern grabbing the note
    /// of a rising scale on steps 1, 5, ... plays the scale's note on exactly
    /// those steps, the same tick the source steps onto it, although the
    /// grabbing track (0) comes before its source (1): the listening order
    /// schedules the source first. tacc ramps on both tracks (the project
    /// layer is shared): a note grab replaces the authored pitch and keeps
    /// this track's accumulator on top, and the note it takes is the one the
    /// source plays, with the source's own tacc in it (the Cirklon's nte+A).
    #[test]
    fn scheduler_default_lanes_grab_replaces_the_note_from_the_source_step_same_tick() {
        let events = run_with_scheduler_stack(|| {
            grab_lanes_fixture(
                |state| paint_transposes(state, 1, &SOURCE_SCALE),
                |chain| {
                    default_lane_slot_mut(chain, "grab").lanes.insert(
                        "grab".to_string(),
                        lane(&[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0]),
                    );
                    default_lane_slot_mut(chain, "tacc")
                        .lanes
                        .insert("amount".to_string(), lane(&[1.0; 8]));
                },
            )
        });
        let transposes = events
            .iter()
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        assert_eq!(
            transposes,
            vec![2.0, 2.0, 3.0, 4.0, 17.0, 6.0, 7.0, 8.0],
            "step 0 grabs the source's 0 + 1, step 4 its 7 + 5, each over this track's ramp"
        );
    }

    /// A chord step on the grabbing track moves as a block: the write is a
    /// transpose delta that lands the chord's base note (3) on the source's
    /// (7), so the resolved transpose is 4 and the chord sounds 3 + 4 = 7.
    /// A chord step on the source grabs its base note, not its trn p-lock.
    #[test]
    fn scheduler_default_lanes_grab_moves_chords_by_their_base_note() {
        let events = run_with_scheduler_stack(|| {
            grab_lanes_fixture(
                |state| {
                    paint_transposes(state, 1, &SOURCE_SCALE);
                    state.pattern.chord_data[0].add_note(4, 3.0);
                    state.pattern.chord_data[0].add_note(4, 7.0);
                    // Source step 6 has chord data (base 24) under a trn of 11:
                    // the chord base is what a note grab copies.
                    state.pattern.chord_data[1].add_note(6, 24.0);
                    state.pattern.chord_data[1].add_note(6, 28.0);
                },
                |chain| {
                    default_lane_slot_mut(chain, "grab").lanes.insert(
                        "grab".to_string(),
                        lane(&[0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0]),
                    );
                },
            )
        });
        let transposes = events
            .iter()
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        assert_eq!(
            transposes,
            vec![0.0, 0.0, 0.0, 0.0, 4.0, 0.0, 24.0, 0.0],
            "chord grabber: 7 - 3 = +4; chord source: base note 24, not trn 11"
        );
    }

    /// `value` picks the row: dur copies the source step's duration p-lock
    /// and leaves the note alone.
    #[test]
    fn scheduler_default_lanes_grab_value_picks_duration() {
        let events = run_with_scheduler_stack(|| {
            grab_lanes_fixture(
                |state| {
                    paint_transposes(state, 1, &SOURCE_SCALE);
                    state.pattern.step_data[1].set(4, StepParam::Duration, 3.0);
                },
                |chain| {
                    let grab = default_lane_slot_mut(chain, "grab");
                    grab.lanes.insert(
                        "grab".to_string(),
                        lane(&[0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0]),
                    );
                    grab.inlets.insert(
                        "value".to_string(),
                        crate::process::ProcessLiteral::Number(2.0),
                    );
                },
            )
        });
        let default_duration = StepParam::Duration.default_value();
        let durations = events
            .iter()
            .map(|event| event.duration)
            .collect::<Vec<_>>();
        assert_eq!(
            durations,
            vec![
                default_duration,
                default_duration,
                default_duration,
                default_duration,
                3.0,
                default_duration,
                default_duration,
                default_duration
            ]
        );
        assert!(
            events.iter().all(|event| event.transpose == 0.0),
            "a dur grab never touches the note"
        );
    }

    /// The manual's "Transpose By Events" table: a flat C4 pattern with
    /// "xpose by trk 2" on steps 1, 5, 9, 13 plays C4, G4, D5, A5 against
    /// the rising scale, i.e. its own note plus the source's note from the
    /// root (the Cirklon's "from middle C"). Here step 4 also carries its
    /// own trn of +3, which the transpose adds to rather than replaces.
    #[test]
    fn scheduler_default_lanes_xpose_adds_the_source_step_note_to_the_transpose() {
        let events = run_with_scheduler_stack(|| {
            grab_lanes_fixture(
                |state| {
                    paint_transposes(state, 1, &SOURCE_SCALE);
                    state.pattern.step_data[0].set(4, StepParam::Transpose, 3.0);
                },
                |chain| {
                    let xpose = default_lane_slot_mut(chain, "xpose");
                    xpose.inlets.insert(
                        "source".to_string(),
                        crate::process::ProcessLiteral::Number(1.0),
                    );
                    xpose.lanes.insert(
                        "gate".to_string(),
                        lane(&[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0]),
                    );
                },
            )
        });
        let transposes = events
            .iter()
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        assert_eq!(
            transposes,
            vec![0.0, 0.0, 0.0, 0.0, 10.0, 0.0, 0.0, 0.0],
            "step 0: own 0 + source 0; step 4: own 3 + source 7"
        );
    }

    /// The manual's timebase example: a source stepping four times slower
    /// holds each step for four of the grabber's, so grabbing on every step
    /// plays the grabber's pattern through under each source note in turn.
    #[test]
    fn scheduler_default_lanes_grab_holds_a_slow_source_step_until_it_moves() {
        let events = run_with_scheduler_stack(|| {
            grab_lanes_fixture(
                |state| {
                    paint_transposes(state, 1, &[2.0, 9.0, 4.0, 4.0, 4.0, 4.0, 4.0, 4.0]);
                    state.pattern.track_params[1].set_timebase(crate::sequencer::Timebase::Quarter);
                },
                |chain| {
                    default_lane_slot_mut(chain, "grab")
                        .lanes
                        .insert("grab".to_string(), lane(&[1.0; 8]));
                },
            )
        });
        let transposes = events
            .iter()
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        assert_eq!(transposes, vec![2.0, 2.0, 2.0, 2.0, 9.0, 9.0, 9.0, 9.0]);
    }

    // ── Bar transpose (Cirklon P3 bar XPOSE, eseq-m14x) ──────────────────

    /// One trigger as the bar-transpose tests read it: the resolved
    /// transpose plus the chord payload, which `ObservedTrigger` does not
    /// carry.
    #[derive(Clone, Debug)]
    struct BarTrigger {
        track: usize,
        sample_time: u64,
        transpose: f32,
        chord: Vec<f32>,
        chord_step_transpose: f32,
    }

    /// `tracks` 32-step tracks (two 16-step bars) with every step active.
    /// `edit_state` paints patterns and bar transposes; `edit_chain` edits
    /// the default project layer (skipped, with no scratch runtime at all,
    /// when it is `None` — the pure-playback path). Returns every resolved
    /// trigger in time order.
    fn bar_transpose_fixture(
        tracks: usize,
        edit_state: impl FnOnce(&SequencerState),
        edit_chain: Option<Box<dyn FnOnce(&mut crate::process::TrackProcessChain)>>,
        scene_slots: Option<crate::sequencer::SceneSlotStore>,
    ) -> Vec<BarTrigger> {
        const STEPS: usize = 32;
        let state = Arc::new(SequencerState::new(
            tracks,
            (0..tracks).map(|_| default_empty_effect_chain()).collect(),
        ));
        for track in 0..tracks {
            state.pattern.track_params[track].set_num_steps(STEPS);
            for step in 0..STEPS {
                state.pattern.patterns[track].set_step_active(step, true);
            }
        }
        edit_state(&state);

        let mut scratch_runtime = None;
        if let Some(edit_chain) = edit_chain {
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                (0..tracks).map(|_| Vec::new()).collect(),
                (0..tracks)
                    .map(|_| EffectDescriptor::builtin_sampler())
                    .collect(),
                0,
                0,
            );
            scratch
                .eval(&lisp_host::load_process_library_source())
                .expect("builtin process library");
            let mut chain = crate::process::default_project_layer();
            edit_chain(&mut chain);
            assert!(state.set_project_process_chain(chain));
            scratch_runtime = Some(scratch);
        }

        state.transport.playing.store(true, Ordering::Relaxed);
        let published = state.publish_scheduler_snapshot();
        let snapshot = match scene_slots {
            Some(slots) => {
                let mut snapshot = (*published).clone();
                snapshot.transport.current_pattern = 0;
                snapshot.scene_slot_table = Arc::new(vec![Arc::new(slots)]);
                Arc::new(snapshot)
            }
            None => published,
        };
        let queue = ScheduledEventQueue::<256>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        if let Some(scratch) = scratch_runtime.as_ref() {
            scheduler
                .process_runtime
                .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
        }
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        // 32 sixteenth steps at 6_000 samples each is one full cycle.
        schedule_playing_lookahead(
            &mut scheduler,
            &state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            192_000,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );

        let mut out = Vec::new();
        while let Some(event) = queue.pop_owned() {
            if let ScheduledEventKind::ResolvedTrigger {
                track,
                resolved,
                chord,
                ..
            } = event.kind
            {
                out.push(BarTrigger {
                    track,
                    sample_time: event.sample_time,
                    transpose: resolved.transpose,
                    chord: chord.notes[..chord.count].to_vec(),
                    chord_step_transpose: chord.step_transpose,
                });
            }
        }
        out.sort_by_key(|event| (event.sample_time, event.track));
        out
    }

    fn track_transposes(events: &[BarTrigger], track: usize) -> Vec<f32> {
        events
            .iter()
            .filter(|event| event.track == track)
            .map(|event| event.transpose)
            .collect()
    }

    /// The Cirklon P3 bar value (manual 3-14): one XPOSE per 16-step bar,
    /// applied to every note that bar plays. A chord step in the transposed
    /// bar moves as a block — the notes keep their intervals because
    /// playback adds `resolved.transpose - step_transpose` to each.
    #[test]
    fn scheduler_bar_transpose_moves_every_note_in_its_bar_and_keeps_chords_intact() {
        let events = run_with_scheduler_stack(|| {
            bar_transpose_fixture(
                1,
                |state| {
                    state.set_bar_transpose(0, 1, 7.0);
                    for note in [0.0, 4.0, 7.0] {
                        state.pattern.chord_data[0].add_note(20, note);
                    }
                },
                None,
                None,
            )
        });
        let transposes = track_transposes(&events, 0);
        assert_eq!(transposes.len(), 32, "one cycle of 32 steps");
        assert!(
            transposes[..16].iter().all(|value| *value == 0.0),
            "bar 0 is untransposed: {transposes:?}"
        );
        assert!(
            transposes[16..].iter().all(|value| *value == 7.0),
            "bar 1 plays +7: {transposes:?}"
        );
        let chord_step = events
            .iter()
            .filter(|event| event.track == 0)
            .nth(20)
            .expect("step 20");
        assert_eq!(chord_step.chord, vec![0.0, 4.0, 7.0], "intervals intact");
        assert_eq!(chord_step.chord_step_transpose, 0.0);
        // Playback sounds each chord note at note + (resolved - step), so
        // the whole chord lands seven semitones up.
        assert_eq!(chord_step.transpose, 7.0);
    }

    /// The bar value is not a replacement: a track accumulator's ramp and
    /// the bar transpose sum, and the accumulator sees the transposed note
    /// because the bar value lands before the process chain runs.
    #[test]
    fn scheduler_bar_transpose_sums_with_a_track_accumulator() {
        let events = run_with_scheduler_stack(|| {
            bar_transpose_fixture(
                1,
                |state| state.set_bar_transpose(0, 1, 7.0),
                Some(Box::new(|chain: &mut crate::process::TrackProcessChain| {
                    default_lane_slot_mut(chain, "tacc")
                        .lanes
                        .insert("amount".to_string(), lane(&[1.0; 32]));
                })),
                None,
            )
        });
        let transposes = track_transposes(&events, 0);
        assert_eq!(transposes.len(), 32);
        // tacc ramps 1..32 across the cycle; bar 1 adds 7 on top.
        let expected = (0..32)
            .map(|step| (step + 1) as f32 + if step >= 16 { 7.0 } else { 0.0 })
            .collect::<Vec<f32>>();
        assert_eq!(transposes, expected);
    }

    /// The manual's `nte` vs `nte+B` (ch. 13), under listening: grab takes
    /// the note the source PLAYS, which already carries the source's bar
    /// XPOSE, so `note` and `note+b` land on the same value. Both keep this
    /// track's own bar transpose, which is already in `(current-note)` when
    /// the replace formula runs.
    fn bar_transpose_grab_fixture(value: f64) -> Vec<f32> {
        let events = bar_transpose_fixture(
            2,
            |state| {
                // Source step 16 is authored at 7; its bar carries +5.
                let mut source = [0.0f32; 32];
                source[16] = 7.0;
                paint_transposes(state, 1, &source);
                state.set_bar_transpose(1, 1, 5.0);
                // The grabbing track's own bar 1 is +2 and must survive.
                state.set_bar_transpose(0, 1, 2.0);
            },
            Some(Box::new(move |chain: &mut crate::process::TrackProcessChain| {
                let grab = default_lane_slot_mut(chain, "grab");
                grab.inlets.insert(
                    "source".to_string(),
                    crate::process::ProcessLiteral::Number(1.0),
                );
                grab.inlets.insert(
                    "value".to_string(),
                    crate::process::ProcessLiteral::Number(value),
                );
                let mut gate = [0.0f32; 32];
                gate[16] = 1.0;
                grab.lanes.insert("grab".to_string(), lane(&gate));
            })),
            None,
        );
        track_transposes(&events, 0)
    }

    #[test]
    fn scheduler_bar_transpose_grab_note_includes_the_source_bar_it_plays() {
        let transposes = run_with_scheduler_stack(|| bar_transpose_grab_fixture(0.0));
        // Own bar (+2) plus the source's played 7 + 5.
        assert_eq!(transposes[16], 14.0, "{transposes:?}");
        assert_eq!(transposes[15], 0.0);
        assert_eq!(transposes[17], 2.0, "own bar transpose still plays");
    }

    #[test]
    fn scheduler_bar_transpose_grab_note_b_includes_the_source_bar() {
        let transposes = run_with_scheduler_stack(|| bar_transpose_grab_fixture(3.0));
        // Own bar (+2) plus the source's 7 + 5.
        assert_eq!(transposes[16], 14.0, "{transposes:?}");
        assert_eq!(transposes[17], 2.0);
    }

    /// Cirklon "xpose by trk n" vs "xpose by trk n+B": both lanes add the
    /// note the source plays, which is after its bar transpose.
    fn bar_transpose_xpose_fixture(lane_name: &'static str) -> Vec<f32> {
        let events = bar_transpose_fixture(
            2,
            |state| {
                let mut source = [0.0f32; 32];
                source[16] = 7.0;
                paint_transposes(state, 1, &source);
                state.set_bar_transpose(1, 1, 5.0);
            },
            Some(Box::new(move |chain: &mut crate::process::TrackProcessChain| {
                let xpose = default_lane_slot_mut(chain, lane_name);
                xpose.inlets.insert(
                    "source".to_string(),
                    crate::process::ProcessLiteral::Number(1.0),
                );
                let mut gate = [0.0f32; 32];
                gate[16] = 1.0;
                xpose.lanes.insert("gate".to_string(), lane(&gate));
            })),
            None,
        );
        track_transposes(&events, 0)
    }

    #[test]
    fn scheduler_xpose_by_track_adds_the_source_bar_transpose_it_plays() {
        let transposes = run_with_scheduler_stack(|| bar_transpose_xpose_fixture("xpose"));
        assert_eq!(transposes[16], 12.0, "source note 7 + its bar's 5: {transposes:?}");
    }

    #[test]
    fn scheduler_xpose_b_by_track_adds_the_source_bar_transpose() {
        let transposes = run_with_scheduler_stack(|| bar_transpose_xpose_fixture("xpose+b"));
        assert_eq!(transposes[16], 12.0, "source note 7 + its bar's 5: {transposes:?}");
    }

    /// Scene transpose is a separate layer (Cirklon keeps them apart) and
    /// stacks on top of the bar value.
    #[test]
    fn scheduler_scene_transpose_stacks_on_top_of_the_bar_transpose() {
        let events = run_with_scheduler_stack(|| {
            let mut slots = crate::sequencer::SceneSlotStore::default();
            slots
                .write_literal(
                    crate::sequencer::SCENE_TRANSPOSE_SLOT,
                    crate::process::ProcessLiteral::Number(-3.0),
                )
                .unwrap();
            bar_transpose_fixture(
                1,
                |state| state.set_bar_transpose(0, 1, 7.0),
                None,
                Some(slots),
            )
        });
        let transposes = track_transposes(&events, 0);
        assert!(
            transposes[..16].iter().all(|value| *value == -3.0),
            "bar 0: scene transpose only: {transposes:?}"
        );
        assert!(
            transposes[16..].iter().all(|value| *value == 4.0),
            "bar 1: +7 bar value with the scene's -3 on top: {transposes:?}"
        );
    }

    fn rand_spike_into_acc_fixture(hold: f64) -> Vec<f32> {
        // rand roll 0 0 0 1 0 0 0 0 with lo = hi = 5 (a deterministic draw)
        // wired into acc A (accumulate) on transpose.
        let events = run_with_scheduler_stack(move || {
            default_lanes_fixture(move |chain| {
                default_lane_slot_mut(chain, "tacc").enabled = false;
                let acc_id = default_lane_slot_mut(chain, "acc A").instance_id;
                {
                    let rand = default_lane_slot_mut(chain, "rand");
                    rand.lanes.insert(
                        "roll".to_string(),
                        lane(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]),
                    );
                    rand.inlets
                        .insert("lo".to_string(), crate::process::ProcessLiteral::Number(5.0));
                    rand.inlets
                        .insert("hi".to_string(), crate::process::ProcessLiteral::Number(5.0));
                    rand.inlets
                        .insert("hold".to_string(), crate::process::ProcessLiteral::Number(hold));
                    rand.bindings.insert(
                        "wire".to_string(),
                        Some(crate::process::ParamTarget::ProcessInlet {
                            process: "lane-acc".to_string(),
                            inlet: "amount".to_string(),
                            instance_id: Some(acc_id),
                        }),
                    );
                }
                let acc = default_lane_slot_mut(chain, "acc A");
                // Wide range so the hold case does not wrap at acc A's 0..8.
                acc.inlets
                    .insert("hi".to_string(), crate::process::ProcessLiteral::Number(128.0));
                acc.bindings.insert(
                    "out".to_string(),
                    Some(crate::process::ParamTarget::StepParam {
                        param: "transpose".to_string(),
                    }),
                );
            })
        });
        events.iter().take(8).map(|event| event.transpose).collect()
    }

    /// Two per-track grabs added to track 0's lane roster (eseq-53y7), each
    /// sourcing a different track, both running after the whole project
    /// layer. Returns track 0's first eight triggers plus its composed chain
    /// order as the scheduler snapshot carries it.
    fn track_roster_grabs_fixture() -> (Vec<ObservedTrigger>, Vec<String>) {
        let state = Arc::new(SequencerState::new(
            3,
            vec![
                default_empty_effect_chain(),
                default_empty_effect_chain(),
                default_empty_effect_chain(),
            ],
        ));
        for track in 0..3 {
            state.pattern.track_params[track].set_num_steps(8);
            for step in 0..8 {
                state.pattern.patterns[track].set_step_active(step, true);
            }
        }
        // Track 1 is the note source, track 2 the duration source.
        paint_transposes(&state, 1, &SOURCE_SCALE);
        state.pattern.step_data[2].set(4, StepParam::Duration, 3.0);
        let mut scratch = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new(), Vec::new(), Vec::new()],
            vec![
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
            ],
            0,
            0,
        );
        scratch
            .eval(&lisp_host::load_process_library_source())
            .expect("builtin process library");
        // The project layer stays untouched: its own grab has no grab lane,
        // so only the two added slots write.
        assert!(state.set_project_process_chain(crate::process::default_project_layer()));
        let note_grab = state
            .add_track_roster_slot(0, "lane-grab")
            .expect("note grab slot");
        let dur_grab = state
            .add_track_roster_slot(0, "lane-grab")
            .expect("duration grab slot");
        for (instance_id, source, value) in
            [(note_grab, 1.0, 0.0), (dur_grab, 2.0, 2.0)]
        {
            assert!(state.set_track_process_inlet_value(
                0,
                instance_id,
                "source",
                crate::process::ProcessLiteral::Number(source),
            ));
            assert!(state.set_track_process_inlet_value(
                0,
                instance_id,
                "value",
                crate::process::ProcessLiteral::Number(value),
            ));
            for step in 0..8 {
                assert!(state.set_process_lane_value(0, instance_id, "grab", step, 1.0));
            }
        }
        let order = state
            .composed_track_process_chain(0)
            .expect("composed chain")
            .slots
            .iter()
            .map(|slot| slot.instance_name.clone().unwrap_or_default())
            .collect::<Vec<_>>();
        let mut events = schedule_process_observed_fixture(&state, scratch, 102_000)
            .into_iter()
            .filter(|event| event.track == 0)
            .collect::<Vec<_>>();
        events.sort_by_key(|event| event.sample_time);
        events.truncate(8);
        (events, order)
    }

    /// Both added grabs fire, after every project lane and in roster order:
    /// the first copies track 1's notes, the second copies track 2's
    /// durations, so neither write hides the other.
    #[test]
    fn scheduler_track_roster_grabs_both_fire_after_the_project_lanes() {
        let (events, order) = run_with_scheduler_stack(track_roster_grabs_fixture);
        assert_eq!(
            order.iter().rev().take(2).cloned().collect::<Vec<_>>(),
            vec!["grab 3".to_string(), "grab 2".to_string()],
            "added slots run last, in roster order; chain was {order:?}"
        );
        assert_eq!(
            events
                .iter()
                .map(|event| event.transpose)
                .collect::<Vec<_>>(),
            SOURCE_SCALE.to_vec(),
            "the first added grab copies the note source track"
        );
        let default_duration = StepParam::Duration.default_value();
        let mut expected_durations = vec![default_duration; 8];
        expected_durations[4] = 3.0;
        assert_eq!(
            events
                .iter()
                .map(|event| event.duration)
                .collect::<Vec<_>>(),
            expected_durations,
            "the second added grab copies the duration source track"
        );
    }

    /// Track 0 follows a harmony source with one added `lane-harmony` slot:
    /// track 1 authors a C major triad chord on every step, track 2 a single
    /// G on every step. Returns track 0's first-bar transposes.
    fn track_roster_harmony_fixture(source: f64, amount: f32, grace: f64) -> Vec<f32> {
        const FOLLOWER: [f32; 8] = [0.0, 1.0, 2.0, 3.0, 5.0, 6.0, 8.0, 11.0];
        let state = Arc::new(SequencerState::new(
            3,
            vec![
                default_empty_effect_chain(),
                default_empty_effect_chain(),
                default_empty_effect_chain(),
            ],
        ));
        for track in 0..3 {
            state.pattern.track_params[track].set_num_steps(8);
            for step in 0..8 {
                state.pattern.patterns[track].set_step_active(step, true);
            }
        }
        paint_transposes(&state, 0, &FOLLOWER);
        for step in 0..8 {
            for note in [0.0, 4.0, 7.0] {
                assert!(state.pattern.chord_data[1].add_note(step, note));
            }
            state.pattern.step_data[2].set(step, StepParam::Transpose, 7.0);
        }
        track_roster_harmony_from(state, source, amount, grace)
    }

    /// Attach one `lane-harmony` slot to track 0 with the given inlets and
    /// return track 0's first-bar transposes.
    fn track_roster_harmony_from(
        state: Arc<SequencerState>,
        source: f64,
        amount: f32,
        grace: f64,
    ) -> Vec<f32> {
        let mut scratch = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new(), Vec::new(), Vec::new()],
            vec![
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
            ],
            0,
            0,
        );
        scratch
            .eval(&lisp_host::load_process_library_source())
            .expect("builtin process library");
        assert!(state.set_project_process_chain(crate::process::default_project_layer()));
        let harmony = state
            .add_track_roster_slot(0, "lane-harmony")
            .expect("harmony slot");
        assert!(state.set_track_process_inlet_value(
            0,
            harmony,
            "source",
            crate::process::ProcessLiteral::Number(source),
        ));
        assert!(state.set_track_process_inlet_value(
            0,
            harmony,
            "grace",
            crate::process::ProcessLiteral::Number(grace),
        ));
        for step in 0..8 {
            assert!(state.set_process_lane_value(0, harmony, "amount", step, amount));
        }
        let mut events = schedule_process_observed_fixture(&state, scratch, 102_000)
            .into_iter()
            .filter(|event| event.track == 0)
            .collect::<Vec<_>>();
        events.sort_by_key(|event| event.sample_time);
        events.truncate(8);
        events.iter().map(|event| event.transpose).collect()
    }

    /// A chord source: every follower note snaps to the nearest pitch class
    /// of the source step's chord by the shortest interval, same tick. An
    /// equidistant note (2 between 0 and 4) takes the first chord note, and
    /// 11 wraps up to the octave rather than falling to 7.
    #[test]
    fn scheduler_track_roster_harmony_snaps_to_the_source_chord() {
        assert_eq!(
            run_with_scheduler_stack(|| track_roster_harmony_fixture(1.0, 1.0, 0.0)),
            vec![0.0, 0.0, 0.0, 4.0, 4.0, 7.0, 7.0, 12.0],
        );
    }

    /// A single-note source is a one-pitch chord. The pull is by pitch class,
    /// so 0 goes down 5 to the G below rather than up 7, and grace leaves
    /// notes already within a semitone of a G alone.
    #[test]
    fn scheduler_track_roster_harmony_follows_a_mono_source_with_grace() {
        assert_eq!(
            run_with_scheduler_stack(|| track_roster_harmony_fixture(2.0, 1.0, 1.0)),
            vec![-5.0, -5.0, 7.0, 7.0, 7.0, 6.0, 8.0, 7.0],
        );
    }

    /// Track 1 cycles C, F and G major, so its pattern implies C major.
    /// Track 0 plays a chromatic line. Returns track 0's transposes at the
    /// given amount.
    fn track_roster_harmony_in_c_major(amount: f32) -> Vec<f32> {
        const FOLLOWER: [f32; 8] = [0.0, 1.0, 2.0, 3.0, 5.0, 6.0, 8.0, 11.0];
        let state = Arc::new(SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        for track in 0..2 {
            state.pattern.track_params[track].set_num_steps(8);
        }
        for step in 0..8 {
            state.pattern.patterns[0].set_step_active(step, true);
        }
        paint_transposes(&state, 0, &FOLLOWER);
        for (step, chord) in [
            (0, [0.0, 4.0, 7.0]),
            (4, [5.0, 9.0, 12.0]),
            (6, [7.0, 11.0, 14.0]),
        ] {
            state.pattern.patterns[1].set_step_active(step, true);
            for note in chord {
                assert!(state.pattern.chord_data[1].add_note(step, note));
            }
        }
        track_roster_harmony_from(state, 1.0, amount, 0.0)
    }

    /// Amount 0.5 is "stay in key": D under C major and the chord tones play
    /// as authored, while Db, Eb, Gb and Ab (none in C major) snap to the
    /// nearest note that is. On a tie the chord tone wins (Db to C, Eb to E).
    #[test]
    fn scheduler_track_roster_harmony_half_amount_keeps_the_follower_in_key() {
        assert_eq!(
            run_with_scheduler_stack(|| track_roster_harmony_in_c_major(0.5)),
            vec![0.0, 0.0, 2.0, 4.0, 5.0, 5.0, 7.0, 11.0],
        );
    }

    /// Amount 0.3 admits chromatic color: Eb over C major now plays, while
    /// the clashes (Db on the root of C, Gb on the root of F, Ab on the root
    /// of G) are still corrected.
    #[test]
    fn scheduler_track_roster_harmony_low_amount_only_corrects_clashes() {
        assert_eq!(
            run_with_scheduler_stack(|| track_roster_harmony_in_c_major(0.3)),
            vec![0.0, 0.0, 2.0, 3.0, 5.0, 5.0, 7.0, 11.0],
        );
    }

    /// Amount 0 is a bypass: the chromatic line plays untouched.
    #[test]
    fn scheduler_track_roster_harmony_zero_amount_is_a_bypass() {
        assert_eq!(
            run_with_scheduler_stack(|| track_roster_harmony_in_c_major(0.0)),
            vec![0.0, 1.0, 2.0, 3.0, 5.0, 6.0, 8.0, 11.0],
        );
    }

    /// A chord track with rests: track 1 strikes a C major triad on step 0
    /// and an F major triad on step 4, with empty steps between. Every
    /// follower step still harmonizes, because an empty source step holds
    /// the last chord that played rather than reading as a bare C. The
    /// follower plays Eb: under C major it goes up to E, under F major up
    /// to F. Without the hold, steps 1-3 and 5-7 would fall to C.
    #[test]
    fn scheduler_track_roster_harmony_holds_the_chord_through_empty_source_steps() {
        let transposes = run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                3,
                vec![
                    default_empty_effect_chain(),
                    default_empty_effect_chain(),
                    default_empty_effect_chain(),
                ],
            ));
            for track in 0..3 {
                state.pattern.track_params[track].set_num_steps(8);
            }
            for step in 0..8 {
                state.pattern.patterns[0].set_step_active(step, true);
                state.pattern.step_data[0].set(step, StepParam::Transpose, 3.0);
            }
            for (step, chord) in [(0, [0.0, 4.0, 7.0]), (4, [5.0, 9.0, 12.0])] {
                state.pattern.patterns[1].set_step_active(step, true);
                for note in chord {
                    assert!(state.pattern.chord_data[1].add_note(step, note));
                }
            }
            track_roster_harmony_from(state, 1.0, 1.0, 0.0)
        });
        assert_eq!(transposes, vec![4.0, 4.0, 4.0, 4.0, 5.0, 5.0, 5.0, 5.0]);
    }

    // ── Listening to another track (docs/manual/process-lanes.md) ───────

    /// `tracks` 8-step tracks, every step on, the default project layer
    /// untouched. `edit_state` paints patterns; `add_lanes` adds and sets up
    /// track lanes. Returns track 0's first eight triggers in time order.
    fn listening_fixture(
        tracks: usize,
        edit_state: impl FnOnce(&SequencerState),
        add_lanes: impl FnOnce(&SequencerState),
    ) -> Vec<ObservedTrigger> {
        let state = Arc::new(SequencerState::new(
            tracks,
            (0..tracks).map(|_| default_empty_effect_chain()).collect(),
        ));
        for track in 0..tracks {
            state.pattern.track_params[track].set_num_steps(8);
            for step in 0..8 {
                state.pattern.patterns[track].set_step_active(step, true);
            }
        }
        edit_state(&state);
        let mut scratch = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            (0..tracks).map(|_| Vec::new()).collect(),
            (0..tracks)
                .map(|_| EffectDescriptor::builtin_sampler())
                .collect(),
            0,
            0,
        );
        scratch
            .eval(&lisp_host::load_process_library_source())
            .expect("builtin process library");
        assert!(state.set_project_process_chain(crate::process::default_project_layer()));
        add_lanes(&state);
        let mut events = schedule_process_observed_fixture(&state, scratch, 102_000)
            .into_iter()
            .filter(|event| event.track == 0)
            .collect::<Vec<_>>();
        events.sort_by_key(|event| event.sample_time);
        events.truncate(8);
        events
    }

    /// Add a `class` lane to `track` listening to `source`, with `value` and
    /// the gate lane `gate` high on `steps`.
    fn add_listening_lane(
        state: &SequencerState,
        track: usize,
        class: &str,
        gate: &str,
        source: f64,
        value: f64,
        steps: &[usize],
    ) -> crate::process::ProcessInstanceId {
        let id = state
            .add_track_roster_slot(track, class)
            .expect("listening slot");
        for (inlet, literal) in [("source", source), ("value", value)] {
            assert!(state.set_track_process_inlet_value(
                track,
                id,
                inlet,
                crate::process::ProcessLiteral::Number(literal),
            ));
        }
        for step in 0..8 {
            let on = if steps.contains(&step) { 1.0 } else { 0.0 };
            assert!(state.set_process_lane_value(track, id, gate, step, on));
        }
        id
    }

    const ALL_STEPS: [usize; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

    fn transposes_of(events: &[ObservedTrigger]) -> Vec<f32> {
        events.iter().map(|event| event.transpose).collect()
    }

    /// A grab follows what its source plays, not the source's pattern: the
    /// source's own lanes (here an added xpose listening to a third track)
    /// are part of the note it takes.
    #[test]
    fn scheduler_listening_grab_takes_what_the_source_plays_not_its_pattern() {
        let events = run_with_scheduler_stack(|| {
            listening_fixture(
                3,
                |state| {
                    paint_transposes(state, 1, &SOURCE_SCALE);
                    paint_transposes(state, 2, &[12.0; 8]);
                },
                |state| {
                    // Track 1 plays its scale an octave up (xpose from track 2).
                    add_listening_lane(state, 1, "xpose-by-track", "gate", 2.0, 0.0, &ALL_STEPS);
                    add_listening_lane(state, 0, "lane-grab", "grab", 1.0, 0.0, &ALL_STEPS);
                },
            )
        });
        let expected = SOURCE_SCALE.iter().map(|note| note + 12.0).collect::<Vec<_>>();
        assert_eq!(transposes_of(&events), expected);
    }

    /// A muted source keeps playing into its listeners.
    #[test]
    fn scheduler_listening_a_muted_source_still_counts() {
        let events = run_with_scheduler_stack(|| {
            listening_fixture(
                2,
                |state| {
                    paint_transposes(state, 1, &SOURCE_SCALE);
                    state.pattern.track_params[1].set_mute(true);
                },
                |state| {
                    add_listening_lane(state, 0, "lane-grab", "grab", 1.0, 0.0, &ALL_STEPS);
                },
            )
        });
        assert_eq!(transposes_of(&events), SOURCE_SCALE.to_vec());
    }

    /// The trk lane picks the source per step: 0 keeps `source` (track 1
    /// here), 3 listens to track index 2.
    #[test]
    fn scheduler_listening_trk_lane_picks_the_source_per_step() {
        let events = run_with_scheduler_stack(|| {
            listening_fixture(
                3,
                |state| {
                    paint_transposes(state, 1, &SOURCE_SCALE);
                    paint_transposes(state, 2, &[-5.0; 8]);
                },
                |state| {
                    let id =
                        add_listening_lane(state, 0, "lane-grab", "grab", 1.0, 0.0, &ALL_STEPS);
                    for step in [1, 5] {
                        assert!(state.set_process_lane_value(0, id, "trk", step, 3.0));
                    }
                },
            )
        });
        assert_eq!(
            transposes_of(&events),
            vec![0.0, -5.0, 4.0, 5.0, 7.0, -5.0, 11.0, 12.0]
        );
    }

    /// A note that a step delay sounds later is still heard on its step.
    #[test]
    fn scheduler_listening_hears_a_delayed_source_note_on_its_step() {
        let events = run_with_scheduler_stack(|| {
            listening_fixture(
                2,
                |state| {
                    paint_transposes(state, 1, &SOURCE_SCALE);
                    state.pattern.step_data[1].set(4, StepParam::Delay, 0.5);
                },
                |state| {
                    add_listening_lane(state, 0, "lane-grab", "grab", 1.0, 0.0, &[4]);
                },
            )
        });
        assert_eq!(transposes_of(&events)[4], 7.0);
    }

    /// grab's gate value keeps a step only where the source started a note,
    /// so the listener plays on the source's rhythm.
    #[test]
    fn scheduler_listening_grab_gate_follows_the_source_rhythm() {
        let events = run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                2,
                vec![default_empty_effect_chain(), default_empty_effect_chain()],
            ));
            for track in 0..2 {
                state.pattern.track_params[track].set_num_steps(8);
            }
            for step in 0..8 {
                state.pattern.patterns[0].set_step_active(step, true);
            }
            for step in [0, 3, 6] {
                state.pattern.patterns[1].set_step_active(step, true);
            }
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(), Vec::new()],
                vec![
                    EffectDescriptor::builtin_sampler(),
                    EffectDescriptor::builtin_sampler(),
                ],
                0,
                0,
            );
            scratch
                .eval(&lisp_host::load_process_library_source())
                .expect("builtin process library");
            assert!(state.set_project_process_chain(crate::process::default_project_layer()));
            add_listening_lane(&state, 0, "lane-grab", "grab", 1.0, 4.0, &ALL_STEPS);
            let mut events = schedule_process_observed_fixture(&state, scratch, 48_000)
                .into_iter()
                .filter(|event| event.track == 0)
                .collect::<Vec<_>>();
            events.sort_by_key(|event| event.sample_time);
            events
        });
        let steps = events
            .iter()
            .map(|event| ((event.sample_time as f64) / 6_000.0).round() as u64 % 8)
            .collect::<Vec<_>>();
        assert_eq!(&steps[..3], &[0, 3, 6], "plays only where the source did");
    }

    /// The listen lane sends the source's played note to a mapped target:
    /// mapped to transpose it adds the note, like xpose.
    #[test]
    fn scheduler_listening_listen_lane_sends_the_played_note() {
        let events = run_with_scheduler_stack(|| {
            listening_fixture(
                2,
                |state| paint_transposes(state, 1, &SOURCE_SCALE),
                |state| {
                    let id = add_listening_lane(state, 0, "lane-listen", "on", 1.0, 0.0, &[2, 6]);
                    assert!(state.set_process_port_binding(
                        0,
                        id,
                        "out",
                        crate::process::ParamTarget::StepParam {
                            param: "transpose".to_string(),
                        },
                    ));
                },
            )
        });
        assert_eq!(
            transposes_of(&events),
            vec![0.0, 0.0, 4.0, 0.0, 0.0, 0.0, 11.0, 0.0]
        );
    }

    /// A lane listening to its own track hears nothing, so the step plays as
    /// written (the Cirklon's grab from its own track changes nothing).
    #[test]
    fn scheduler_listening_to_the_own_track_changes_nothing() {
        let events = run_with_scheduler_stack(|| {
            listening_fixture(
                1,
                |state| paint_transposes(state, 0, &SOURCE_SCALE),
                |state| {
                    add_listening_lane(state, 0, "lane-grab", "grab", 0.0, 0.0, &ALL_STEPS);
                },
            )
        });
        assert_eq!(transposes_of(&events), SOURCE_SCALE.to_vec());
    }

    #[test]
    fn listening_ranks_put_sources_first_and_loops_last() {
        use std::collections::BTreeSet;
        let sources = vec![
            BTreeSet::from([2]),
            BTreeSet::new(),
            BTreeSet::from([1]),
            BTreeSet::from([4]),
            BTreeSet::from([3]),
        ];
        // 1 first, then 2 (listens to 1), then 0 (listens to 2); 3 and 4
        // listen to each other and go last in track order.
        assert_eq!(crate::process::track_listening_ranks(&sources), vec![2, 0, 1, 3, 4]);
    }

    /// The same hold for grab: a source with a note on steps 0 and 4 only
    /// keeps that note current through its rests, so a grab on every step
    /// copies the note in effect instead of the empty steps' default 0.
    #[test]
    fn scheduler_track_roster_grab_holds_the_source_note_through_empty_steps() {
        let transposes = run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                2,
                vec![default_empty_effect_chain(), default_empty_effect_chain()],
            ));
            for track in 0..2 {
                state.pattern.track_params[track].set_num_steps(8);
            }
            for step in 0..8 {
                state.pattern.patterns[0].set_step_active(step, true);
            }
            for (step, note) in [(0, 5.0), (4, 9.0)] {
                state.pattern.patterns[1].set_step_active(step, true);
                state.pattern.step_data[1].set(step, StepParam::Transpose, note);
            }
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(), Vec::new()],
                vec![
                    EffectDescriptor::builtin_sampler(),
                    EffectDescriptor::builtin_sampler(),
                ],
                0,
                0,
            );
            scratch
                .eval(&lisp_host::load_process_library_source())
                .expect("builtin process library");
            assert!(state.set_project_process_chain(crate::process::default_project_layer()));
            let grab = state
                .add_track_roster_slot(0, "lane-grab")
                .expect("grab slot");
            assert!(state.set_track_process_inlet_value(
                0,
                grab,
                "source",
                crate::process::ProcessLiteral::Number(1.0),
            ));
            for step in 0..8 {
                assert!(state.set_process_lane_value(0, grab, "grab", step, 1.0));
            }
            let mut events = schedule_process_observed_fixture(&state, scratch, 102_000)
                .into_iter()
                .filter(|event| event.track == 0)
                .collect::<Vec<_>>();
            events.sort_by_key(|event| event.sample_time);
            events.truncate(8);
            events.iter().map(|event| event.transpose).collect::<Vec<_>>()
        });
        assert_eq!(transposes, vec![5.0, 5.0, 5.0, 5.0, 9.0, 9.0, 9.0, 9.0]);
    }

    #[test]
    fn scheduler_default_lanes_rand_spikes_once_into_an_accumulator() {
        assert_eq!(
            rand_spike_into_acc_fixture(0.0),
            vec![0.0, 0.0, 0.0, 5.0, 5.0, 5.0, 5.0, 5.0],
            "quiet roll steps send nothing, so acc only moves on the draw"
        );
    }

    #[test]
    fn scheduler_default_lanes_rand_hold_keeps_feeding_an_accumulator() {
        assert_eq!(
            rand_spike_into_acc_fixture(1.0),
            vec![0.0, 0.0, 0.0, 5.0, 10.0, 15.0, 20.0, 25.0],
            "hold 1 is the old sample-and-hold: the draw is re-sent every fire"
        );
    }

    #[test]
    fn scheduler_default_lanes_count_sends_only_on_nonzero_steps() {
        let events = run_with_scheduler_stack(|| {
            default_lanes_fixture(|chain| {
                default_lane_slot_mut(chain, "tacc").enabled = false;
                let count = default_lane_slot_mut(chain, "count");
                count.lanes.insert(
                    "step".to_string(),
                    lane(&[1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0]),
                );
                count
                    .inlets
                    .insert("hi".to_string(), crate::process::ProcessLiteral::Number(8.0));
                count.bindings.insert(
                    "out".to_string(),
                    Some(crate::process::ParamTarget::StepParam {
                        param: "transpose".to_string(),
                    }),
                );
            })
        });
        let transposes = events
            .iter()
            .take(8)
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        assert_eq!(
            transposes,
            vec![1.0, 0.0, 2.0, 0.0, 3.0, 0.0, 4.0, 0.0],
            "zero steps write nothing, so transpose falls back to the step's own value"
        );
    }

    #[test]
    fn scheduler_default_lanes_count_wires_into_acc_pass_mode_onto_transpose() {
        let events = run_with_scheduler_stack(|| {
            default_lanes_fixture(|chain| {
                // Silence tacc so transpose only carries acc A.
                default_lane_slot_mut(chain, "tacc").enabled = false;
                {
                    let count = default_lane_slot_mut(chain, "count");
                    count
                        .lanes
                        .insert("step".to_string(), lane(&[1.0; 8]));
                    count
                        .inlets
                        .insert("lo".to_string(), crate::process::ProcessLiteral::Number(0.0));
                    count
                        .inlets
                        .insert("hi".to_string(), crate::process::ProcessLiteral::Number(3.0));
                }
                let acc_id = default_lane_slot_mut(chain, "acc A").instance_id;
                // The UI's OTHER LANES chip binds the writer's `wire` port to
                // the reader's lane inlet.
                default_lane_slot_mut(chain, "count").bindings.insert(
                    "wire".to_string(),
                    Some(crate::process::ParamTarget::ProcessInlet {
                        process: "lane-acc".to_string(),
                        inlet: "amount".to_string(),
                        instance_id: Some(acc_id),
                    }),
                );
                let acc = default_lane_slot_mut(chain, "acc A");
                acc.inlets
                    .insert("mode".to_string(), crate::process::ProcessLiteral::Number(1.0));
                acc.bindings.insert(
                    "out".to_string(),
                    Some(crate::process::ParamTarget::StepParam {
                        param: "transpose".to_string(),
                    }),
                );
            })
        });
        let transposes = events
            .iter()
            .take(8)
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        assert_eq!(
            transposes,
            vec![1.0, 2.0, 3.0, 0.0, 1.0, 2.0, 3.0, 0.0],
            "count wraps 0..3 and acc A passes it straight to transpose"
        );
    }

    #[test]
    fn scheduler_resolved_track_read_uses_previous_tick_not_trigger_visit_order() {
        let events = run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                2,
                vec![default_empty_effect_chain(), default_empty_effect_chain()],
            ));
            for track in 0..2 {
                state.pattern.track_params[track].set_num_steps(4);
                for step in 0..4 {
                    state.pattern.patterns[track].set_step_active(step, true);
                }
            }
            for (step, transpose) in [2.0, 4.0, 6.0, 8.0].into_iter().enumerate() {
                state.set_step_param(0, step, StepParam::Transpose, transpose);
            }

            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(), Vec::new()],
                vec![
                    EffectDescriptor::builtin_sampler(),
                    EffectDescriptor::builtin_sampler(),
                ],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process follow-previous-source
                      :target (step-param :transpose)
                      :run (target-add! (read (track 0 :transpose))))
                    (processes :track 1 (follow-previous-source))
                    "#,
                )
                .expect("define previous-tick track reader");

            schedule_process_observed_fixture(&state, scratch, 54_000)
        });

        let track_transposes = |track: usize| {
            events
                .iter()
                .filter(|event| event.track == track)
                .take(4)
                .map(|event| event.transpose)
                .collect::<Vec<_>>()
        };
        assert_eq!(track_transposes(0), vec![2.0, 4.0, 6.0, 8.0]);
        assert_eq!(
            track_transposes(1),
            vec![0.0, 2.0, 4.0, 6.0],
            "track 1 must not observe track 0's same-boundary value even though track 0 sorts first"
        );
    }

    #[test]
    fn scheduler_resolved_track_read_repeats_across_pattern_cycles() {
        let events = run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                2,
                vec![default_empty_effect_chain(), default_empty_effect_chain()],
            ));
            for track in 0..2 {
                state.pattern.track_params[track].set_num_steps(8);
            }
            state.pattern.patterns[0].set_step_active(0, true);
            state.set_step_param(0, 0, StepParam::Transpose, 7.0);
            state.pattern.patterns[1].set_step_active(4, true);

            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(), Vec::new()],
                vec![
                    EffectDescriptor::builtin_sampler(),
                    EffectDescriptor::builtin_sampler(),
                ],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process repeat-current-source
                      :target (step-param :transpose)
                      :run (target-add! (read (track 0 :transpose))))
                    (processes :track 1 (repeat-current-source))
                    "#,
                )
                .expect("define repeating current-value reader");

            schedule_process_observed_fixture(&state, scratch, 108_000)
        });

        let reader = events
            .iter()
            .filter(|event| event.track == 1)
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        assert_eq!(reader, vec![7.0, 7.0], "reader must repeat every cycle");
    }

    #[test]
    fn phase7_demo_trigger_history_reader_repeats_across_pattern_cycles() {
        let events = run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                2,
                vec![default_empty_effect_chain(), default_empty_effect_chain()],
            ));
            for track in 0..2 {
                state.pattern.track_params[track].set_num_steps(8);
            }
            state.pattern.patterns[0].set_step_active(0, true);
            state.set_step_param(0, 0, StepParam::Transpose, 7.0);
            // UI step #3 is zero-based scheduler step 2, where the demo's
            // `:trigs-ago 1` amount lane is active.
            state.pattern.patterns[1].set_step_active(2, true);

            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(), Vec::new()],
                vec![
                    EffectDescriptor::builtin_sampler(),
                    EffectDescriptor::builtin_sampler(),
                ],
                0,
                0,
            );
            let script_path = crate::app_paths::app_paths().scripts_dir().join("processes/process-phase7-reads-demo.lisp");
            let source = std::fs::read_to_string(&script_path).expect("read Phase 7 reads demo");
            scratch
                .eval_source_at_path(script_path, &source)
                .expect("evaluate Phase 7 reads demo");

            schedule_process_observed_fixture(&state, scratch, 108_000)
        });

        let reader = events
            .iter()
            .filter(|event| event.track == 1)
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        assert_eq!(
            reader,
            vec![7.0, 7.0],
            "the demo's UI step #3 trigger-history reader must repeat every cycle"
        );
    }

    #[test]
    fn scheduler_fields_are_previous_tick_typed_and_independently_interpreted() {
        let events = run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                4,
                (0..4).map(|_| default_empty_effect_chain()).collect(),
            ));
            for track in 0..4 {
                state.pattern.track_params[track].set_num_steps(2);
                for step in 0..2 {
                    state.pattern.patterns[track].set_step_active(step, true);
                }
            }
            for track in 1..4 {
                for step in 0..2 {
                    state.set_step_param(track, step, StepParam::Transpose, 2.0);
                }
            }

            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(); 4],
                vec![EffectDescriptor::builtin_sampler(); 4],
                0,
                0,
            );
            scratch
                .eval(&lisp_host::load_process_library_source())
                .expect("load builtin process library");
            scratch
                .eval(
                    r#"
                    (def-process follow-harmony
                      :target (step-param :transpose)
                      :in ((listen :field :default :harmony)
                           (amount :float 0 1 :default 1 :lane true)
                           (grace :int 0 3 :default 0))
                      :run (let ((field (hear (in :listen))))
                             (if field
                               (target-add!
                                 (* (in :amount)
                                    (field-weight field)
                                    (field-nearest-delta field (current-note) (in :grace))))
                               nil)))
                    (def-process harmony-publisher
                      :run (suggest :harmony
                             (pitch-field (list 0 4 7) :root 0 :weight 1)))
                    (processes :track 0 (harmony-publisher))
                    (processes :track 1
                      (follow-harmony :listen :harmony :amount 1 :grace 0))
                    (processes :track 2
                      (follow-harmony :listen :harmony :amount 0.5 :grace 0))
                    (processes :track 3
                      (follow-harmony :listen :missing :amount 1 :grace 0))
                    "#,
                )
                .expect("attach typed field publisher and listeners");

            schedule_process_observed_fixture(&state, scratch, 18_000)
        });

        let track_transposes = |track: usize| {
            events
                .iter()
                .filter(|event| event.track == track)
                .take(2)
                .map(|event| event.transpose)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            track_transposes(1),
            vec![2.0, 0.0],
            "same-tick publication is hidden; next tick follows the pitch field fully"
        );
        assert_eq!(
            track_transposes(2),
            vec![2.0, 1.0],
            "each listener applies its own obedience amount"
        );
        assert_eq!(
            track_transposes(3),
            vec![2.0, 2.0],
            "a missing publisher must remain inert"
        );
    }

    #[test]
    fn scheduler_response_phrase_uses_note_count_delay_and_timebase_lanes() {
        let events = run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                3,
                (0..3).map(|_| default_empty_effect_chain()).collect(),
            ));
            for track in 0..3 {
                state.pattern.track_params[track].set_num_steps(8);
            }
            state.pattern.patterns[0].set_step_active(0, true);
            state.pattern.patterns[0].set_step_active(1, true);

            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(); 3],
                vec![EffectDescriptor::builtin_sampler(); 3],
                0,
                0,
            );
            scratch
                .eval(&lisp_host::load_process_library_source())
                .expect("load builtin process library");
            scratch
                .eval(
                    r#"
                    (def-process response-test-publisher
                      :run (suggest :harmony
                             (pitch-field (list 0 4 7) :root 0 :weight 1)))
                    (def-process response-test-player
                      :in ((listen :field :default :harmony)
                           (target :track :default 2)
                           (num-notes :int 0 8 :default 0 :lane true)
                           (play-delay :int 0 16 :default 1 :lane true)
                           (timebase :int 0 12 :default 4 :lane true))
                      :run (let ((field (hear (in :listen))))
                             (if field
                               (let ((pitches (field-pitches field))
                                     (spacing (* (in :play-delay)
                                                 (timebase-beats (in :timebase)))))
                                 (map (lambda (i)
                                        (emit :track (in :target)
                                              :after (* (+ i 1) spacing)
                                              :note (nth pitches (mod i (len pitches)))
                                              :vel 0.75
                                              :duration 0.5))
                                      (range 0 (in :num-notes))))
                               nil)))
                    (processes :track 0
                      (response-test-publisher)
                      (response-test-player
                        :listen :harmony
                        :target 2
                        :num-notes (lane 2 2)
                        :play-delay (lane 2 2)
                        :timebase (lane 4 4)))
                    "#,
                )
                .expect("attach lane-driven response phrase");

            schedule_process_observed_fixture(&state, scratch, 42_000)
        });

        let responses = events
            .iter()
            .filter(|event| event.track == 2)
            .collect::<Vec<_>>();
        assert_eq!(responses.len(), 2);
        assert_eq!(
            responses
                .iter()
                .map(|event| event.sample_time)
                .collect::<Vec<_>>(),
            // At 120 BPM / 48 kHz, the second call is beat 0.25, then
            // +0.5 and +1.0 beats land at samples 18_000 and 30_000.
            vec![18_000, 30_000],
            "delay=2 at a sixteenth-note timebase must place replies at +1/8 and +1/4"
        );
        assert_eq!(
            responses
                .iter()
                .map(|event| event.transpose)
                .collect::<Vec<_>>(),
            vec![0.0, 4.0]
        );
    }

    #[test]
    fn scheduler_conductor_runs_once_after_coincident_observed_tracks_resolve() {
        let events = run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                3,
                (0..3).map(|_| default_empty_effect_chain()).collect(),
            ));
            for track in 0..3 {
                state.pattern.track_params[track].set_num_steps(8);
            }
            state.pattern.patterns[0].set_step_active(0, true);
            state.pattern.patterns[1].set_step_active(0, true);
            state.set_step_param(0, 0, StepParam::Transpose, 3.0);
            state.set_step_param(1, 0, StepParam::Transpose, 7.0);

            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(); 3],
                vec![EffectDescriptor::builtin_sampler(); 3],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process sum-conductor
                      :run (emit
                             :track (nth (play-tracks) 0)
                             :note (+ (read (track 0 :transpose))
                                      (read (track 1 :transpose)))
                             :vel 0.8
                             :duration 0.5))
                    (def sum-conductor-h
                      (processes :observe (list 0 1) :play (list 2)
                        (sum-conductor)))
                    "#,
                )
                .expect("attach multi-track conductor");

            let authored = scratch.process_authoring_snapshot();
            assert_eq!(authored.conductors.len(), 1);
            assert_eq!(authored.conductors[0].observe_tracks, vec![0, 1]);
            assert_eq!(authored.conductors[0].play_tracks, vec![2]);

            schedule_process_observed_fixture(&state, scratch, 30_000)
        });

        let conductor_events = events
            .iter()
            .filter(|event| event.track == 2)
            .collect::<Vec<_>>();
        assert_eq!(
            conductor_events.len(),
            1,
            "coincident observed tracks must wake one conductor instance once"
        );
        assert_eq!(conductor_events[0].transpose, 10.0);
    }

    #[test]
    fn scheduler_conductor_demo_spreads_delayed_harmony_by_density() {
        let events = run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                4,
                (0..4).map(|_| default_empty_effect_chain()).collect(),
            ));
            for track in 0..4 {
                state.pattern.track_params[track].set_num_steps(8);
            }
            state.pattern.patterns[0].set_step_active(0, true);
            state.pattern.patterns[1].set_step_active(0, true);
            state.pattern.patterns[0].set_step_active(1, true);
            state.pattern.patterns[1].set_step_active(1, true);
            for step in 0..2 {
                state.set_step_param(0, step, StepParam::Transpose, 3.0);
                state.set_step_param(1, step, StepParam::Transpose, 7.0);
            }

            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new(); 4],
                vec![EffectDescriptor::builtin_sampler(); 4],
                0,
                0,
            );
            let script_path = crate::app_paths::app_paths().scripts_dir().join("processes/process-conductor-demo.lisp");
            let source = std::fs::read_to_string(&script_path).expect("read conductor demo");
            scratch
                .eval_source_at_path(script_path, &source)
                .expect("evaluate conductor demo");

            schedule_process_observed_fixture(&state, scratch, 42_000)
        });

        let responses = events
            .iter()
            .filter(|event| (2..=3).contains(&event.track))
            .collect::<Vec<_>>();
        assert_eq!(
            responses
                .iter()
                .map(|event| (event.track, event.sample_time, event.transpose))
                .collect::<Vec<_>>(),
            vec![
                (2, 18_000, 3.0),
                (3, 18_000, 7.0),
                (2, 30_000, 7.0),
                (3, 30_000, 10.0),
            ],
            "the second sparse call should turn the prior suggestion into two delayed phrases"
        );
    }

    #[test]
    fn scheduler_process_accumulator_lisp_attach_matches_manual_chain() {
        let (_state, events) =
            run_with_scheduler_stack(run_sparse_process_accumulator_fixture_via_lisp_attach);
        let transposes = events
            .iter()
            .take(8)
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        assert_eq!(transposes, vec![0.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 2.0]);
    }

    #[test]
    fn scheduler_process_accumulator_carries_across_pattern_cycles() {
        let (_state, events) = run_with_scheduler_stack(run_sparse_process_accumulator_fixture);
        let transposes = events
            .iter()
            .take(10)
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        assert_eq!(
            transposes,
            vec![0.0, 1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 2.0, 2.0, 3.0]
        );
    }

    #[test]
    fn scheduler_process_accumulator_replay_does_not_double_advance_fold() {
        let (_first_state, first) =
            run_with_scheduler_stack(run_sparse_process_accumulator_fixture);
        let (_second_state, second) =
            run_with_scheduler_stack(run_sparse_process_accumulator_fixture);
        let first_transposes = first
            .iter()
            .take(8)
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        let second_transposes = second
            .iter()
            .take(8)
            .map(|event| event.transpose)
            .collect::<Vec<_>>();
        assert_eq!(second_transposes, first_transposes);
    }

    #[test]
    fn scheduler_process_chain_defaults_are_audibly_inert() {
        let (_base_state, baseline) =
            run_with_scheduler_stack(|| run_default_inert_process_accumulator_fixture(false));
        let (_process_state, default_attached) =
            run_with_scheduler_stack(|| run_default_inert_process_accumulator_fixture(true));
        assert_eq!(
            default_attached.iter().take(8).cloned().collect::<Vec<_>>(),
            baseline.iter().take(8).cloned().collect::<Vec<_>>(),
            "attaching a process at defaults must not alter scheduled note timing, transpose, duration, or sampler params"
        );
    }

    #[test]
    fn scheduler_process_target_writes_are_transient_step_param_writes() {
        let (state, events) = run_with_scheduler_stack(run_sparse_process_accumulator_fixture);
        assert_eq!(events[4].transpose, 2.0);
        for step in 0..8 {
            assert_eq!(
                state.pattern.step_data[0].get(step, StepParam::Transpose),
                StepParam::Transpose.default_value()
            );
        }
        assert!(state
            .pattern
            .plock_variant_registries
            .lock()
            .unwrap()
            .iter()
            .all(|registry| registry == &crate::plock_variants::PlockVariantRegistry::default()));
        assert!(state
            .pattern
            .key_lock_variant_registries
            .lock()
            .unwrap()
            .iter()
            .all(|registry| registry == &crate::plock_variants::PlockVariantRegistry::default()));
        assert!(!state.pattern.instrument_slots[0].key_locks.has_any_lock());
    }

    #[test]
    fn scheduler_process_named_ports_accumulate_ordered_step_writes() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(1);
            state.pattern.patterns[0].set_step_active(0, true);
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process pitch-a
                      :targets '((pitch (step-param :transpose)))
                      :run (target-add! :pitch 3))
                    (def-process pitch-b
                      :target (step-param :transpose)
                      :run (target-add! 4))
                    (processes :track 0 (pitch-a) (pitch-b))
                    "#,
                )
                .expect("define process chain");

            let events = schedule_process_fixture(&state, scratch);
            match first_resolved_trigger(&events) {
                ScheduledEventKind::ResolvedTrigger { resolved, .. } => {
                    assert_eq!(resolved.transpose, 7.0);
                }
                other => panic!("expected resolved trigger, got {other:?}"),
            }
            assert_eq!(
                state.pattern.step_data[0].get(0, StepParam::Transpose),
                StepParam::Transpose.default_value()
            );
        });
    }

    #[test]
    fn scheduler_process_inlet_writes_compose_with_downstream_lane_this_fire() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(1);
            state.pattern.patterns[0].set_step_active(0, true);
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process process-inlet-setter
                      :targets ((out :process-inlet))
                      :run (target-set! :out 3))
                    (def-process process-inlet-adder
                      :targets ((out :process-inlet))
                      :run (target-add! :out 2))
                    (def-process inlet-driven-pitch
                      :in ((amount :float -12 12 :default 0 :lane true))
                      :target (step-param :transpose)
                      :run (target-add! (in :amount)))

                    (def setter (process-inlet-setter))
                    (def adder (process-inlet-adder))
                    (def pitch (inlet-driven-pitch :amount (lane 1)))
                    (processes :track 0 setter adder pitch)
                    (connect! setter :out (inlet pitch :amount))
                    (connect! adder :out (inlet pitch :amount))
                    "#,
                )
                .expect("define process-inlet chain");

            let events = schedule_process_fixture(&state, scratch);
            match first_resolved_trigger(&events) {
                ScheduledEventKind::ResolvedTrigger { resolved, .. } => {
                    assert_eq!(resolved.transpose, 5.0);
                }
                other => panic!("expected resolved trigger, got {other:?}"),
            }
            assert_eq!(
                state.pattern.step_data[0].get(0, StepParam::Transpose),
                StepParam::Transpose.default_value()
            );
            let chain = state.track_process_chain(0).expect("track 0 chain");
            assert_eq!(
                chain.slots[2]
                    .lanes
                    .get("amount")
                    .map(|lane| lane.values.as_slice()),
                Some(&[1.0][..])
            );
        });
    }

    #[test]
    fn scheduler_process_inlet_write_to_earlier_slot_arrives_next_fire() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(16);
            state.pattern.patterns[0].set_step_active(0, true);
            state.pattern.patterns[0].set_step_active(1, true);
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process earlier-pitch
                      :in ((amount :float -12 12 :default 0 :lane true))
                      :target (step-param :transpose)
                      :run (target-add! (in :amount)))
                    (def-process late-writer
                      :targets ((out :process-inlet))
                      :run (target-set! :out 7))

                    (def pitch (earlier-pitch))
                    (def writer (late-writer))
                    (processes :track 0 pitch writer)
                    (connect! writer :out (inlet pitch :amount))
                    "#,
                )
                .expect("define upstream process-inlet chain");

            let events = schedule_process_observed_fixture(&state, scratch, 12_000);
            let transposes = events
                .iter()
                .take(2)
                .map(|event| event.transpose)
                .collect::<Vec<_>>();
            assert_eq!(transposes, vec![0.0, 7.0], "{events:?}");
        });
    }

    #[test]
    fn scheduler_process_veto_suppresses_base_event_but_continues_chain() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(16);
            state.pattern.patterns[0].set_step_active(0, true);
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process kill-base
                      :run (veto!))
                    (def-process clone-after-veto
                      :target (step-param :transpose)
                      :run (do
                        (target-add! 7)
                        (ratchet! :times 1 :mode :repeat :span 0)))
                    (processes :track 0 (kill-base) (clone-after-veto))
                    "#,
                )
                .expect("define veto chain fixture");

            let events = schedule_process_observed_fixture(&state, scratch, 6_000);
            assert_eq!(events.len(), 1, "{events:?}");
            assert_eq!(events[0].sample_time, 0);
            assert_eq!(events[0].transpose, 7.0);
        });
    }

    #[test]
    fn scheduler_process_commands_apply_target_writes_in_authored_order() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(16);
            state.pattern.patterns[0].set_step_active(0, true);
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process ordered-command-stream
                      :target (step-param :transpose)
                      :run (do
                        (ratchet! :times 1 :mode :repeat :span 0)
                        (target-add! 7)
                        (veto!)))
                    (processes :track 0 (ordered-command-stream))
                    "#,
                )
                .expect("define ordered command fixture");

            let events = schedule_process_observed_fixture(&state, scratch, 6_000);
            assert_eq!(events.len(), 1, "{events:?}");
            assert_eq!(events[0].transpose, 0.0, "{events:?}");
        });
    }

    #[test]
    fn scheduler_process_ratchet_subdivide_offsets_and_scales_duration() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(16);
            state.pattern.patterns[0].set_step_active(0, true);
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process subdivide-burst
                      :run (do
                        (veto!)
                        (ratchet! :times 4 :mode :subdivide :span 0.25)))
                    (processes :track 0 (subdivide-burst))
                    "#,
                )
                .expect("define subdivide ratchet fixture");

            let events = schedule_process_observed_fixture(&state, scratch, 6_000);
            let sample_times = events
                .iter()
                .map(|event| event.sample_time)
                .collect::<Vec<_>>();
            assert_eq!(sample_times, vec![0, 1_500, 3_000, 4_500], "{events:?}");
            assert!(events
                .iter()
                .all(|event| (event.duration - 0.25).abs() < 1e-6));
        });
    }

    #[test]
    fn scheduler_process_ratchet_repeat_keeps_duration_for_ring_through_overlap() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(16);
            state.pattern.patterns[0].set_step_active(0, true);
            state.pattern.step_data[0].set(0, StepParam::Duration, 1.0);
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process repeat-burst
                      :run (do
                        (veto!)
                        (ratchet! :times 3 :mode :repeat :span 0.125)))
                    (processes :track 0 (repeat-burst))
                    "#,
                )
                .expect("define repeat ratchet fixture");

            let events = schedule_process_observed_fixture(&state, scratch, 12_000);
            let sample_times = events
                .iter()
                .map(|event| event.sample_time)
                .collect::<Vec<_>>();
            assert_eq!(sample_times, vec![0, 3_000, 6_000], "{events:?}");
            assert!(events
                .iter()
                .all(|event| (event.duration - 1.0).abs() < 1e-6));
        });
    }

    #[test]
    fn scheduler_process_ratchet_shape_error_drops_burst_without_aborting_lookahead() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(16);
            state.pattern.patterns[0].set_step_active(0, true);
            state.pattern.patterns[0].set_step_active(1, true);
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process broken-ratchet-shape
                      :run (ratchet! :times 3
                                      :mode :subdivide
                                      :span 0.25
                                      :shape (lambda (i ev)
                                               (if (= i 1)
                                                 (vel! ev "not-a-number")
                                                 ev))))
                    (processes :track 0 (broken-ratchet-shape))
                    "#,
                )
                .expect("define broken ratchet shape fixture");

            let events = schedule_process_observed_fixture(&state, scratch, 12_000);
            let sample_times = events
                .iter()
                .map(|event| event.sample_time)
                .collect::<Vec<_>>();
            assert_eq!(
                sample_times,
                vec![0, 6_000],
                "a bad shape should drop each burst atomically while base scheduling continues: {events:?}"
            );
        });
    }

    #[test]
    fn scheduler_process_stale_midi_fx_target_is_noop_without_blocking_other_ports() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(1);
            state.pattern.patterns[0].set_step_active(0, true);
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process stale-port
                      :targets '((pitch (step-param :transpose))
                                 (gate (fx-param :beat-repeat :gate)))
                      :run (do
                        (target-add! :pitch 5)
                        (target-set! :gate 0)))
                    (processes :track 0 (stale-port))
                    "#,
                )
                .expect("define stale-port process");

            let events = schedule_process_fixture(&state, scratch);
            match first_resolved_trigger(&events) {
                ScheduledEventKind::ResolvedTrigger { resolved, .. } => {
                    assert_eq!(resolved.transpose, 5.0);
                }
                other => panic!("expected resolved trigger, got {other:?}"),
            }
        });
    }

    #[test]
    fn scheduler_process_midi_fx_param_write_applies_to_temporary_slot_snapshot() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(1);
            state.pattern.patterns[0].set_step_active(0, true);
            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![EffectDescriptor::builtin_sampler()],
                0,
                0,
            );
            let source = format!(
                "{}\n{}",
                lisp_host::load_midi_fx_library_source(),
                r#"
                (def-process close-repeat-gate
                  :target (fx-param :beat-repeat :gate)
                  :run (target-set! 0.0))
                (seq-use-midi-fx 0 "beat-repeat")
                (processes :track 0 (close-repeat-gate))
                "#
            );
            scratch
                .eval(&source)
                .expect("define MIDI FX process fixture");

            let gate_idx = scratch
                .midi_fx_descriptors()
                .iter()
                .find(|desc| desc.name == "beat-repeat")
                .and_then(|desc| {
                    desc.params
                        .iter()
                        .position(|param| param.name.eq_ignore_ascii_case("gate"))
                })
                .expect("beat-repeat gate param");
            let stored_default = state.pattern.midi_fx_slots[0][0].defaults.get(gate_idx);
            assert!((stored_default - 0.90).abs() < 1e-6);

            let events = schedule_process_fixture(&state, scratch);
            match first_resolved_trigger(&events) {
                ScheduledEventKind::ResolvedTrigger { resolved, .. } => {
                    assert!((resolved.duration - 0.05).abs() < 1e-6, "{resolved:?}");
                }
                other => panic!("expected resolved trigger, got {other:?}"),
            }
            assert_eq!(
                state.pattern.midi_fx_slots[0][0].plocks.get(0, gate_idx),
                None
            );
            assert!((state.pattern.midi_fx_slots[0][0].defaults.get(gate_idx) - 0.90).abs() < 1e-6);
        });
    }

    #[test]
    fn scheduler_process_device_param_writes_upsert_transient_event_payloads() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(1);
            state.pattern.patterns[0].set_step_active(0, true);

            let sampler_desc = EffectDescriptor::builtin_sampler();
            let filter_desc = EffectDescriptor::builtin_filter();
            let speed_param_idx = sampler_desc
                .params
                .iter()
                .position(|param| param.name == "speed")
                .expect("sampler speed param");
            let release_param_idx = sampler_desc
                .params
                .iter()
                .position(|param| param.name == "release")
                .expect("sampler release param");
            let filter_mode_param_idx = filter_desc
                .params
                .iter()
                .position(|param| param.name == "mode")
                .expect("filter mode param");

            state.pattern.instrument_slots[0].apply_descriptor(&sampler_desc, 12);
            state.pattern.instrument_slots[0].set_plock(0, speed_param_idx, 0.0);
            state.pattern.effect_chains[0][0].apply_descriptor(&filter_desc, 42);
            state.pattern.effect_chains[0][0].set_plock(0, filter_mode_param_idx, 1.0);
            let mut effect_descriptors = EffectDescriptor::default_full_chain();
            effect_descriptors[0] = filter_desc.clone();
            state.set_scratch_runtime_descriptors(
                vec![effect_descriptors.clone()],
                vec![sampler_desc.clone()],
            );

            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![effect_descriptors],
                vec![sampler_desc],
                0,
                0,
            );
            scratch
                .eval(
                    r#"
                    (def-process device-writes
                      :targets '((inst (instrument-param :speed))
                                 (release (instrument-param :release))
                                 (mode (effect-param "Filter" :mode)))
                      :run (do
                        (target-set! :inst 1.0)
                        (target-set! :release 1.0)
                        (target-set! :mode 1.0)))
                    (processes :track 0 (device-writes))
                    "#,
                )
                .expect("define device process fixture");

            let events = schedule_process_fixture(&state, scratch);
            match first_resolved_trigger(&events) {
                ScheduledEventKind::ResolvedTrigger {
                    effect_params,
                    instrument_params,
                    sampler_params,
                    ..
                } => {
                    assert!(instrument_params.iter().any(|param| {
                        param.target == ScheduledInstrumentParamTarget::Synth
                            && param.idx == crate::instruments::sampler::PARAM_SPEED
                            && (param.value - 4.0).abs() < 1e-6
                    }));
                    assert!(
                        (sampler_params.playback_speed - 4.0).abs() < 1e-6,
                        "{sampler_params:?}"
                    );
                    assert!(
                        (sampler_params.release_ms - 2000.0).abs() < 1e-6,
                        "{sampler_params:?}"
                    );
                    assert!(effect_params.iter().any(|param| {
                        param.logical_id == 42
                            && param.idx == crate::effects::filter::FILTER_PARAM_MODE as u64
                            && (param.value - 3.0).abs() < 1e-6
                    }));
                }
                other => panic!("expected resolved trigger, got {other:?}"),
            }
            assert_eq!(
                state.pattern.instrument_slots[0]
                    .plocks
                    .get(0, speed_param_idx),
                Some(0.0)
            );
            assert_eq!(
                state.pattern.instrument_slots[0]
                    .plocks
                    .get(0, release_param_idx),
                None
            );
            assert!(
                (state.pattern.instrument_slots[0]
                    .defaults
                    .get(release_param_idx))
                .abs()
                    < 1e-6
            );
            assert_eq!(
                state.pattern.effect_chains[0][0]
                    .plocks
                    .get(0, filter_mode_param_idx),
                Some(1.0)
            );
        });
    }

    #[test]
    fn scheduler_phase3a_demo_live_edits_drive_pitch_and_sampler_speed() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(1);
            state.pattern.patterns[0].set_step_active(0, true);

            let sampler_desc = EffectDescriptor::builtin_sampler();
            let speed_param_idx = sampler_desc
                .params
                .iter()
                .position(|param| param.name == "speed")
                .expect("sampler speed param");
            state.pattern.instrument_slots[0].apply_descriptor(&sampler_desc, 12);
            state.set_scratch_runtime_descriptors(vec![Vec::new()], vec![sampler_desc.clone()]);

            let mut scratch = lisp_host::ScratchControlRuntime::new(
                Arc::clone(&state),
                vec![Vec::new()],
                vec![sampler_desc],
                0,
                0,
            );
            let script_path = crate::app_paths::app_paths().scripts_dir().join("processes/process-phase3a-ports-demo.lisp");
            let source = std::fs::read_to_string(&script_path).expect("read Phase 3A process demo");
            scratch
                .eval_source_at_path(script_path, &source)
                .expect("load Phase 3A process demo");
            scratch
                .eval("(phase3a-port-writer-h :pitch 4)")
                .expect("live edit pitch inlet");
            scratch
                .eval("(phase3a-port-writer-h :speed 0.75)")
                .expect("live edit speed inlet");

            let events = schedule_process_fixture(&state, scratch);
            match first_resolved_trigger(&events) {
                ScheduledEventKind::ResolvedTrigger {
                    resolved,
                    instrument_params,
                    sampler_params,
                    ..
                } => {
                    assert!((resolved.transpose - 4.0).abs() < 1e-6, "{resolved:?}");
                    assert!(instrument_params.iter().any(|param| {
                        param.target == ScheduledInstrumentParamTarget::Synth
                            && param.idx == crate::instruments::sampler::PARAM_SPEED
                            && (param.value - 2.0).abs() < 1e-6
                    }));
                    assert!(
                        (sampler_params.playback_speed - 2.0).abs() < 1e-6,
                        "{sampler_params:?}"
                    );
                }
                other => panic!("expected resolved trigger, got {other:?}"),
            }

            assert_eq!(
                state.pattern.step_data[0].get(0, StepParam::Transpose),
                StepParam::Transpose.default_value()
            );
            assert_eq!(
                state.pattern.instrument_slots[0]
                    .plocks
                    .get(0, speed_param_idx),
                None
            );
            assert!(
                (state.pattern.instrument_slots[0]
                    .defaults
                    .get(speed_param_idx)
                    - 1.0)
                    .abs()
                    < 1e-6
            );
        });
    }

    #[test]
    fn scheduler_lookahead_routes_lisp_graph_seed_and_propagation_through_midi_fx() {
        std::thread::Builder::new()
            .name("scheduler-routing-harness".to_string())
            .stack_size(super::SCHEDULER_THREAD_STACK_SIZE)
            .spawn(|| scheduler_lookahead_routes_lisp_graph_seed_and_propagation_through_midi_fx_body(0.0))
            .expect("spawn scheduler routing harness")
            .join()
            .expect("scheduler routing harness panicked");
    }

    /// Node process patches (docs/graph-node-processes-spec.md). The track-0
    /// seed deposits along node 0's out-edge (node 0 is only the source). A
    /// shift on node 1 rides the scatter into nodes 2 and 3; a veto on node 2
    /// mutes its emission only, so node 3 still fires with the shifted note.
    #[test]
    fn node_process_patch_shift_rides_scatter_and_veto_mutes_only_the_emission() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                3,
                (0..3).map(|_| default_empty_effect_chain()).collect(),
            ));
            state.toggle_play();
            state.toggle_step_and_clear_plocks(0, 0);
            state.set_step_param(0, 0, StepParam::Transpose, 2.0);

            publish_test_graph_sequencer(
                Arc::clone(&state),
                r#"
                (def-sequencer "node-patch-graph"
                  :shape (line 4)
                  :energy-decay 1
                  :reset-every 0
                  :seed-on-reset 0
                  :max-poly 8
                  :max-poly-selection :deterministic
                  :duration (steps 1)
                  (def-node nrn
                    :resolution :16
                    :delay 1
                    :quantize :16
                    :route 1
                    :seed-from 0
                    :reduce :sum
                    :params ((threshold :float 0 4 :default 0.5))
                    :state ((energy :leak (per-step :energy-decay)))
                    :update (if (>= (energy) (param :threshold))
                              (emit :note (in-note) :vel (in-vel))
                              false))
                  (edges
                    :from nrn
                    :to nrn
                    :topology (all-to-all)
                    :gather (edge :weight)
                    :params ((weight :float -1 1 :default 0))))
                "#,
            );
            let published = state
                .published_sequencers()
                .into_iter()
                .find(|seq| seq.name == "node-patch-graph")
                .expect("published graph");
            let manifest = published.graph.as_ref().expect("graph manifest");
            let edge_group = crate::graph::edge_set_group_id(&manifest.edge_sets[0]);
            let slot = |id: u64, class: &str| crate::process::TrackProcessSlot {
                instance_id: crate::process::ProcessInstanceId(id),
                instance_name: None,
                class_name: class.to_string(),
                enabled: true,
                project_layer: false,
                inlets: Default::default(),
                lanes: Default::default(),
                fanout: Default::default(),
                unbound_ports: Default::default(),
                expr_source: None,
                owner_instance: None,
                bindings: Default::default(),
            };
            let intrinsic = |instance: usize,
                             seed: Option<ProjectGraphSeedFrom>,
                             chain: Option<crate::process::TrackProcessChain>| {
                ProjectGraphNodeIntrinsicOverride {
                    group: "nrn".to_string(),
                    instance,
                    resolution: None,
                    delay_steps: None,
                    quantize: None,
                    route: None,
                    route_variant: None,
                    seed_from: seed,
                    seed_on_reset: None,
                    duration: None,
                    swing: None,
                    neural_group: None,
                    process_chain: chain,
                }
            };
            state
                .edit_current_graph_overrides(|graphs| {
                    graphs.push(ProjectGraphOverrides {
                        sequencer_id: published.id,
                        sequencer_name: published.name.clone(),
                        owner_rack: None,
                        node_intrinsics: vec![
                            intrinsic(0, None, None),
                            intrinsic(
                                1,
                                Some(ProjectGraphSeedFrom::Tracks(Vec::new())),
                                Some(crate::process::TrackProcessChain {
                                    slots: vec![slot(9001, "node-shift-test")],
                                }),
                            ),
                            intrinsic(
                                2,
                                Some(ProjectGraphSeedFrom::Tracks(Vec::new())),
                                Some(crate::process::TrackProcessChain {
                                    slots: vec![slot(9002, "node-mute-test")],
                                }),
                            ),
                            intrinsic(3, Some(ProjectGraphSeedFrom::Tracks(Vec::new())), None),
                        ],
                        node_params: Vec::new(),
                        edge_params: vec![
                            ProjectGraphEdgeParamOverride {
                                group: edge_group.clone(),
                                from: 0,
                                to: 1,
                                param: "weight".to_string(),
                                value: 1.0,
                            },
                            ProjectGraphEdgeParamOverride {
                                group: edge_group.clone(),
                                from: 1,
                                to: 2,
                                param: "weight".to_string(),
                                value: 1.0,
                            },
                            ProjectGraphEdgeParamOverride {
                                group: edge_group,
                                from: 2,
                                to: 3,
                                param: "weight".to_string(),
                                value: 1.0,
                            },
                        ],
                        reset_every_beats: None,
                        max_poly: None,
                        max_poly_selection: None,
                        node_count: None,
                        group_gain: None,
                        group_coupling: None,
                        group_trace_decay: None,
                        group_coupling_scale: None,
                        group_excite_floor: None,
                    });
                    Ok(())
                })
                .expect("install node patch overrides");

            let snapshot = state.publish_scheduler_snapshot();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let manifests = state
                .published_sequencers()
                .into_iter()
                .filter_map(|seq| seq.graph)
                .collect::<Vec<_>>();
            reconcile_graph_runtimes(
                manifests,
                &snapshot.graph_overrides,
                &[],
                &mut scheduler.graph_runtimes,
                &mut scheduler.graph_manifests,
                scheduler.clock.total_beats,
            );
            let mut scratch = lisp_host::scratch_runtime_with_fallbacks(Arc::clone(&state), 0, 0);
            scratch
                .eval(&lisp_host::load_midi_fx_library_source())
                .expect("load MIDI FX library");
            scratch
                .eval(
                    r#"
                    (def-process node-shift-test
                      :target (step-param :transpose)
                      :run (target-add! 7))
                    (def-process node-mute-test
                      :run (veto!))
                    "#,
                )
                .expect("define node patch processes");
            scheduler
                .process_runtime
                .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
            let mut scratch_runtime = Some(scratch);
            let queue = ScheduledEventQueue::<64>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let samples_per_quarter = 48_000.0 * 60.0 / snapshot.transport.bpm as f64;
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                48_000,
                48_000,
                12_000,
                samples_per_quarter,
                0,
                false,
                false,
            );
            let events = observed_triggers(&queue);
            let mut network: Vec<(u64, f32)> = events
                .iter()
                .filter(|event| event.kind == ScheduledTriggerKind::Network && event.track == 1)
                .map(|event| (event.sample_time, event.transpose))
                .collect();
            network.sort_by_key(|(sample, _)| *sample);
            assert_eq!(
                network.len(),
                2,
                "node 1 and node 3 emit, muted node 2 does not: {events:#?}"
            );
            assert!(
                network.iter().all(|(_, transpose)| (*transpose - 9.0).abs() < 1e-6),
                "seed 2 + node 1's +7 rides the scatter through the muted node: {network:?}"
            );
            assert!(network[1].0 > network[0].0, "node 3 fires after node 1: {network:?}");
        });
    }

    /// seed deposits along node 0's out-edge (node 0 is only the source). A
    /// shift on node 1 rides the scatter into nodes 2 and 3; a veto on node 2
    /// mutes its emission only, so node 3 still fires with the shifted note.
    #[test]
    fn node_process_patch_builtin_prob_mask_vetoes_at_zero_probability() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                3,
                (0..3).map(|_| default_empty_effect_chain()).collect(),
            ));
            state.toggle_play();
            state.toggle_step_and_clear_plocks(0, 0);
            state.set_step_param(0, 0, StepParam::Transpose, 2.0);

            publish_test_graph_sequencer(
                Arc::clone(&state),
                r#"
                (def-sequencer "node-patch-graph"
                  :shape (line 4)
                  :energy-decay 1
                  :reset-every 0
                  :seed-on-reset 0
                  :max-poly 8
                  :max-poly-selection :deterministic
                  :duration (steps 1)
                  (def-node nrn
                    :resolution :16
                    :delay 1
                    :quantize :16
                    :route 1
                    :seed-from 0
                    :reduce :sum
                    :params ((threshold :float 0 4 :default 0.5))
                    :state ((energy :leak (per-step :energy-decay)))
                    :update (if (>= (energy) (param :threshold))
                              (emit :note (in-note) :vel (in-vel))
                              false))
                  (edges
                    :from nrn
                    :to nrn
                    :topology (all-to-all)
                    :gather (edge :weight)
                    :params ((weight :float -1 1 :default 0))))
                "#,
            );
            let published = state
                .published_sequencers()
                .into_iter()
                .find(|seq| seq.name == "node-patch-graph")
                .expect("published graph");
            let manifest = published.graph.as_ref().expect("graph manifest");
            let edge_group = crate::graph::edge_set_group_id(&manifest.edge_sets[0]);
            let slot = |id: u64, class: &str| crate::process::TrackProcessSlot {
                instance_id: crate::process::ProcessInstanceId(id),
                instance_name: None,
                class_name: class.to_string(),
                enabled: true,
                project_layer: false,
                inlets: Default::default(),
                lanes: Default::default(),
                fanout: Default::default(),
                unbound_ports: Default::default(),
                expr_source: None,
                owner_instance: None,
                bindings: Default::default(),
            };
            let intrinsic = |instance: usize,
                             seed: Option<ProjectGraphSeedFrom>,
                             chain: Option<crate::process::TrackProcessChain>| {
                ProjectGraphNodeIntrinsicOverride {
                    group: "nrn".to_string(),
                    instance,
                    resolution: None,
                    delay_steps: None,
                    quantize: None,
                    route: None,
                    route_variant: None,
                    seed_from: seed,
                    seed_on_reset: None,
                    duration: None,
                    swing: None,
                    neural_group: None,
                    process_chain: chain,
                }
            };
            state
                .edit_current_graph_overrides(|graphs| {
                    graphs.push(ProjectGraphOverrides {
                        sequencer_id: published.id,
                        sequencer_name: published.name.clone(),
                        owner_rack: None,
                        node_intrinsics: vec![
                            intrinsic(0, None, None),
                            intrinsic(
                                1,
                                Some(ProjectGraphSeedFrom::Tracks(Vec::new())),
                                Some(crate::process::TrackProcessChain {
                                    slots: vec![slot(9001, "node-shift-test")],
                                }),
                            ),
                            intrinsic(
                                2,
                                Some(ProjectGraphSeedFrom::Tracks(Vec::new())),
                                Some(crate::process::TrackProcessChain {
                                    slots: vec![{ let mut s = slot(9002, "prob-mask"); s.inlets.insert("prob".to_string(), crate::process::ProcessLiteral::Number(0.0)); s }],
                                }),
                            ),
                            intrinsic(3, Some(ProjectGraphSeedFrom::Tracks(Vec::new())), None),
                        ],
                        node_params: Vec::new(),
                        edge_params: vec![
                            ProjectGraphEdgeParamOverride {
                                group: edge_group.clone(),
                                from: 0,
                                to: 1,
                                param: "weight".to_string(),
                                value: 1.0,
                            },
                            ProjectGraphEdgeParamOverride {
                                group: edge_group.clone(),
                                from: 1,
                                to: 2,
                                param: "weight".to_string(),
                                value: 1.0,
                            },
                            ProjectGraphEdgeParamOverride {
                                group: edge_group,
                                from: 2,
                                to: 3,
                                param: "weight".to_string(),
                                value: 1.0,
                            },
                        ],
                        reset_every_beats: None,
                        max_poly: None,
                        max_poly_selection: None,
                        node_count: None,
                        group_gain: None,
                        group_coupling: None,
                        group_trace_decay: None,
                        group_coupling_scale: None,
                        group_excite_floor: None,
                    });
                    Ok(())
                })
                .expect("install node patch overrides");

            let snapshot = state.publish_scheduler_snapshot();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let manifests = state
                .published_sequencers()
                .into_iter()
                .filter_map(|seq| seq.graph)
                .collect::<Vec<_>>();
            reconcile_graph_runtimes(
                manifests,
                &snapshot.graph_overrides,
                &[],
                &mut scheduler.graph_runtimes,
                &mut scheduler.graph_manifests,
                scheduler.clock.total_beats,
            );
            let mut scratch = lisp_host::scratch_runtime_with_fallbacks(Arc::clone(&state), 0, 0);
            scratch
                .eval(&lisp_host::load_midi_fx_library_source())
                .expect("load MIDI FX library");
            scratch
                .eval(&lisp_host::load_process_library_source())
                .expect("load builtin process library");
            scratch
                .eval(
                    r#"
                    (def-process node-shift-test
                      :target (step-param :transpose)
                      :run (target-add! 7))
                    "#,
                )
                .expect("define node patch processes");
            scheduler
                .process_runtime
                .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
            let mut scratch_runtime = Some(scratch);
            let queue = ScheduledEventQueue::<64>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let samples_per_quarter = 48_000.0 * 60.0 / snapshot.transport.bpm as f64;
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                48_000,
                48_000,
                12_000,
                samples_per_quarter,
                0,
                false,
                false,
            );
            let events = observed_triggers(&queue);
            let mut network: Vec<(u64, f32)> = events
                .iter()
                .filter(|event| event.kind == ScheduledTriggerKind::Network && event.track == 1)
                .map(|event| (event.sample_time, event.transpose))
                .collect();
            network.sort_by_key(|(sample, _)| *sample);
            assert_eq!(
                network.len(),
                2,
                "node 1 and node 3 emit, muted node 2 does not: {events:#?}"
            );
            assert!(
                network.iter().all(|(_, transpose)| (*transpose - 9.0).abs() < 1e-6),
                "seed 2 + node 1's +7 rides the scatter through the muted node: {network:?}"
            );
            assert!(network[1].0 > network[0].0, "node 3 fires after node 1: {network:?}");
        });
    }

    #[test]
    fn node_process_patch_prob_mask_added_through_natives_vetoes() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                3,
                (0..3).map(|_| default_empty_effect_chain()).collect(),
            ));
            state.toggle_play();
            state.toggle_step_and_clear_plocks(0, 0);
            state.set_step_param(0, 0, StepParam::Transpose, 2.0);

            publish_test_graph_sequencer(
                Arc::clone(&state),
                r#"
                (def-sequencer "node-patch-graph"
                  :shape (line 4)
                  :energy-decay 1
                  :reset-every 0
                  :seed-on-reset 0
                  :max-poly 8
                  :max-poly-selection :deterministic
                  :duration (steps 1)
                  (def-node nrn
                    :resolution :16
                    :delay 1
                    :quantize :16
                    :route 1
                    :seed-from 0
                    :reduce :sum
                    :params ((threshold :float 0 4 :default 0.5))
                    :state ((energy :leak (per-step :energy-decay)))
                    :update (if (>= (energy) (param :threshold))
                              (emit :note (in-note) :vel (in-vel))
                              false))
                  (edges
                    :from nrn
                    :to nrn
                    :topology (all-to-all)
                    :gather (edge :weight)
                    :params ((weight :float -1 1 :default 0))))
                "#,
            );
            let published = state
                .published_sequencers()
                .into_iter()
                .find(|seq| seq.name == "node-patch-graph")
                .expect("published graph");
            let manifest = published.graph.as_ref().expect("graph manifest");
            let edge_group = crate::graph::edge_set_group_id(&manifest.edge_sets[0]);
            let slot = |id: u64, class: &str| crate::process::TrackProcessSlot {
                instance_id: crate::process::ProcessInstanceId(id),
                instance_name: None,
                class_name: class.to_string(),
                enabled: true,
                project_layer: false,
                inlets: Default::default(),
                lanes: Default::default(),
                fanout: Default::default(),
                unbound_ports: Default::default(),
                expr_source: None,
                owner_instance: None,
                bindings: Default::default(),
            };
            let intrinsic = |instance: usize,
                             seed: Option<ProjectGraphSeedFrom>,
                             chain: Option<crate::process::TrackProcessChain>| {
                ProjectGraphNodeIntrinsicOverride {
                    group: "nrn".to_string(),
                    instance,
                    resolution: None,
                    delay_steps: None,
                    quantize: None,
                    route: None,
                    route_variant: None,
                    seed_from: seed,
                    seed_on_reset: None,
                    duration: None,
                    swing: None,
                    neural_group: None,
                    process_chain: chain,
                }
            };
            state
                .edit_current_graph_overrides(|graphs| {
                    graphs.push(ProjectGraphOverrides {
                        sequencer_id: published.id,
                        sequencer_name: published.name.clone(),
                        owner_rack: None,
                        node_intrinsics: vec![
                            intrinsic(0, None, None),
                            intrinsic(
                                1,
                                Some(ProjectGraphSeedFrom::Tracks(Vec::new())),
                                Some(crate::process::TrackProcessChain {
                                    slots: vec![slot(9001, "node-shift-test")],
                                }),
                            ),
                            intrinsic(
                                2,
                                Some(ProjectGraphSeedFrom::Tracks(Vec::new())),
                                None,
                            ),
                            intrinsic(3, Some(ProjectGraphSeedFrom::Tracks(Vec::new())), None),
                        ],
                        node_params: Vec::new(),
                        edge_params: vec![
                            ProjectGraphEdgeParamOverride {
                                group: edge_group.clone(),
                                from: 0,
                                to: 1,
                                param: "weight".to_string(),
                                value: 1.0,
                            },
                            ProjectGraphEdgeParamOverride {
                                group: edge_group.clone(),
                                from: 1,
                                to: 2,
                                param: "weight".to_string(),
                                value: 1.0,
                            },
                            ProjectGraphEdgeParamOverride {
                                group: edge_group,
                                from: 2,
                                to: 3,
                                param: "weight".to_string(),
                                value: 1.0,
                            },
                        ],
                        reset_every_beats: None,
                        max_poly: None,
                        max_poly_selection: None,
                        node_count: None,
                        group_gain: None,
                        group_coupling: None,
                        group_trace_decay: None,
                        group_coupling_scale: None,
                        group_excite_floor: None,
                    });
                    Ok(())
                })
                .expect("install node patch overrides");
            {
                // The app's UI scratch runtime publishes the builtin process
                // defs when it loads the library; do the same before the
                // natives look a class up.
                let mut publisher = lisp_host::scratch_runtime_with_fallbacks(Arc::clone(&state), 0, 0);
                publisher
                    .eval(&lisp_host::load_process_library_source())
                    .expect("publish builtin process library");
                state.publish_process_authoring(
                    publisher.process_authoring_snapshot().to_published().expect("publishable"),
                );
                let mut ui = Runtime::new();
                crate::lisp_host::register_graph_authoring_natives(&mut ui, Arc::clone(&state));
                let id = ui
                    .eval_str("(graph-node-process-add \"node-patch-graph\" 2 \"prob-mask\")")
                    .expect("add prob-mask through the native");
                let Some(Value::Number(id)) = id else { panic!("add returns id: {id:?}") };
                ui.eval_str(&format!("(graph-node-process-inlet \"node-patch-graph\" 2 {id} :prob 0.0)"))
                    .expect("set prob through the native");
            }

            let snapshot = state.publish_scheduler_snapshot();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let manifests = state
                .published_sequencers()
                .into_iter()
                .filter_map(|seq| seq.graph)
                .collect::<Vec<_>>();
            reconcile_graph_runtimes(
                manifests,
                &snapshot.graph_overrides,
                &[],
                &mut scheduler.graph_runtimes,
                &mut scheduler.graph_manifests,
                scheduler.clock.total_beats,
            );
            let mut scratch = lisp_host::scratch_runtime_with_fallbacks(Arc::clone(&state), 0, 0);
            scratch
                .eval(&lisp_host::load_midi_fx_library_source())
                .expect("load MIDI FX library");
            scratch
                .eval(&lisp_host::load_process_library_source())
                .expect("load builtin process library");
            scratch
                .eval(
                    r#"
                    (def-process node-shift-test
                      :target (step-param :transpose)
                      :run (target-add! 7))
                    "#,
                )
                .expect("define node patch processes");
            scheduler
                .process_runtime
                .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
            let mut scratch_runtime = Some(scratch);
            let queue = ScheduledEventQueue::<64>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let samples_per_quarter = 48_000.0 * 60.0 / snapshot.transport.bpm as f64;
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                48_000,
                48_000,
                12_000,
                samples_per_quarter,
                0,
                false,
                false,
            );
            let events = observed_triggers(&queue);
            let mut network: Vec<(u64, f32)> = events
                .iter()
                .filter(|event| event.kind == ScheduledTriggerKind::Network && event.track == 1)
                .map(|event| (event.sample_time, event.transpose))
                .collect();
            network.sort_by_key(|(sample, _)| *sample);
            assert_eq!(
                network.len(),
                2,
                "node 1 and node 3 emit, muted node 2 does not: {events:#?}"
            );
            assert!(
                network.iter().all(|(_, transpose)| (*transpose - 9.0).abs() < 1e-6),
                "seed 2 + node 1's +7 rides the scatter through the muted node: {network:?}"
            );
            assert!(network[1].0 > network[0].0, "node 3 fires after node 1: {network:?}");
        });
    }

    /// The alez.neural variable-reset graph verbatim (shared by the node-patch
    /// harness and the rack groove tests).
    const VARIABLE_RESET_SOURCE: &str = r#"
                (def-sequencer "variable-reset"
                  :shape (line :default 8 :min 1 :max 16)
                  :energy-decay 0.992
                  :reset-every (bars 4)
                  :seed-on-reset 0
                  :max-poly 4
                  ;; Which fires survive when more than :max-poly land in one boundary. Options:
                  ;; :deterministic :propagation :random :markov :loudest :lowest-transpose :highest-transpose
                  ;; :seed-first (seed-originated fires win their slots before neural-only ones).
                  :max-poly-selection :propagation
                  :duration (steps 1)
                  
                  (def-node nrn
                    :resolution :16
                    :delay 1
                    :quantize :16
                    :route 0
                    :seed-from ()
                    :reduce :sum
                    ;; :reduce folds the ENERGY of coinciding inputs; :event folds the PAYLOAD
                    ;; (note/velocity). :loudest keeps the highest-velocity arrival, so a full-velocity
                    ;; seed punches through instead of being clobbered by a decayed neural hit (the old
                    ;; :newest = last-writer-wins behavior). Options: :newest :loudest :seed-priority
                    ;; :strongest.
                    :event :newest
                    :params ((threshold :float 0 4 :default 0.55)
                      (global-transpose :int -48 48 :default 0)
                      (transpose :int -48 48 :default 0)
                      (transpose-reset :int 0 1 :default 0)
                      (dur-factor :float 0 8 :default 1)
                      (vel-decay :float 0 2 :default 0.9)
                      (vel-reset :int 0 1 :default 0)
                      (dampening :float 0 1 :default 0.14)
                      (recovery :float 0 1 :default 0.94))
                    :state ((energy :leak (per-step :energy-decay)))
                    ;; Fire when energy clears threshold. The else-branch returns nil (no fire).
                    :update (if (>= (energy) (param :threshold))
                      (do
                        (dampen-incoming (param :dampening))
                        (emit :note (+ (param :global-transpose)
                            (if (>= (param :transpose-reset) 1)
                              (param :transpose)
                              (+ (in-note) (param :transpose))))
                          :dur (* (delay) (param :dur-factor))
                          :vel  (if (>= (param :vel-reset) 1)
                            1
                            (* (in-vel) (param :vel-decay)))))
                      (recover-incoming (param :recovery))))
                  
                  (edges
                    :from nrn
                    :to nrn
                    :topology (all-to-all)
                    :gather (- (edge :weight) (edge :dampening))
                    :params ((weight :float -1 1 :default 0.0)
                      (dampening :float 0 1 :default 0))))
                "#;

    /// The alez.neural variable-reset graph verbatim, node 1 patched through
    /// the UI natives with `prob-mask` at `prob`; returns node 1's hit count.
    fn variable_reset_track1_hits_with_prob_mask(prob: f64) -> usize {
        variable_reset_track1_hits_with_prob_mask_over_seconds(prob, 4)
    }

    fn variable_reset_track1_hits_with_prob_mask_over_seconds(prob: f64, seconds: u64) -> usize {
        variable_reset_track1_transposes(prob, seconds, "", &[]).len()
    }

    /// A cable the node patch tests lay on node 1 after `extra` runs,
    /// straight on the chain (the `graph-node-process-map` / `-wire` natives
    /// went, eseq-0l17.81). Slots are named by their index in the list of
    /// slot ids `extra` returns.
    #[derive(Clone, Copy)]
    enum Cable {
        /// Map slot `.0`'s port `.1` onto fire payload field `.2`.
        Map(usize, &'static str, &'static str),
        /// Wire slot `.0`'s port `.1` into slot `.2`'s inlet `.3`.
        Wire(usize, &'static str, usize, &'static str),
    }

    /// Node 1's emitted transposes; `extra` is more UI-native Lisp run after
    /// the prob-mask slot is installed (`g` = graph handle, `id` = its slot),
    /// returning the ids `cables` name.
    fn variable_reset_track1_transposes(
        prob: f64,
        seconds: u64,
        extra: &'static str,
        cables: &'static [Cable],
    ) -> Vec<f32> {
        variable_reset_track1_hits(prob, seconds, extra, cables).into_iter().map(|(_, t)| t).collect()
    }

    /// Node 1's emissions as (sample time, transpose), in time order.
    fn variable_reset_track1_hits(
        prob: f64,
        seconds: u64,
        extra: &'static str,
        cables: &'static [Cable],
    ) -> Vec<(u64, f32)> {
        run_with_scheduler_stack(move || {
            let state = Arc::new(SequencerState::new(
                3,
                (0..3).map(|_| default_empty_effect_chain()).collect(),
            ));
            state.toggle_play();
            state.toggle_step_and_clear_plocks(0, 0);
            state.set_step_param(0, 0, StepParam::Transpose, 2.0);

            publish_test_graph_sequencer(
                Arc::clone(&state),
                VARIABLE_RESET_SOURCE,
            );
            let published = state
                .published_sequencers()
                .into_iter()
                .find(|seq| seq.name == "variable-reset")
                .expect("published graph");
            let manifest = published.graph.as_ref().expect("graph manifest");
            let edge_group = crate::graph::edge_set_group_id(&manifest.edge_sets[0]);
            let slot = |id: u64, class: &str| crate::process::TrackProcessSlot {
                instance_id: crate::process::ProcessInstanceId(id),
                instance_name: None,
                class_name: class.to_string(),
                enabled: true,
                project_layer: false,
                inlets: Default::default(),
                lanes: Default::default(),
                fanout: Default::default(),
                unbound_ports: Default::default(),
                expr_source: None,
                owner_instance: None,
                bindings: Default::default(),
            };
            let intrinsic = |instance: usize,
                             seed: Option<ProjectGraphSeedFrom>,
                             chain: Option<crate::process::TrackProcessChain>| {
                ProjectGraphNodeIntrinsicOverride {
                    group: "nrn".to_string(),
                    instance,
                    resolution: None,
                    delay_steps: None,
                    quantize: None,
                    route: None,
                    route_variant: None,
                    seed_from: seed,
                    seed_on_reset: None,
                    duration: None,
                    swing: None,
                    neural_group: None,
                    process_chain: chain,
                }
            };
            state
                .edit_current_graph_overrides(|graphs| {
                    graphs.push(ProjectGraphOverrides {
                        sequencer_id: published.id,
                        sequencer_name: published.name.clone(),
                        owner_rack: None,
                        node_intrinsics: vec![
                            {
                                let mut i = intrinsic(0, Some(ProjectGraphSeedFrom::Tracks(vec![0])), None);
                                i.route = Some(ProjectGraphRouteOverride::Track(0));
                                i
                            },
                            {
                                let mut i = intrinsic(1, None, None);
                                i.route = Some(ProjectGraphRouteOverride::Track(1));
                                i
                            },
                        ],
                        node_params: Vec::new(),
                        edge_params: vec![ProjectGraphEdgeParamOverride {
                            group: edge_group,
                            from: 0,
                            to: 1,
                            param: "weight".to_string(),
                            value: 1.0,
                        }],
                        reset_every_beats: None,
                        max_poly: None,
                        max_poly_selection: None,
                        node_count: None,
                        group_gain: None,
                        group_coupling: None,
                        group_trace_decay: None,
                        group_coupling_scale: None,
                        group_excite_floor: None,
                    });
                    Ok(())
                })
                .expect("install node patch overrides");
            {
                // The app's UI scratch runtime publishes the builtin process
                // defs when it loads the library; do the same before the
                // natives look a class up.
                let mut publisher = lisp_host::scratch_runtime_with_fallbacks(Arc::clone(&state), 0, 0);
                publisher
                    .eval(&lisp_host::load_process_library_source())
                    .expect("publish builtin process library");
                state.publish_process_authoring(
                    publisher.process_authoring_snapshot().to_published().expect("publishable"),
                );
                let mut ui = Runtime::new();
                crate::lisp_host::register_graph_authoring_natives(&mut ui, Arc::clone(&state));
                let id = ui
                    .eval_str("(graph-node-process-add \"variable-reset\" 1 \"prob-mask\")")
                    .expect("add prob-mask through the native");
                let Some(Value::Number(id)) = id else { panic!("add returns id: {id:?}") };
                ui.eval_str(&format!("(graph-node-process-inlet \"variable-reset\" 1 {id} :prob {prob})"))
                    .expect("set prob through the native");
                if !extra.is_empty() {
                    let ids = ui
                        .eval_str(&format!("(let ((g \"variable-reset\") (id {id})) {extra})"))
                        .expect("extra node patch setup");
                    let ids: Vec<u64> = match ids {
                        Some(Value::List(items)) => items
                            .iter()
                            .map(|item| match *item.borrow() {
                                Value::Number(id) => id as u64,
                                ref other => panic!("a slot id: {other:?}"),
                            })
                            .collect(),
                        _ => Vec::new(),
                    };
                    use crate::lisp_host::graph_test_api as graph_api;
                    for cable in cables {
                        match *cable {
                            Cable::Map(slot, port, param) => {
                                graph_api::map(&state, "variable-reset", 1, ids[slot], port, Some(param));
                            }
                            Cable::Wire(from, port, to, inlet) => {
                                graph_api::wire(&state, "variable-reset", 1, ids[from], port, ids[to], inlet);
                            }
                        }
                    }
                }
            }

            let snapshot = state.publish_scheduler_snapshot();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let manifests = state
                .published_sequencers()
                .into_iter()
                .filter_map(|seq| seq.graph)
                .collect::<Vec<_>>();
            reconcile_graph_runtimes(
                manifests,
                &snapshot.graph_overrides,
                &[],
                &mut scheduler.graph_runtimes,
                &mut scheduler.graph_manifests,
                scheduler.clock.total_beats,
            );
            let mut scratch = lisp_host::scratch_runtime_with_fallbacks(Arc::clone(&state), 0, 0);
            scratch
                .eval(&lisp_host::load_midi_fx_library_source())
                .expect("load MIDI FX library");
            scratch
                .eval(&lisp_host::load_process_library_source())
                .expect("load builtin process library");
            scratch
                .eval(
                    r#"
                    (def-process node-shift-test
                      :target (step-param :transpose)
                      :run (target-add! 7))
                    "#,
                )
                .expect("define node patch processes");
            scheduler
                .process_runtime
                .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
            let mut scratch_runtime = Some(scratch);
            let queue = ScheduledEventQueue::<64>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let samples_per_quarter = 48_000.0 * 60.0 / snapshot.transport.bpm as f64;
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                48_000 * seconds,
                48_000 * seconds as u32,
                12_000,
                samples_per_quarter,
                0,
                false,
                false,
            );
            let events = observed_triggers(&queue);
            let mut hits: Vec<(u64, f32)> = events
                .iter()
                .filter(|e| e.kind == ScheduledTriggerKind::Network && e.track == 1)
                .map(|e| (e.sample_time, e.transpose))
                .collect();
            hits.sort_by_key(|(sample, _)| *sample);
            hits
        })
    }

    /// `reset` both ways on a self-feeding node 1: with trigger high every
    /// fire resets the graph after it commits, so the self-loop dies and the
    /// node only fires when the track re-seeds it each bar; `fired` wired
    /// into `acc.reset` restarts the count, so the mapped transpose stays at
    /// seed 2 + 1 instead of climbing.
    #[test]
    fn node_process_patch_reset_trigger_and_fired_port() {
        let climbing = variable_reset_track1_hits(
            1.0,
            8,
            r#"(let ((acc (graph-node-process-add g 1 "lane-acc")))
                 (do
                   (graph-edge g :from 1 :to 1 :weight 1)
                   (graph-node-process-inlet g 1 acc :amount 1)
                   (list acc)))"#,
            &[Cable::Map(0, "out", "transpose")],
        );
        assert!(climbing.len() >= 3, "self-loop keeps firing: {climbing:?}");
        assert!(climbing[1].0 - climbing[0].0 < 96_000, "self-loop re-fires within the bar: {climbing:?}");
        // The write rides the propagation, so on a self-loop the count compounds.
        assert!(climbing[1].1 > climbing[0].1, "acc climbs without a reset: {climbing:?}");

        let resetting = variable_reset_track1_hits(
            1.0,
            8,
            r#"(let ((rst (graph-node-process-add g 1 "neural-reset"))
                     (acc (graph-node-process-add g 1 "lane-acc")))
                 (do
                   (graph-edge g :from 1 :to 1 :weight 1)
                   (graph-node-process-inlet g 1 rst :trigger 1)
                   (graph-node-process-inlet g 1 acc :amount 1)
                   (list rst acc)))"#,
            &[Cable::Wire(0, "fired", 1, "reset"), Cable::Map(1, "out", "transpose")],
        );
        assert!(resetting.len() >= 2, "the track re-seeds node 1 each bar: {resetting:?}");
        let gaps: Vec<u64> = resetting.windows(2).map(|w| w[1].0 - w[0].0).collect();
        assert!(gaps.iter().all(|gap| *gap >= 96_000), "reset kills the self-loop, one hit per bar: {resetting:?}");
        assert!(
            resetting.iter().all(|(_, t)| (t - 3.0).abs() < 1e-6),
            "fired -> acc.reset restarts the count each bar: {resetting:?}"
        );
    }

    /// The periodic bar reset (variable-reset: every 4 bars = 16 beats =
    /// sample 768000 at 120 bpm) also raises `fired`: with `fired` wired into
    /// `acc.reset` the count restarts there, so the first hit after the reset
    /// is seed 2 + 1 again instead of the climbing value.
    #[test]
    fn node_process_patch_reset_fired_on_the_periodic_bar_reset() {
        let hits = variable_reset_track1_hits(
            1.0,
            20,
            r#"(let ((rst (graph-node-process-add g 1 "neural-reset"))
                     (acc (graph-node-process-add g 1 "lane-acc")))
                 (do
                   (graph-node-process-inlet g 1 acc :amount 1)
                   (list rst acc)))"#,
            &[Cable::Wire(0, "fired", 1, "reset"), Cable::Map(1, "out", "transpose")],
        );
        let before: Vec<&(u64, f32)> = hits.iter().filter(|(s, _)| *s < 768_000).collect();
        let after: Vec<&(u64, f32)> = hits.iter().filter(|(s, _)| *s >= 768_000).collect();
        assert!(before.len() >= 2 && !after.is_empty(), "hits on both sides of the reset: {hits:?}");
        assert!(before.last().unwrap().1 > 3.0, "the count climbed before the reset: {before:?}");
        assert!((after[0].1 - 3.0).abs() < 1e-6, "first hit after the bar reset restarts the count: {after:?}");
    }

    /// `acc` (amount 1) mapped onto `delay`: node 1 feeds itself, and each
    /// fire's propagation waits the node delay (1) plus the running count, so
    /// successive self-hits sit 2, 3, 4 steps apart (6000 samples per node
    /// step here).
    #[test]
    fn node_process_patch_delay_write_stretches_successive_propagations() {
        let hits = variable_reset_track1_hits(
            1.0,
            8,
            r#"(let ((acc (graph-node-process-add g 1 "lane-acc")))
                 (do
                   (graph-edge g :from 1 :to 1 :weight 1)
                   (graph-node-process-inlet g 1 acc :amount 1)
                   (list acc)))"#,
            &[Cable::Map(0, "out", "delay")],
        );
        let gaps: Vec<u64> = hits.windows(2).map(|w| w[1].0 - w[0].0).collect();
        assert!(gaps.len() >= 3, "node 1 keeps re-firing itself: {hits:?}");
        assert_eq!(&gaps[..3], &[12_000, 18_000, 24_000], "gaps grow by one step per fire: {gaps:?} hits={hits:?}");
    }

    /// `neural-scale` snaps whatever earlier slots wrote: transpose +3 turns
    /// the seed note 2 into 5 (F), and C major pentatonic pulls it to 4 (E).
    /// With the gate low the note passes through unsnapped.
    #[test]
    fn node_process_patch_scale_snaps_the_written_transpose() {
        let snapped = variable_reset_track1_transposes(
            1.0,
            4,
            r#"(let ((xp (graph-node-process-add g 1 "neural-transpose"))
                     (sc (graph-node-process-add g 1 "neural-scale")))
                 (do
                   (graph-node-process-inlet g 1 xp :amount 3)
                   (graph-node-process-inlet g 1 sc :scale 9)
                   (graph-node-process-inlet g 1 sc :root 0)))"#,
            &[],
        );
        assert!(!snapped.is_empty() && snapped.iter().all(|t| (t - 4.0).abs() < 1e-6),
            "F snaps to E in C major pentatonic: {snapped:?}");
        let open = variable_reset_track1_transposes(
            1.0,
            4,
            r#"(let ((xp (graph-node-process-add g 1 "neural-transpose"))
                     (sc (graph-node-process-add g 1 "neural-scale")))
                 (do
                   (graph-node-process-inlet g 1 xp :amount 3)
                   (graph-node-process-inlet g 1 sc :scale 9)
                   (graph-node-process-inlet g 1 sc :gate 0)))"#,
            &[],
        );
        assert!(!open.is_empty() && open.iter().all(|t| (t - 5.0).abs() < 1e-6),
            "gate low leaves F alone: {open:?}");
    }

    /// A mappable port mapped onto the payload (its binding a step param):
    /// lane-count stepping by 5 with its `out` on :transpose adds 5, then 10,
    /// to the seed note 2 on successive node-1 fires.
    #[test]
    fn node_process_patch_mapped_port_writes_the_payload_transpose() {
        let transposes = variable_reset_track1_transposes(
            1.0,
            4,
            r#"(let ((count (graph-node-process-add g 1 "lane-count")))
                 (do
                   (graph-node-process-inlet g 1 count :step 5)
                   (graph-node-process-inlet g 1 count :hi 100)
                   (list count)))"#,
            &[Cable::Map(0, "out", "transpose")],
        );
        assert_eq!(transposes.len(), 2, "two node-1 fires in 4s: {transposes:?}");
        assert!((transposes[0] - 7.0).abs() < 1e-6 && (transposes[1] - 12.0).abs() < 1e-6,
            "seed 2 + count 5, then + count 10: {transposes:?}");
    }

    #[test]
    fn node_process_patch_prob_mask_on_variable_reset_package_graph() {
        let open = variable_reset_track1_hits_with_prob_mask(1.0);
        let masked = variable_reset_track1_hits_with_prob_mask(0.0);
        assert!(open > 0, "prob 1 lets node 1 emit: open={open}");
        assert_eq!(masked, 0, "prob 0 vetoes every node 1 emission: open={open} masked={masked}");
        // A node fires at the same bar position every cycle; the roll must
        // still differ per fire (bead eseq-waa9.7), so over many fires a
        // middling probability is neither all nor nothing.
        let half = variable_reset_track1_hits_with_prob_mask_over_seconds(0.5, 64);
        let open_long = variable_reset_track1_hits_with_prob_mask_over_seconds(1.0, 64);
        assert!(open_long >= 16, "enough fires to judge: {open_long}");
        assert!(
            half > 0 && half < open_long,
            "prob 0.5 rolls fresh per fire: half={half} of {open_long}"
        );
    }

    /// `lane-harmony :source -2` on node 2 follows neuron 1: node 1 emits 7
    /// (seed 2 + transpose 5); node 2 would emit 8 (its own +1) but snaps to
    /// neuron 1's pitch class, so every node-2 emission is 7.
    #[test]
    fn node_process_patch_harmony_follows_a_neuron_source() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                3,
                (0..3).map(|_| default_empty_effect_chain()).collect(),
            ));
            state.toggle_play();
            state.toggle_step_and_clear_plocks(0, 0);
            state.set_step_param(0, 0, StepParam::Transpose, 2.0);
            publish_test_graph_sequencer(
                Arc::clone(&state),
                r#"
                (def-sequencer "node-harmony-graph"
                  :shape (line 3)
                  :energy-decay 1
                  :reset-every 0
                  :seed-on-reset 0
                  :max-poly 8
                  :max-poly-selection :deterministic
                  :duration (steps 1)
                  (def-node nrn
                    :resolution :16
                    :delay 1
                    :quantize :16
                    :route 1
                    :seed-from 0
                    :reduce :sum
                    :params ((threshold :float 0 4 :default 0.5)
                             (transpose :int -48 48 :default 0))
                    :state ((energy :leak (per-step :energy-decay)))
                    :update (if (>= (energy) (param :threshold))
                              (emit :note (+ (in-note) (param :transpose)) :vel (in-vel))
                              false))
                  (edges
                    :from nrn
                    :to nrn
                    :topology (all-to-all)
                    :gather (edge :weight)
                    :params ((weight :float -1 1 :default 0))))
                "#,
            );
            let published = state
                .published_sequencers()
                .into_iter()
                .find(|seq| seq.name == "node-harmony-graph")
                .expect("published graph");
            let manifest = published.graph.as_ref().expect("graph manifest");
            let edge_group = crate::graph::edge_set_group_id(&manifest.edge_sets[0]);
            let mut harmony = crate::process::TrackProcessSlot {
                instance_id: crate::process::ProcessInstanceId(9201),
                instance_name: None,
                class_name: "lane-harmony".to_string(),
                enabled: true,
                project_layer: false,
                inlets: Default::default(),
                lanes: Default::default(),
                fanout: Default::default(),
                unbound_ports: Default::default(),
                expr_source: None,
                owner_instance: None,
                bindings: Default::default(),
            };
            harmony.inlets.insert("source".into(), crate::process::ProcessLiteral::Number(-2.0));
            harmony.inlets.insert("amount".into(), crate::process::ProcessLiteral::Number(1.0));
            let intrinsic = |instance: usize, seed: Option<ProjectGraphSeedFrom>, chain| {
                ProjectGraphNodeIntrinsicOverride {
                    group: "nrn".to_string(),
                    instance,
                    resolution: None,
                    delay_steps: None,
                    quantize: None,
                    route: None,
                    route_variant: None,
                    seed_from: seed,
                    seed_on_reset: None,
                    duration: None,
                    swing: None,
                    neural_group: None,
                    process_chain: chain,
                }
            };
            state
                .edit_current_graph_overrides(|graphs| {
                    graphs.push(ProjectGraphOverrides {
                        sequencer_id: published.id,
                        sequencer_name: published.name.clone(),
                        owner_rack: None,
                        node_intrinsics: vec![
                            intrinsic(0, None, None),
                            intrinsic(1, Some(ProjectGraphSeedFrom::Tracks(Vec::new())), None),
                            intrinsic(
                                2,
                                Some(ProjectGraphSeedFrom::Tracks(Vec::new())),
                                Some(crate::process::TrackProcessChain { slots: vec![harmony] }),
                            ),
                        ],
                        node_params: vec![
                            ProjectGraphNodeParamOverride {
                                group: "nrn".to_string(),
                                instance: 1,
                                param: "transpose".to_string(),
                                value: 5.0,
                            },
                            ProjectGraphNodeParamOverride {
                                group: "nrn".to_string(),
                                instance: 2,
                                param: "transpose".to_string(),
                                value: 1.0,
                            },
                        ],
                        edge_params: vec![
                            ProjectGraphEdgeParamOverride {
                                group: edge_group.clone(),
                                from: 0,
                                to: 1,
                                param: "weight".to_string(),
                                value: 1.0,
                            },
                            ProjectGraphEdgeParamOverride {
                                group: edge_group,
                                from: 1,
                                to: 2,
                                param: "weight".to_string(),
                                value: 1.0,
                            },
                        ],
                        reset_every_beats: None,
                        max_poly: None,
                        max_poly_selection: None,
                        node_count: None,
                        group_gain: None,
                        group_coupling: None,
                        group_trace_decay: None,
                        group_coupling_scale: None,
                        group_excite_floor: None,
                    });
                    Ok(())
                })
                .expect("install node harmony overrides");
            let snapshot = state.publish_scheduler_snapshot();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let manifests = state
                .published_sequencers()
                .into_iter()
                .filter_map(|seq| seq.graph)
                .collect::<Vec<_>>();
            reconcile_graph_runtimes(
                manifests,
                &snapshot.graph_overrides,
                &[],
                &mut scheduler.graph_runtimes,
                &mut scheduler.graph_manifests,
                scheduler.clock.total_beats,
            );
            let mut scratch = lisp_host::scratch_runtime_with_fallbacks(Arc::clone(&state), 0, 0);
            scratch
                .eval(&lisp_host::load_midi_fx_library_source())
                .expect("load MIDI FX library");
            scratch
                .eval(&lisp_host::load_process_library_source())
                .expect("builtin process library");
            scheduler
                .process_runtime
                .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
            let mut scratch_runtime = Some(scratch);
            let queue = ScheduledEventQueue::<64>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let samples_per_quarter = 48_000.0 * 60.0 / snapshot.transport.bpm as f64;
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                48_000,
                48_000,
                12_000,
                samples_per_quarter,
                0,
                false,
                false,
            );
            let events = observed_triggers(&queue);
            let mut network: Vec<(u64, f32)> = events
                .iter()
                .filter(|event| event.kind == ScheduledTriggerKind::Network && event.track == 1)
                .map(|event| (event.sample_time, event.transpose))
                .collect();
            network.sort_by_key(|(sample, _)| *sample);
            assert_eq!(network.len(), 2, "node 1 then node 2: {events:#?}");
            assert_eq!(network[0].1, 7.0, "node 1 = seed 2 + 5: {network:?}");
            assert_eq!(network[1].1, 7.0, "node 2 snapped 8 onto neuron 1's pitch class: {network:?}");
        });
    }

    /// Node 0 seeds from track 0 (note 4, E) and feeds itself, adding +1 per
    /// hop. Track 2 authors a C major triad on every step. Returns node 0's
    /// emitted transposes in order, with `lane-harmony :source 2` at `amount`
    /// on node 0 (or no patch at all when `amount` is `None`).
    fn node_self_feedback_harmony_on_track_source(amount: Option<f64>) -> Vec<f32> {
        let state = Arc::new(SequencerState::new(
            3,
            (0..3).map(|_| default_empty_effect_chain()).collect(),
        ));
        state.toggle_play();
        state.toggle_step_and_clear_plocks(0, 0);
        state.set_step_param(0, 0, StepParam::Transpose, 4.0);
        for step in 0..16 {
            state.pattern.patterns[2].set_step_active(step, true);
            for note in [0.0, 4.0, 7.0] {
                assert!(state.pattern.chord_data[2].add_note(step, note));
            }
        }
        publish_test_graph_sequencer(
            Arc::clone(&state),
            r#"
            (def-sequencer "node-track-harmony-graph"
              :shape (line 1)
              :energy-decay 1
              :reset-every 0
              :seed-on-reset 0
              :max-poly 8
              :max-poly-selection :deterministic
              :duration (steps 1)
              (def-node nrn
                :resolution :16
                :delay 1
                :quantize :16
                :route 1
                :seed-from 0
                :reduce :sum
                :params ((threshold :float 0 4 :default 0.5)
                         (transpose :int -48 48 :default 0))
                :state ((energy :leak (per-step :energy-decay)))
                :update (if (>= (energy) (param :threshold))
                          (emit :note (+ (in-note) (param :transpose)) :vel (in-vel))
                          false))
              (edges
                :from nrn
                :to nrn
                :topology (all-to-all)
                :gather (edge :weight)
                :params ((weight :float -1 1 :default 0))))
            "#,
        );
        let published = state
            .published_sequencers()
            .into_iter()
            .find(|seq| seq.name == "node-track-harmony-graph")
            .expect("published graph");
        let manifest = published.graph.as_ref().expect("graph manifest");
        let edge_group = crate::graph::edge_set_group_id(&manifest.edge_sets[0]);
        let chain = amount.map(|amount| {
            let mut harmony = crate::process::TrackProcessSlot {
                instance_id: crate::process::ProcessInstanceId(9301),
                instance_name: None,
                class_name: "lane-harmony".to_string(),
                enabled: true,
                project_layer: false,
                inlets: Default::default(),
                lanes: Default::default(),
                fanout: Default::default(),
                unbound_ports: Default::default(),
                expr_source: None,
                owner_instance: None,
                bindings: Default::default(),
            };
            harmony.inlets.insert("source".into(), crate::process::ProcessLiteral::Number(2.0));
            harmony.inlets.insert("amount".into(), crate::process::ProcessLiteral::Number(amount));
            crate::process::TrackProcessChain { slots: vec![harmony] }
        });
        state
            .edit_current_graph_overrides(|graphs| {
                graphs.push(ProjectGraphOverrides {
                    sequencer_id: published.id,
                    sequencer_name: published.name.clone(),
                    owner_rack: None,
                    node_intrinsics: vec![ProjectGraphNodeIntrinsicOverride {
                        group: "nrn".to_string(),
                        instance: 0,
                        resolution: None,
                        delay_steps: None,
                        quantize: None,
                        route: None,
                        route_variant: None,
                        seed_from: None,
                        seed_on_reset: None,
                        duration: None,
                        swing: None,
                        neural_group: None,
                        process_chain: chain,
                    }],
                    node_params: vec![ProjectGraphNodeParamOverride {
                        group: "nrn".to_string(),
                        instance: 0,
                        param: "transpose".to_string(),
                        value: 1.0,
                    }],
                    edge_params: vec![ProjectGraphEdgeParamOverride {
                        group: edge_group,
                        from: 0,
                        to: 0,
                        param: "weight".to_string(),
                        value: 1.0,
                    }],
                    reset_every_beats: None,
                    max_poly: None,
                    max_poly_selection: None,
                    node_count: None,
                    group_gain: None,
                    group_coupling: None,
                    group_trace_decay: None,
                    group_coupling_scale: None,
                    group_excite_floor: None,
                });
                Ok(())
            })
            .expect("install node harmony overrides");
        schedule_one_second_of_graph_network(&state, 1)
    }

    /// Schedule one second of the published graphs on `state`, in 512-sample
    /// chunks, and return the graph notes sent to `track`, in time order.
    fn schedule_one_second_of_graph_network(state: &Arc<SequencerState>, track: usize) -> Vec<f32> {
        let snapshot = state.publish_scheduler_snapshot();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        let manifests = state
            .published_sequencers()
            .into_iter()
            .filter_map(|seq| seq.graph)
            .collect::<Vec<_>>();
        reconcile_graph_runtimes(
            manifests,
            &snapshot.graph_overrides,
            &[],
            &mut scheduler.graph_runtimes,
            &mut scheduler.graph_manifests,
            scheduler.clock.total_beats,
        );
        let mut scratch = lisp_host::scratch_runtime_with_fallbacks(Arc::clone(state), 0, 0);
        scratch
            .eval(&lisp_host::load_midi_fx_library_source())
            .expect("load MIDI FX library");
        scratch
            .eval(&lisp_host::load_process_library_source())
            .expect("builtin process library");
        scheduler
            .process_runtime
            .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
        let mut scratch_runtime = Some(scratch);
        let queue = ScheduledEventQueue::<64>::new();
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let samples_per_quarter = 48_000.0 * 60.0 / snapshot.transport.bpm as f64;
        schedule_playing_lookahead(
            &mut scheduler,
            state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            48_000,
            48_000,
            // An audio-block-sized chunk, as the app schedules: `:output`
            // reads see what earlier chunks enqueued.
            512,
            samples_per_quarter,
            0,
            false,
            false,
        );
        let mut network: Vec<(u64, f32)> = observed_triggers(&queue)
            .iter()
            .filter(|event| event.kind == ScheduledTriggerKind::Network && event.track == track)
            .map(|event| (event.sample_time, event.transpose))
            .collect();
        network.sort_by_key(|(sample, _)| *sample);
        network.into_iter().map(|(_, transpose)| transpose).collect()
    }

    /// Without a patch the +1 self-feedback climbs chromatically from the
    /// seed; with `lane-harmony` following a chord TRACK, each hop's +1 snaps
    /// back onto the C major triad, and because the snapped note is what
    /// rides the scatter, the loop holds on chord tones instead of climbing.
    #[test]
    fn node_process_patch_harmony_follows_a_track_source_through_self_feedback() {
        let free = run_with_scheduler_stack(|| node_self_feedback_harmony_on_track_source(None));
        assert!(free.len() >= 4, "enough self-feedback fires to judge: {free:?}");
        assert_eq!(&free[..4], &[5.0, 6.0, 7.0, 8.0], "no patch climbs by 1: {free:?}");

        // Chord tones only: E+1 = F snaps back down to E every hop.
        let strict = run_with_scheduler_stack(|| node_self_feedback_harmony_on_track_source(Some(1.0)));
        assert_eq!(strict.len(), free.len(), "harmony never vetoes: {strict:?}");
        assert!(
            strict.iter().all(|note| (note - 4.0).abs() < 1e-6),
            "every hop snaps onto E of the C triad: {strict:?}"
        );

        // The panel's 0.71: F (11th over C, a clash over major) still snaps
        // to E, so the loop holds there too.
        let panel = run_with_scheduler_stack(|| node_self_feedback_harmony_on_track_source(Some(0.71)));
        assert!(
            panel.iter().all(|note| (note - 4.0).abs() < 1e-6),
            "0.71 holds the loop on E: {panel:?}"
        );
    }

    /// Track 2 has NO step pattern: nodes 0, 2 and 3 play C, E and G on it
    /// every step (self-loops, seeded once from track 0's note 0). Node 1 is
    /// the follower: routed to track 1, adding +3 per hop around its own loop,
    /// with `lane-harmony :source 2` at `amount` (no patch when `None`).
    /// Returns node 1's notes in order.
    fn node_harmony_follows_a_neuron_driven_track(amount: Option<f64>) -> Vec<f32> {
        let state = Arc::new(SequencerState::new(
            3,
            (0..3).map(|_| default_empty_effect_chain()).collect(),
        ));
        state.toggle_play();
        state.toggle_step_and_clear_plocks(0, 0);
        publish_test_graph_sequencer(
            Arc::clone(&state),
            r#"
            (def-sequencer "node-output-harmony-graph"
              :shape (line 4)
              :energy-decay 1
              :reset-every 0
              :seed-on-reset 0
              :max-poly 8
              :max-poly-selection :deterministic
              :duration (steps 1)
              (def-node nrn
                :resolution :16
                :delay 1
                :quantize :16
                :route 2
                :seed-from 0
                :reduce :sum
                :params ((threshold :float 0 4 :default 0.5)
                         (transpose :int -48 48 :default 0)
                         (transpose-reset :int 0 1 :default 0))
                :state ((energy :leak (per-step :energy-decay)))
                :update (if (>= (energy) (param :threshold))
                          (emit :note (if (>= (param :transpose-reset) 1)
                                        (param :transpose)
                                        (+ (in-note) (param :transpose)))
                                :vel (in-vel))
                          false))
              (edges
                :from nrn
                :to nrn
                :topology (all-to-all)
                :gather (edge :weight)
                :params ((weight :float -1 1 :default 0))))
            "#,
        );
        let published = state
            .published_sequencers()
            .into_iter()
            .find(|seq| seq.name == "node-output-harmony-graph")
            .expect("published graph");
        let manifest = published.graph.as_ref().expect("graph manifest");
        let edge_group = crate::graph::edge_set_group_id(&manifest.edge_sets[0]);
        let chain = amount.map(|amount| {
            let mut harmony = crate::process::TrackProcessSlot {
                instance_id: crate::process::ProcessInstanceId(9401),
                instance_name: None,
                class_name: "lane-harmony".to_string(),
                enabled: true,
                project_layer: false,
                inlets: Default::default(),
                lanes: Default::default(),
                fanout: Default::default(),
                unbound_ports: Default::default(),
                expr_source: None,
                owner_instance: None,
                bindings: Default::default(),
            };
            harmony.inlets.insert("source".into(), crate::process::ProcessLiteral::Number(2.0));
            harmony.inlets.insert("amount".into(), crate::process::ProcessLiteral::Number(amount));
            crate::process::TrackProcessChain { slots: vec![harmony] }
        });
        let param = |instance: usize, param: &str, value: f64| ProjectGraphNodeParamOverride {
            group: "nrn".to_string(),
            instance,
            param: param.to_string(),
            value,
        };
        state
            .edit_current_graph_overrides(|graphs| {
                graphs.push(ProjectGraphOverrides {
                    sequencer_id: published.id,
                    sequencer_name: published.name.clone(),
                    owner_rack: None,
                    node_intrinsics: vec![ProjectGraphNodeIntrinsicOverride {
                        group: "nrn".to_string(),
                        instance: 1,
                        resolution: None,
                        delay_steps: None,
                        quantize: None,
                        route: Some(ProjectGraphRouteOverride::Track(1)),
                        route_variant: None,
                        seed_from: None,
                        seed_on_reset: None,
                        duration: None,
                        swing: None,
                        neural_group: None,
                        process_chain: chain,
                    }],
                    // The chord voices hold their pitch (transpose-reset);
                    // the follower accumulates +3 per hop.
                    node_params: vec![
                        param(0, "transpose", 0.0),
                        param(0, "transpose-reset", 1.0),
                        param(1, "transpose", 3.0),
                        param(2, "transpose", 4.0),
                        param(2, "transpose-reset", 1.0),
                        param(3, "transpose", 7.0),
                        param(3, "transpose-reset", 1.0),
                    ],
                    edge_params: (0..4)
                        .map(|node| ProjectGraphEdgeParamOverride {
                            group: edge_group.clone(),
                            from: node,
                            to: node,
                            param: "weight".to_string(),
                            value: 1.0,
                        })
                        .collect(),
                    reset_every_beats: None,
                    max_poly: None,
                    max_poly_selection: None,
                    node_count: None,
                    group_gain: None,
                    group_coupling: None,
                    group_trace_decay: None,
                    group_coupling_scale: None,
                    group_excite_floor: None,
                });
                Ok(())
            })
            .expect("install output harmony overrides");
        let chord = schedule_one_second_of_graph_network(&state, 2);
        assert!(
            chord.iter().all(|note| [0.0, 4.0, 7.0].contains(note)) && chord.len() >= 12,
            "the chord voices play C E G on track 2 every step: {chord:?}"
        );
        let followed = schedule_one_second_of_graph_network(&state, 1);
        if amount.is_some() {
            // The slot's decision rides its scope cells to the card's meter.
            let scopes = state.process_scope_values();
            let cells = scopes.get(&9401).expect("harmony slot scope");
            let last = |cell: &str| {
                *cells
                    .get(cell)
                    .and_then(|values| values.last())
                    .unwrap_or_else(|| panic!("scope cell {cell}: {cells:?}"))
            };
            assert_eq!(last("source-kind"), 2.0, "followed the sounded output");
            assert_eq!(last("chord-mask"), 0b1001_0001 as f32, "C E G");
            assert_eq!(last("root"), 0.0);
            assert!(
                cells["snap"].iter().any(|snap| *snap != 0.0),
                "some hop was moved: {cells:?}"
            );
        }
        followed
    }

    /// A source track with no step pattern, driven only by neurons, is
    /// followed by what its instrument is sent (`:output` reads). Unpatched,
    /// the +3 loop walks the diminished chord 3 6 9 12 ...; harmonized, its
    /// first note (fired on the same boundary the chord voices first sound,
    /// before their output is visible) plays untouched and every later hop
    /// lands on a C major chord tone.
    #[test]
    fn node_process_patch_harmony_follows_a_neuron_driven_track() {
        let free = run_with_scheduler_stack(|| node_harmony_follows_a_neuron_driven_track(None));
        assert!(free.len() >= 5, "enough follower fires to judge: {free:?}");
        assert_eq!(&free[..4], &[3.0, 6.0, 9.0, 12.0], "no patch climbs by 3: {free:?}");

        let followed = run_with_scheduler_stack(|| node_harmony_follows_a_neuron_driven_track(Some(1.0)));
        assert_eq!(followed.len(), free.len(), "harmony never vetoes: {followed:?}");
        let pitch_class = |note: f32| (note.round() as i32).rem_euclid(12);
        assert!(
            followed[1..].iter().all(|note| [0, 4, 7].contains(&pitch_class(*note))),
            "every hop after the first snaps onto C E G: {followed:?}"
        );
        assert_ne!(followed, free, "harmony changed what the follower plays");
    }

    /// Wires inside a node patch use the track patch bay's inlet-write
    /// plumbing: `lane-rand` (pinned to 5) -> `lane-cmp` (a > 0) -> `lane-veto`
    /// gate mutes every one of node 1's emissions, while node 2 downstream
    /// still fires because a veto never breaks propagation.
    #[test]
    fn node_process_patch_wires_feed_later_slots() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(
                3,
                (0..3).map(|_| default_empty_effect_chain()).collect(),
            ));
            state.toggle_play();
            state.toggle_step_and_clear_plocks(0, 0);
            state.set_step_param(0, 0, StepParam::Transpose, 2.0);
            publish_test_graph_sequencer(
                Arc::clone(&state),
                r#"
                (def-sequencer "node-wire-graph"
                  :shape (line 3)
                  :energy-decay 1
                  :reset-every 0
                  :seed-on-reset 0
                  :max-poly 8
                  :max-poly-selection :deterministic
                  :duration (steps 1)
                  (def-node nrn
                    :resolution :16
                    :delay 1
                    :quantize :16
                    :route 1
                    :seed-from 0
                    :reduce :sum
                    :params ((threshold :float 0 4 :default 0.5))
                    :state ((energy :leak (per-step :energy-decay)))
                    :update (if (>= (energy) (param :threshold))
                              (emit :note (in-note) :vel (in-vel))
                              false))
                  (edges
                    :from nrn
                    :to nrn
                    :topology (all-to-all)
                    :gather (edge :weight)
                    :params ((weight :float -1 1 :default 0))))
                "#,
            );
            let published = state
                .published_sequencers()
                .into_iter()
                .find(|seq| seq.name == "node-wire-graph")
                .expect("published graph");
            let manifest = published.graph.as_ref().expect("graph manifest");
            let edge_group = crate::graph::edge_set_group_id(&manifest.edge_sets[0]);
            let slot = |id: u64, class: &str| crate::process::TrackProcessSlot {
                instance_id: crate::process::ProcessInstanceId(id),
                instance_name: None,
                class_name: class.to_string(),
                enabled: true,
                project_layer: false,
                inlets: Default::default(),
                lanes: Default::default(),
                fanout: Default::default(),
                unbound_ports: Default::default(),
                expr_source: None,
                owner_instance: None,
                bindings: Default::default(),
            };
            let mut rand = slot(9101, "lane-rand");
            rand.inlets.insert("lo".into(), crate::process::ProcessLiteral::Number(5.0));
            rand.inlets.insert("hi".into(), crate::process::ProcessLiteral::Number(5.0));
            rand.bindings.insert(
                "wire".into(),
                Some(crate::process::ParamTarget::ProcessInlet {
                    process: "lane-cmp".into(),
                    inlet: "a".into(),
                    instance_id: Some(crate::process::ProcessInstanceId(9102)),
                }),
            );
            let mut cmp = slot(9102, "lane-cmp");
            cmp.bindings.insert(
                "wire".into(),
                Some(crate::process::ParamTarget::ProcessInlet {
                    process: "lane-veto".into(),
                    inlet: "gate".into(),
                    instance_id: Some(crate::process::ProcessInstanceId(9103)),
                }),
            );
            let veto = slot(9103, "lane-veto");
            let intrinsic = |instance: usize, seed: Option<ProjectGraphSeedFrom>, chain| {
                ProjectGraphNodeIntrinsicOverride {
                    group: "nrn".to_string(),
                    instance,
                    resolution: None,
                    delay_steps: None,
                    quantize: None,
                    route: None,
                    route_variant: None,
                    seed_from: seed,
                    seed_on_reset: None,
                    duration: None,
                    swing: None,
                    neural_group: None,
                    process_chain: chain,
                }
            };
            state
                .edit_current_graph_overrides(|graphs| {
                    graphs.push(ProjectGraphOverrides {
                        sequencer_id: published.id,
                        sequencer_name: published.name.clone(),
                        owner_rack: None,
                        node_intrinsics: vec![
                            intrinsic(0, None, None),
                            intrinsic(
                                1,
                                Some(ProjectGraphSeedFrom::Tracks(Vec::new())),
                                Some(crate::process::TrackProcessChain {
                                    slots: vec![rand, cmp, veto],
                                }),
                            ),
                            intrinsic(2, Some(ProjectGraphSeedFrom::Tracks(Vec::new())), None),
                        ],
                        node_params: Vec::new(),
                        edge_params: vec![
                            ProjectGraphEdgeParamOverride {
                                group: edge_group.clone(),
                                from: 0,
                                to: 1,
                                param: "weight".to_string(),
                                value: 1.0,
                            },
                            ProjectGraphEdgeParamOverride {
                                group: edge_group,
                                from: 1,
                                to: 2,
                                param: "weight".to_string(),
                                value: 1.0,
                            },
                        ],
                        reset_every_beats: None,
                        max_poly: None,
                        max_poly_selection: None,
                        node_count: None,
                        group_gain: None,
                        group_coupling: None,
                        group_trace_decay: None,
                        group_coupling_scale: None,
                        group_excite_floor: None,
                    });
                    Ok(())
                })
                .expect("install node wire overrides");
            let snapshot = state.publish_scheduler_snapshot();
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let manifests = state
                .published_sequencers()
                .into_iter()
                .filter_map(|seq| seq.graph)
                .collect::<Vec<_>>();
            reconcile_graph_runtimes(
                manifests,
                &snapshot.graph_overrides,
                &[],
                &mut scheduler.graph_runtimes,
                &mut scheduler.graph_manifests,
                scheduler.clock.total_beats,
            );
            let mut scratch = lisp_host::scratch_runtime_with_fallbacks(Arc::clone(&state), 0, 0);
            scratch
                .eval(&lisp_host::load_midi_fx_library_source())
                .expect("load MIDI FX library");
            scratch
                .eval(&lisp_host::load_process_library_source())
                .expect("builtin process library");
            scheduler
                .process_runtime
                .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
            let mut scratch_runtime = Some(scratch);
            let queue = ScheduledEventQueue::<64>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let samples_per_quarter = 48_000.0 * 60.0 / snapshot.transport.bpm as f64;
            schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                48_000,
                48_000,
                12_000,
                samples_per_quarter,
                0,
                false,
                false,
            );
            let events = observed_triggers(&queue);
            let network: Vec<(u64, f32)> = events
                .iter()
                .filter(|event| event.kind == ScheduledTriggerKind::Network && event.track == 1)
                .map(|event| (event.sample_time, event.transpose))
                .collect();
            assert_eq!(network.len(), 1, "only node 2 is audible: {events:#?}");
            assert!(network[0].0 > 6_000, "node 2 fires after the muted node 1: {network:?}");
        });
    }

    #[test]
    fn scene_transpose_routes_graph_and_midi_fx_exactly_once() {
        run_with_scheduler_stack(|| {
            scheduler_lookahead_routes_lisp_graph_seed_and_propagation_through_midi_fx_body(-9.0);
        });
    }

    fn scheduler_lookahead_routes_lisp_graph_seed_and_propagation_through_midi_fx_body(transpose: f64) {
        let state = Arc::new(SequencerState::new(
            5,
            (0..5).map(|_| default_empty_effect_chain()).collect(),
        ));
        state.write_current_scene_slot(crate::sequencer::SCENE_TRANSPOSE_SLOT,
            crate::process::ProcessLiteral::Number(transpose)).unwrap();
        state.toggle_play();
        state.toggle_step_and_clear_plocks(0, 0);
        state.toggle_step_and_clear_plocks(0, 4);
        state.set_step_param(0, 0, StepParam::Transpose, 7.0);
        state.set_step_param(0, 4, StepParam::Transpose, 7.0);
        state.pattern.track_params[0].set_midi_fx_chain(vec!["trigger-to-track".to_string()]);
        let trigger_desc = lisp_host::load_midi_fx_descriptor("trigger-to-track")
            .expect("trigger-to-track descriptor");
        state.pattern.midi_fx_slots[0][0].apply_descriptor(&trigger_desc, 0);
        state.pattern.midi_fx_slots[0][0].defaults.set(0, 3.0);
        state.pattern.instrument_slots[2]
            .apply_descriptor(&EffectDescriptor::builtin_sampler(), 77);
        state.pattern.instrument_slots[2].defaults.set(12, 2.5);

        publish_test_graph_sequencer(
            Arc::clone(&state),
            r#"
            (def-sequencer "routing-harness-graph"
              :shape (line 2)
              :energy-decay 1
              :reset-every 0
              :seed-on-reset 0
              :max-poly 8
              :max-poly-selection :deterministic
              :duration (steps 1)

              (def-node nrn
                :resolution :16
                :delay 1
                :quantize :16
                :route 0
                :seed-from 0
                :reduce :sum
                :params ((threshold :float 0 4 :default 0.5))
	                :state ((energy :leak (per-step :energy-decay)))
	                :update (if (>= (energy) (param :threshold))
	                          (emit :note (in-note) :vel (in-vel))
	                          false))

	              (edges
	                :from nrn
	                :to nrn
	                :topology (all-to-all)
	                :gather (edge :weight)
	                :params ((weight :float -1 1 :default 0))))
            "#,
        );

        let published_graph = state
            .published_sequencers()
            .into_iter()
            .find(|seq| seq.name == "routing-harness-graph")
            .expect("published graph sequencer");
        let manifest = published_graph.graph.as_ref().expect("graph manifest");
        let edge_group = crate::graph::edge_set_group_id(&manifest.edge_sets[0]);
        state
            .edit_current_graph_overrides(|graphs| {
                graphs.push(ProjectGraphOverrides {
                    sequencer_id: published_graph.id,
                    sequencer_name: published_graph.name.clone(),
                    owner_rack: None,
                    node_intrinsics: vec![ProjectGraphNodeIntrinsicOverride {
                        group: "nrn".to_string(),
                        instance: 1,
                        resolution: None,
                        delay_steps: None,
                        quantize: None,
                        route: None,
                        route_variant: None,
                        seed_from: Some(ProjectGraphSeedFrom::Tracks(Vec::new())),
                        seed_on_reset: None,
                        duration: None,
                        swing: None,
                        neural_group: None,
                        process_chain: None,
                    }],
                    node_params: Vec::new(),
                    edge_params: vec![ProjectGraphEdgeParamOverride {
                        group: edge_group,
                        from: 0,
                        to: 1,
                        param: "weight".to_string(),
                        value: 1.0,
                    }],
                    reset_every_beats: None,
                    max_poly: None,
                    max_poly_selection: None,
                    node_count: None,
                    group_gain: None,
                    group_coupling: None,
                    group_trace_decay: None,
                    group_coupling_scale: None,
                    group_excite_floor: None,
                });
                Ok(())
            })
            .expect("install graph routing overrides");
        let snapshot = state.publish_scheduler_snapshot();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        let manifests = state
            .published_sequencers()
            .into_iter()
            .filter_map(|seq| seq.graph)
            .collect::<Vec<_>>();
        reconcile_graph_runtimes(
            manifests,
            &snapshot.graph_overrides,
            &[],
            &mut scheduler.graph_runtimes,
            &mut scheduler.graph_manifests,
            scheduler.clock.total_beats,
        );
        assert_eq!(scheduler.graph_runtimes.len(), 1);

        let mut scratch_runtime = Some(lisp_host::scratch_runtime_with_fallbacks(
            Arc::clone(&state),
            0,
            0,
        ));
        scratch_runtime
            .as_mut()
            .expect("scratch runtime")
            .eval(&lisp_host::load_midi_fx_library_source())
            .expect("load MIDI FX library");
        let queue = ScheduledEventQueue::<64>::new();
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let samples_per_quarter = 48_000.0 * 60.0 / snapshot.transport.bpm as f64;

        let result = schedule_playing_lookahead(
            &mut scheduler,
            &state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            48_000,
            48_000,
            12_000,
            samples_per_quarter,
            0,
            false,
            false,
        );
        assert_eq!(result.scheduled_until_sample, 48_000);

        let events = observed_triggers(&queue);
        assert!(
            events.iter().any(|event| {
                event.kind == ScheduledTriggerKind::Step
                    && event.track == 0
                    && event.sample_time == 0
                    && event.transpose == 7.0 + transpose as f32
            }),
            "source seed step should be scheduled: {events:#?}"
        );
        assert!(
            events.iter().any(|event| {
                event.kind == ScheduledTriggerKind::Step
                    && event.track == 2
                    && event.sample_time == 0
                    && event.transpose == 7.0 + transpose as f32
                    && event.has_speed_param
            }),
            "seed step should route through trigger-to-track to target track with target params: {events:#?}"
        );
        let target_networks = events
            .iter()
            .filter(|event| event.kind == ScheduledTriggerKind::Network && event.track == 2)
            .collect::<Vec<_>>();
        assert!(
            target_networks.len() >= 2,
            "graph propagation should route multiple network events to the target track: {events:#?}"
        );
        assert!(
            target_networks.iter().all(|event| {
                event.transpose == 7.0 + transpose as f32
                    && event.duration == 0.25
                    && event.sampler_speed == Some(2.5)
                    && event.has_speed_param
            }),
            "routed graph events should carry the target track instrument/sampler params: {events:#?}"
        );
        let source_network_samples = events
            .iter()
            .filter(|event| event.kind == ScheduledTriggerKind::Network && event.track == 0)
            .map(|event| event.sample_time)
            .collect::<Vec<_>>();
        let target_network_samples = target_networks
            .iter()
            .map(|event| event.sample_time)
            .collect::<Vec<_>>();
        assert_eq!(
            target_network_samples,
            vec![6_000, 30_000],
            "graph propagation should produce the expected finite routed target events"
        );
        assert_eq!(
            target_network_samples, source_network_samples,
            "trigger-to-track should copy every graph network event to the target track"
        );
    }

    #[test]
    fn network_trigger_enqueue_applies_target_track_fit_to_scale() {
        let state = SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        );
        state.pattern.track_params[1].set_fts_scale(1);
        state.pattern.track_params[1].gate.store(false, Ordering::Relaxed);
        state.pattern.instrument_base_note_offsets[1].store(12.0_f32.to_bits(), Ordering::Relaxed);
        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<8>::new();
        let mut event = StepEvent {
            track: 1,
            samples_per_step: 12_000.0,
            resolved: test_resolved_step(),
            chord: ScheduledChordData {
                live_origins: [None; crate::audio::MAX_VOICES],
                count: 0,
                notes: [0.0; crate::audio::MAX_VOICES],
                durations: [0.0; crate::audio::MAX_VOICES],
                delays: [0.0; crate::audio::MAX_VOICES],
                step_transpose: 0.0,
            },
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: ScheduledSamplerParams::default(),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Network {
                seed: Some((0, 0)),
                neuron: 0,
                instrument_fingerprint: 0,
            },
        };
        event.resolved.transpose = 3.2;
        let mut track_output_events = Vec::new();

        assert!(super::enqueue_neural_output_with_midi_fx(
            &queue,
            &snapshot,
            &mut track_output_events,
            &mut None,
            &mut crate::process::ProcessRuntime::default(),
            None,
            0,
            1_000,
            48_000.0,
            0.0,
            NeuralOutput {
                sample_time: 1_000,
                event,
                emit_trigger: true,
            },
            false,
        ));
        let scheduled = queue.pop_owned().expect("network trigger");
        match scheduled.kind {
            ScheduledEventKind::NetworkTrigger {
                track, resolved, voice_policy, ..
            } => {
                assert_eq!(track, 1);
                assert_eq!(resolved.transpose, 4.0);
                assert!(!voice_policy.gate);
                assert_eq!(voice_policy.base_note_offset, 12.0);
            }
            other => panic!("expected network trigger, got {other:?}"),
        }
        assert!(queue.pop_owned().is_none());
    }

    #[test]
    fn fit_to_scale_applies_the_tracks_tuning_to_notes_and_chord_voices() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let edo24 = crate::scale::SCALES
            .iter()
            .position(|scale| scale.name == "24-EDO")
            .unwrap();
        // Picking 24-EDO through the command path switches the track to Map.
        state.pattern.track_params[0].set_fts_scale(edo24);
        state.pattern.track_params[0]
            .set_tuning(crate::scale::TrackTuning::DEFAULT.for_scale(edo24));
        let snapshot = state.publish_scheduler_snapshot();
        let mut resolved = test_resolved_step();
        resolved.transpose = 3.0;
        let chord = ScheduledChordData {
            live_origins: [None; crate::audio::MAX_VOICES],
            count: 2,
            notes: std::array::from_fn(|idx| if idx == 1 { 1.0 } else { 0.0 }),
            durations: [0.0; crate::audio::MAX_VOICES],
            delays: [0.0; crate::audio::MAX_VOICES],
            step_transpose: 0.0,
        };
        let (resolved, chord) =
            super::process::apply_fit_to_scale_to_trigger(&snapshot, 0, resolved, chord);
        // Map: each semitone of input is one quarter tone.
        assert_eq!(resolved.transpose, 1.5);
        let voice = |idx: usize| {
            crate::scheduled_event::resolved_chord_transpose(
                chord.notes[idx],
                chord.step_transpose,
                resolved.transpose,
            )
        };
        assert_eq!(voice(0), 1.5);
        assert_eq!(voice(1), 2.0);
    }

    #[test]
    fn midi_fx_track_send_applies_destination_fit_to_scale() {
        let state = Arc::new(SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        state.pattern.track_params[0].set_midi_fx_chain(vec!["send".to_string()]);
        state.pattern.track_params[1].set_fts_scale(1);
        let snapshot = state.publish_scheduler_snapshot();
        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new(), Vec::new()],
            vec![
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
            ],
            0,
            0,
        );
        runtime
            .eval(
                r#"
                (def-midi-fx "send"
                  (do
                    (fx-suppress)
                    (fx-emit 0 :track 1 :transpose 3.2)))
                "#,
            )
            .unwrap();
        let queue = ScheduledEventQueue::<8>::new();
        let event = StepEvent {
            track: 0,
            samples_per_step: 12_000.0,
            resolved: test_resolved_step(),
            chord: ScheduledChordData {
                live_origins: [None; crate::audio::MAX_VOICES],
                count: 0,
                notes: [0.0; crate::audio::MAX_VOICES],
                durations: [0.0; crate::audio::MAX_VOICES],
                delays: [0.0; crate::audio::MAX_VOICES],
                step_transpose: 0.0,
            },
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: ScheduledSamplerParams::default(),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Network {
                seed: Some((0, 0)),
                neuron: 0,
                instrument_fingerprint: 0,
            },
        };
        let mut track_output_events = Vec::new();

        assert!(enqueue_step_event_with_midi_fx(
            &queue,
            &snapshot,
            &mut track_output_events,
            Some(&mut runtime),
            None,
            0,
            1_000,
            0.0,
            48_000.0,
            0.0,
            0.0,
            event,
            Vec::new(),
            false,
        ));
        let scheduled = queue.pop_owned().expect("routed network trigger");
        match scheduled.kind {
            ScheduledEventKind::NetworkTrigger {
                track, resolved, ..
            } => {
                assert_eq!(track, 1);
                assert_eq!(resolved.transpose, 4.0);
            }
            other => panic!("expected network trigger, got {other:?}"),
        }
        assert!(queue.pop_owned().is_none());
    }

    #[test]
    fn trigger_to_track_midi_fx_copies_one_network_trigger_once() {
        let state = Arc::new(SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        state.pattern.track_params[0].set_midi_fx_chain(vec!["copy-to-track-2".to_string()]);
        let snapshot = state.publish_scheduler_snapshot();
        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new(), Vec::new()],
            vec![
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
            ],
            0,
            0,
        );
        runtime
            .eval(
                r#"
                (def-midi-fx "copy-to-track-2"
                  (fx-emit 0 :track 1))
                "#,
            )
            .unwrap();
        let queue = ScheduledEventQueue::<8>::new();
        let event = StepEvent {
            track: 0,
            samples_per_step: 12_000.0,
            resolved: test_resolved_step(),
            chord: ScheduledChordData {
                live_origins: [None; crate::audio::MAX_VOICES],
                count: 0,
                notes: [0.0; crate::audio::MAX_VOICES],
                durations: [0.0; crate::audio::MAX_VOICES],
                delays: [0.0; crate::audio::MAX_VOICES],
                step_transpose: 0.0,
            },
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: ScheduledSamplerParams::default(),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Network {
                seed: Some((0, 0)),
                neuron: 0,
                instrument_fingerprint: 0,
            },
        };
        let mut track_output_events = Vec::new();

        assert!(enqueue_step_event_with_midi_fx(
            &queue,
            &snapshot,
            &mut track_output_events,
            Some(&mut runtime),
            None,
            0,
            1_000,
            0.0,
            48_000.0,
            0.0,
            0.0,
            event,
            Vec::new(),
            false,
        ));

        let first = queue.pop_owned().expect("source network trigger");
        let second = queue.pop_owned().expect("target network trigger");
        let mut tracks = [usize::MAX; 2];
        for (idx, scheduled) in [first, second].into_iter().enumerate() {
            assert_eq!(scheduled.sample_time, 1_000);
            match scheduled.kind {
                ScheduledEventKind::NetworkTrigger { track, .. } => tracks[idx] = track,
                other => panic!("expected network trigger, got {other:?}"),
            }
        }
        tracks.sort();
        assert_eq!(tracks, [0, 1]);
        assert!(queue.pop_owned().is_none());
    }

    #[test]
    fn arp_octaves_and_cross_track_routing_preserve_live_note_origins() {
        use crate::sequencer::{LiveNoteOrigin, LiveNoteSource};
        let state = Arc::new(SequencerState::new(
            2, vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        state.pattern.track_params[0].set_midi_fx_chain(vec!["arp".into(), "route-expressed-note".into()]);
        let arp_desc = lisp_host::load_midi_fx_descriptor("arp").unwrap();
        state.pattern.midi_fx_slots[0][0].apply_descriptor(&arp_desc, 0);
        state.pattern.midi_fx_slots[0][0].defaults.set(0, 4.0);
        state.pattern.midi_fx_slots[0][0].defaults.set(2, 2.0);
        let snapshot = state.publish_scheduler_snapshot();
        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state), vec![Vec::new(), Vec::new()],
            vec![EffectDescriptor::builtin_sampler(), EffectDescriptor::builtin_sampler()], 0, 0,
        );
        runtime.eval(&lisp_host::load_midi_fx_library_source()).unwrap();
        runtime.eval(r#"(def-midi-fx "route-expressed-note" (do (fx-suppress) (fx-emit 0 :track 1)))"#).unwrap();
        let origins = [0, 1].map(|port| Some(LiveNoteOrigin {
            source: LiveNoteSource::Midi { port, channel: 2, note: 60 }, generation: port as u64 + 11,
        }));
        let event = MidiFxEvent {
            live_origins: origins.to_vec(), offset_beats: 0.0, track: 0, step: 0,
            samples_per_step: 48_000.0, step_beats: 1.0,
            resolved: test_resolved_step(), chord: vec![7.0, 7.0],
            chord_durations: vec![1.0, 1.0], chord_delays: vec![0.0, 0.0],
            chord_step_transpose: 0.0, note_spans: None, arp_phase_beats: 0.0,
            midi_fx_params: Vec::new(), effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: ScheduledSamplerParams::default(),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Step { track: 0, step: 0, instrument_fingerprint: 0 },
        };
        let events = run_midi_fx_chain_for_track(&mut runtime, &snapshot, 0, vec![event], None, 0, false);
        assert_eq!(events.len(), 4);
        for (index, event) in events.iter().enumerate() {
            assert_eq!(event.track, 1);
            assert_eq!(event.resolved.transpose, if index < 2 { 7.0 } else { 19.0 });
            assert_eq!(event.live_origins, vec![origins[index % 2]]);
        }
    }

    #[test]
    fn trigger_to_track_midi_fx_drops_recursive_route_cycles() {
        let state = Arc::new(SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        state.pattern.track_params[0].set_midi_fx_chain(vec!["copy-to-track-2".to_string()]);
        state.pattern.track_params[1].set_midi_fx_chain(vec!["copy-to-track-1".to_string()]);
        let snapshot = state.publish_scheduler_snapshot();
        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new(), Vec::new()],
            vec![
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
            ],
            0,
            0,
        );
        runtime
            .eval(
                r#"
                (def-midi-fx "copy-to-track-2"
                  (fx-emit 0 :track 1))

                (def-midi-fx "copy-to-track-1"
                  (fx-emit 0 :track 0))
                "#,
            )
            .unwrap();
        let event = MidiFxEvent {
            live_origins: Vec::new(),
            offset_beats: 0.0,
            track: 0,
            step: 0,
            samples_per_step: 12_000.0,
            step_beats: 0.25,
            resolved: test_resolved_step(),
            chord: Vec::new(),
            chord_durations: Vec::new(),
            chord_delays: Vec::new(),
            chord_step_transpose: 0.0,
            note_spans: None,
            arp_phase_beats: 0.0,
            midi_fx_params: Vec::new(),
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: ScheduledSamplerParams::default(),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Network {
                seed: Some((0, 0)),
                neuron: 0,
                instrument_fingerprint: 0,
            },
        };

        let events =
            run_midi_fx_chain_for_track(&mut runtime, &snapshot, 0, vec![event], None, 0, false);
        let tracks = events.iter().map(|event| event.track).collect::<Vec<_>>();

        assert_eq!(tracks, vec![0, 1]);
    }

    #[test]
    fn fit_to_scale_preserves_chord_accumulator_offset_after_scheduler_quantize() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        state.pattern.track_params[0].set_fts_scale(1);
        let snapshot = state.publish_scheduler_snapshot();
        let mut resolved = test_resolved_step();
        resolved.transpose = 3.2;
        let mut chord = ScheduledChordData {
            live_origins: [None; crate::audio::MAX_VOICES],
            count: 2,
            notes: [0.0; crate::audio::MAX_VOICES],
            durations: [1.0; crate::audio::MAX_VOICES],
            delays: [0.0; crate::audio::MAX_VOICES],
            step_transpose: 2.0,
        };
        chord.notes[0] = 3.0;
        chord.notes[1] = 6.0;

        let (resolved, chord) = apply_fit_to_scale_to_trigger(&snapshot, 0, resolved, chord);

        assert_eq!(resolved.transpose, 4.0);
        assert_eq!(
            resolved_chord_transpose(chord.notes[0], chord.step_transpose, resolved.transpose),
            4.0
        );
        assert_eq!(
            resolved_chord_transpose(chord.notes[1], chord.step_transpose, resolved.transpose),
            7.0
        );
    }

    #[test]
    fn midi_fx_track_send_rebinds_target_params_before_target_chain() {
        let state = Arc::new(SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        state.pattern.track_params[0].set_midi_fx_chain(vec!["send".to_string()]);
        state.pattern.track_params[1].set_midi_fx_chain(vec!["octave".to_string()]);
        state.pattern.instrument_slots[1]
            .apply_descriptor(&EffectDescriptor::builtin_sampler(), 77);
        state.pattern.instrument_slots[1].defaults.set(12, 2.5);
        let snapshot = state.publish_scheduler_snapshot();
        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new(), Vec::new()],
            vec![
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
            ],
            0,
            0,
        );
        runtime
            .eval(
                r#"
                (def-midi-fx "send"
                  (fx-emit 0 :track 1))

                (def-midi-fx "octave"
                  (do
                    (fx-suppress)
                    (fx-emit 0 :transpose 12)))
                "#,
            )
            .unwrap();
        let event = MidiFxEvent {
            live_origins: Vec::new(),
            offset_beats: 0.0,
            track: 0,
            step: 0,
            samples_per_step: 12_000.0,
            step_beats: 0.25,
            resolved: test_resolved_step(),
            chord: Vec::new(),
            chord_durations: Vec::new(),
            chord_delays: Vec::new(),
            chord_step_transpose: 0.0,
            note_spans: None,
            arp_phase_beats: 0.0,
            midi_fx_params: Vec::new(),
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: ScheduledSamplerParams::default(),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Step {
                track: 0,
                step: 0,
                instrument_fingerprint: 0,
            },
        };

        let events =
            run_midi_fx_chain_for_track(&mut runtime, &snapshot, 0, vec![event], None, 0, false);
        let target = events
            .iter()
            .find(|event| event.track == 1)
            .expect("routed target event");
        assert_eq!(target.resolved.transpose, 12.0);
        assert!(target
            .instrument_params
            .iter()
            .any(|param| param.idx == crate::instruments::sampler::PARAM_SPEED as u64 && param.value == 2.5));
    }

    #[test]
    fn neural_runtime_reload_ignores_non_network_snapshot_edits() {
        let mut network = ProjectNeuralNetwork::default();
        network.id = 1;
        network.num_neurons = 1;
        network.neurons.truncate(1);
        network.weights = vec![vec![0.0]];

        let loaded = Some(vec![network.clone()]);
        assert!(!should_reload_neural_runtime(
            &loaded,
            &[network.clone()],
            0,
            0
        ));
        assert!(should_reload_neural_runtime(
            &loaded,
            &[network.clone()],
            0,
            1
        ));

        let mut edited_network = network;
        edited_network.neurons[0].threshold = 0.5;
        assert!(should_reload_neural_runtime(
            &loaded,
            &[edited_network],
            0,
            0
        ));
    }

    // Off-step effect p-locks are track-level automation: they apply to the
    // per-track chain at that boundary and hold until the next ON trigger's
    // full stamp. Untouched params emit nothing, and the live device-print
    // latch both beats stored p-locks and emits for latched params with no
    // stored p-lock yet.
    #[test]
    fn resolve_effect_plocks_returns_off_step_plocks_and_print_overrides() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        let step = 3;
        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "off-step effect".to_string(),
            input_channels: 6,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![
                ParamDescriptor {
                    name: "cutoff".to_string(),
                    min: 0.0,
                    max: 20_000.0,
                    default: 1_000.0,
                    kind: ParamKind::Continuous { unit: None },
                    scaling: ParamScaling::Linear,
                    node_param_idx: 12,
                    node_param_span: 1,
                    percent_ratio: false,
                    host_control: None,
                    ui_metadata: None,
                },
                ParamDescriptor {
                    name: "res".to_string(),
                    min: 0.0,
                    max: 1.0,
                    default: 0.5,
                    kind: ParamKind::Continuous { unit: None },
                    scaling: ParamScaling::Linear,
                    node_param_idx: 13,
                    node_param_span: 1,
                    percent_ratio: false,
                    host_control: None,
                    ui_metadata: None,
                },
            ],
        });
        state.pattern.effect_chains[track][0].apply_descriptor_with_modulator(&desc, 42, 0);
        state.pattern.effect_chains[track][0].set_plock(step, 0, 200.0);

        let snapshot = state.publish_scheduler_snapshot();
        assert!(!snapshot.tracks[track].steps[step].active);

        let params = resolve_effect_plocks(&snapshot, track, step, None);
        assert_eq!(
            params,
            vec![ScheduledEffectParam::fixed(42, 12, 200.0)],
            "only the plocked param emits; untouched params hold",
        );

        // A held print latch beats the stored p-lock and emits for a latched
        // param that has no stored p-lock on this step.
        state.device_print_override.set(
            track,
            vec![
                (
                    crate::sequencer::DeviceParamPrintTarget::Effect {
                        slot_idx: 0,
                        param_idx: 0,
                    },
                    500.0,
                ),
                (
                    crate::sequencer::DeviceParamPrintTarget::Effect {
                        slot_idx: 0,
                        param_idx: 1,
                    },
                    0.9,
                ),
            ],
        );
        let overrides = state.device_print_override.values_for_track(track);
        let params = resolve_effect_plocks(&snapshot, track, step, overrides.as_ref());
        assert_eq!(
            params,
            vec![
                ScheduledEffectParam::fixed(42, 12, 500.0),
                ScheduledEffectParam::fixed(42, 13, 0.9),
            ],
        );
        state.device_print_override.clear();
    }

    /// The live p-lock stream (`transport.plock-events`): every trigger
    /// reports the explicit stored p-locks at its step (ON and off steps,
    /// instrument and effect slots) at its absolute beat, and an ON trigger
    /// also reports the live macro layer (scene push / morph) values it
    /// stamps.
    #[test]
    fn scheduler_lookahead_reports_applied_plocks_to_the_live_stream() {
        run_with_scheduler_stack(scheduler_lookahead_reports_applied_plocks_body);
    }

    fn scheduler_lookahead_reports_applied_plocks_body() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        let track = 0;
        state.pattern.instrument_slots[track]
            .apply_descriptor(&EffectDescriptor::builtin_sampler(), 12);
        let desc = EffectDescriptor::builtin_filter();
        state.pattern.effect_chains[track][0].apply_descriptor_with_modulator(&desc, 42, 0);
        // Step 0 (ON): an instrument p-lock. Step 1 (off): an effect p-lock.
        state.pattern.patterns[0].set_step_active(0, true);
        state.pattern.instrument_slots[track].set_plock(0, 12, 2.0);
        state.pattern.effect_chains[track][0].set_plock(1, 0, 0.7);
        // A scene push morphs effect param 1 through the live macro layer.
        let slot = &state.pattern.effect_chains[track][0];
        let raw_idx = slot.param_node_indices[1].load(Ordering::Relaxed);
        let param_id = crate::neural::ParamNodeId::from_slot_param(42, 0, raw_idx);
        let key = crate::macro_engine::MacroParamKey::for_effect(track, 0, 1, param_id);
        state.publish_macro_overrides(std::collections::HashMap::from([(key, 0.4)]));
        state.transport.playing.store(true, Ordering::Relaxed);

        let snapshot = state.publish_scheduler_snapshot();
        state.set_plock_output_observed(true);
        assert_eq!(snapshot.tracks[track].macro_override_params, vec![(0, 1)]);
        let queue = ScheduledEventQueue::<256>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = None;
        // 12000 samples at 24000 per quarter: steps 0 and 1 (beats 0, 0.25).
        schedule_playing_lookahead(
            &mut scheduler,
            &state,
            &snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            0,
            12_000,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );

        let events = state.with_plock_output_events(|_, events| {
            events.iter().copied().collect::<Vec<_>>()
        });
        let plock = |device_slot: i32, param_idx: u32, beat: f64, value: f32, from_macro: bool| {
            crate::sequencer::PlockOutputEvent {
                track: track as u32,
                device_slot,
                param_idx,
                beat,
                value,
                from_macro,
            }
        };
        assert!(events.contains(&plock(-1, 12, 0.0, 2.0, false)), "{events:?}");
        assert!(events.contains(&plock(0, 1, 0.0, 0.4, true)), "{events:?}");
        assert!(events.contains(&plock(0, 0, 0.25, 0.7, false)), "{events:?}");
        // Off steps report stored p-locks only, not the macro layer.
        assert!(
            !events.iter().any(|event| event.beat == 0.25 && event.from_macro),
            "{events:?}"
        );
        assert_eq!(events.len(), 3, "{events:?}");
    }

    /// The live p-lock stream reports each trigger once: a chunk that breaks
    /// off on a full queue has already advanced the step clock past its
    /// triggers, so the next pass never handles (or reports) them again.
    /// Nothing is recorded while nothing observes the stream.
    #[test]
    fn scheduler_lookahead_reports_plocks_once_across_a_queue_full_retry() {
        run_with_scheduler_stack(scheduler_lookahead_reports_plocks_once_body);
    }

    fn scheduler_lookahead_reports_plocks_once_body() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.instrument_slots[0]
            .apply_descriptor(&EffectDescriptor::builtin_sampler(), 12);
        state.pattern.patterns[0].set_step_active(0, true);
        state.pattern.instrument_slots[0].set_plock(0, 12, 2.0);
        state.transport.playing.store(true, Ordering::Relaxed);
        let snapshot = state.publish_scheduler_snapshot();
        fn run<const N: usize>(
            scheduler: &mut SchedulerLookaheadState,
            state: &Arc<SequencerState>,
            snapshot: &crate::sequencer::SequencerSnapshot,
            queue: &ScheduledEventQueue<N>,
        ) -> u64 {
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            schedule_playing_lookahead(
                scheduler,
                state,
                snapshot,
                queue,
                &mut None,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                6_000,
                48_000,
                6_000,
                24_000.0,
                0,
                false,
                false,
            )
            .scheduled_until_sample
        }
        let reported = || state.with_plock_output_events(|_, events| events.len());

        let mut scheduler = SchedulerLookaheadState::new(48_000);
        run(&mut scheduler, &state, &snapshot, &ScheduledEventQueue::<256>::new());
        assert_eq!(reported(), 0, "nothing observes the stream");

        state.set_plock_output_observed(true);
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        let full = ScheduledEventQueue::<2>::new();
        while full
            .push(crate::scheduled_event::ScheduledEvent {
                audition_generation: 0,
                pattern_epoch: snapshot.transport.pattern_epoch,
                sample_time: 0,
                kind: ScheduledEventKind::RackParams { track: 0, step: 0 },
            })
            .is_ok()
        {}
        let broke = run(&mut scheduler, &state, &snapshot, &full);
        assert_eq!(broke, 0, "the full queue breaks the chunk off");
        assert_eq!(reported(), 1, "the trigger reports as it runs");
        let done = run(&mut scheduler, &state, &snapshot, &ScheduledEventQueue::<256>::new());
        assert_eq!(done, 6_000);
        assert_eq!(reported(), 1, "the next pass does not report it again");
    }

    #[test]
    fn cross_track_neural_fires_take_the_p_locks_of_their_landing_step() {
        let state = SequencerState::new(2, (0..2).map(|_| default_empty_effect_chain()).collect());
        let slot = &state.pattern.instrument_slots[1];
        slot.apply_descriptor(&EffectDescriptor::builtin_sampler(), 12);
        slot.set_plock(4, 12, 2.0);
        let snapshot = state.publish_scheduler_snapshot();
        let landing = super::StepLanding {
            step: 4,
            print_overrides: None,
        };

        // Seeded by track 0, firing into track 1: track 1's step 4 stamps
        // the hit, and the seed moves there for MIDI-FX/key-lock/rack reads.
        let mut output = neural_output(0, 1, 3, 0.0, 1.0);
        output.event.source = EventSource::Network {
            seed: Some((0, 9)),
            neuron: 3,
            instrument_fingerprint: 0,
        };
        super::land_network_event(&snapshot, &landing, &mut output.event);
        assert_eq!(output.event.sampler_params.playback_speed, 2.0);
        assert_eq!(
            output.event.source,
            EventSource::Network {
                seed: Some((1, 4)),
                neuron: 3,
                instrument_fingerprint: 0,
            }
        );

        // A fire back into its seed's own track keeps the seed step's stamp.
        let mut echo = neural_output(0, 1, 3, 0.0, 1.0);
        echo.event.source = EventSource::Network {
            seed: Some((1, 9)),
            neuron: 3,
            instrument_fingerprint: 0,
        };
        let before = echo.event.clone();
        super::land_network_event(&snapshot, &landing, &mut echo.event);
        assert_eq!(echo.event, before);
    }

    #[test]
    fn resolve_instrument_plocks_returns_only_plocked_params_on_inactive_steps() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        let step = 3;
        state.pattern.instrument_slots[track]
            .apply_descriptor(&EffectDescriptor::builtin_sampler(), 12);
        state.pattern.instrument_slots[track].set_plock(step, 12, 2.0);
        state.pattern.instrument_slots[track].set_plock(step, 13, 0.25);

        let snapshot = state.publish_scheduler_snapshot();
        assert!(!snapshot.tracks[track].steps[step].active);

        let params = resolve_instrument_plocks(&snapshot, track, step, None);

        assert_eq!(
            params.as_slice(),
            vec![
                ScheduledInstrumentParam {
                    target: ScheduledInstrumentParamTarget::Synth,
                    idx: crate::instruments::sampler::PARAM_SPEED,
                    span: 1,
                    value: 2.0,
                },
                ScheduledInstrumentParam {
                    target: ScheduledInstrumentParamTarget::Synth,
                    idx: crate::instruments::sampler::PARAM_SCRUB_OFFSET,
                    span: 1,
                    value: 0.25,
                },
            ]
        );
    }

    #[test]
    fn resolve_instrument_plocks_drops_stale_identity() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        let step = 3;
        state.pattern.instrument_slots[track]
            .apply_descriptor(&EffectDescriptor::builtin_sampler(), 12);
        state.pattern.instrument_slots[track]
            .plocks
            .set(step, 12, 2.0);

        let snapshot = state.publish_scheduler_snapshot();
        let params = resolve_instrument_plocks(&snapshot, track, step, None);

        assert!(params.is_empty());
    }

    #[test]
    fn resolve_sampler_params_drops_stale_identity() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        let step = 3;
        state.pattern.instrument_slots[track]
            .apply_descriptor(&EffectDescriptor::builtin_sampler(), 12);
        state.pattern.instrument_slots[track]
            .plocks
            .set(step, 12, 2.0);

        let snapshot = state.publish_scheduler_snapshot();
        let params = resolve_sampler_params(&snapshot, track, step);

        assert_eq!(params.playback_speed, 1.0);
    }

    #[test]
    fn resolve_sampler_params_carries_slice_controls_and_range_plock_precedence() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        let step = 3;
        let desc = EffectDescriptor::builtin_sampler();
        assert_eq!(
            desc.params[crate::instruments::sampler::SLOT_PARAM_SLICE_MODE].name,
            "slice"
        );
        assert_eq!(
            desc.params[crate::instruments::sampler::SLOT_PARAM_SLICE_SENSITIVITY].name,
            "sens"
        );
        assert_eq!(
            desc.params[crate::instruments::sampler::SLOT_PARAM_SLICE_BASE].name,
            "slice base"
        );
        state.pattern.instrument_slots[track].apply_descriptor(&desc, 12);
        let slot = &state.pattern.instrument_slots[track];
        slot.set_plock(
            step,
            crate::instruments::sampler::SLOT_PARAM_SLICE_MODE,
            1.0,
        );
        slot.set_plock(
            step,
            crate::instruments::sampler::SLOT_PARAM_SLICE_SENSITIVITY,
            0.8,
        );
        slot.set_plock(step, 2, 0.25);

        let mut snapshot = (*state.publish_scheduler_snapshot()).clone();
        // Loaded/rebound slots may carry identity metadata on empty cells.
        // In particular, the unlocked end point must not override slicing.
        Arc::make_mut(&mut snapshot.tracks[track])
            .instrument_slot
            .sync_to_descriptor(&desc, 12);
        let params = resolve_sampler_params(&snapshot, track, step);
        assert_eq!(params.slice_mode, 1.0);
        assert_eq!(params.slice_sensitivity, 0.8);
        assert!(params.start_point_locked);
        assert!(!params.end_point_locked);
    }

    #[test]
    fn unbound_instrument_params_are_not_routed_to_the_modulator() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        let step = 3;
        let desc = EffectDescriptor::builtin_sampler();
        state.pattern.instrument_slots[track].apply_descriptor_with_modulator(&desc, 12, 13);
        state.pattern.instrument_slots[track].set_plock(step, 2, 0.25);

        // `u32::MAX` marks a param with no backing node state. It is numerically
        // above MOD_PARAM_BASE, so an unguarded split would send it to the
        // modulator as idx `u32::MAX - MOD_PARAM_BASE`.
        let mut snapshot = (*state.publish_scheduler_snapshot()).clone();
        Arc::make_mut(&mut snapshot.tracks[track])
            .instrument_slot
            .param_node_indices[2] = u32::MAX;

        let sentinel_as_mod =
            (u32::MAX - crate::instruments::voice_modulator::MOD_PARAM_BASE) as u64;
        for params in [
            super::resolve_instrument_defaults(&snapshot, track),
            super::resolve_instrument_params(&snapshot, track, step, None),
        ] {
            assert!(!params.is_empty());
            assert!(params.iter().all(|param| param.idx != sentinel_as_mod
                && param.idx != u32::MAX as u64));
        }
    }

    #[test]
    fn sampler_slice_mode_survives_an_attack_plock() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        let step = 3;
        let desc = EffectDescriptor::builtin_sampler();
        state.pattern.instrument_slots[track].apply_descriptor_with_modulator(&desc, 12, 13);
        let slot = &state.pattern.instrument_slots[track];
        slot.defaults
            .set(crate::instruments::sampler::SLOT_PARAM_SLICE_MODE, 1.0);
        slot.set_plock(step, 0, 25.0);

        let snapshot = state.publish_scheduler_snapshot();
        let mut params = resolve_sampler_params(&snapshot, track, step);
        let inst = super::resolve_instrument_params(&snapshot, track, step, None);
        super::apply_sampler_instrument_param_overrides(&snapshot, track, &mut params, &inst);
        assert_eq!(params.attack_ms, 25.0);
        assert_eq!(params.slice_mode, 1.0);
        assert!(!params.start_point_locked);
        assert!(!params.end_point_locked);
    }

    #[test]
    fn resolve_sampler_params_carries_beats_warp_controls_by_node_param() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        let step = 3;
        let desc = EffectDescriptor::builtin_sampler();
        let param_idx = |node_idx: u64| {
            desc.params
                .iter()
                .position(|param| param.node_param_idx == node_idx as u32)
                .expect("sampler param should exist")
        };
        let preserve_idx = param_idx(crate::instruments::sampler::PARAM_WARP_PRESERVE);
        let fill_idx = param_idx(crate::instruments::sampler::PARAM_WARP_SEG_LOOP_MODE);
        let decay_idx = param_idx(crate::instruments::sampler::PARAM_WARP_SEG_ENVELOPE);
        let slot = &state.pattern.instrument_slots[track];
        slot.apply_descriptor(&desc, 12);
        slot.defaults
            .set(preserve_idx, crate::instruments::warp_grid::PRESERVE_1_8 as f32);
        slot.defaults
            .set(fill_idx, crate::instruments::sampler::SEG_LOOP_PINGPONG as f32);
        slot.defaults.set(decay_idx, 0.25);

        let snapshot = state.publish_scheduler_snapshot();
        let params = resolve_sampler_params(&snapshot, track, step);
        assert_eq!(params.warp_preserve, crate::instruments::warp_grid::PRESERVE_1_8 as f32);
        assert_eq!(
            params.warp_seg_loop_mode,
            crate::instruments::sampler::SEG_LOOP_PINGPONG as f32
        );
        assert!((params.warp_seg_envelope - 0.25).abs() < 0.0001);

        slot.set_plock(step, preserve_idx, crate::instruments::warp_grid::PRESERVE_1_16 as f32);
        slot.set_plock(step, fill_idx, crate::instruments::sampler::SEG_LOOP_OFF as f32);
        slot.set_plock(step, decay_idx, 0.75);

        let snapshot = state.publish_scheduler_snapshot();
        let params = resolve_sampler_params(&snapshot, track, step);
        assert_eq!(params.warp_preserve, crate::instruments::warp_grid::PRESERVE_1_16 as f32);
        assert_eq!(
            params.warp_seg_loop_mode,
            crate::instruments::sampler::SEG_LOOP_OFF as f32
        );
        assert!((params.warp_seg_envelope - 0.75).abs() < 0.0001);
    }

    #[test]
    fn enqueue_step_event_step_source_carries_sampler_params() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let snapshot = state.publish_scheduler_snapshot();
        let queue = ScheduledEventQueue::<4>::new();
        let mut track_output_events = Vec::new();
        let mut sampler_params = ScheduledSamplerParams::default();
        sampler_params.warp_enabled = 1.0;
        sampler_params.warp_mode = crate::instruments::sampler::WARP_MODE_BEATS as f32;
        sampler_params.sample_bpm = 174.0;
        sampler_params.warp_preserve = crate::instruments::warp_grid::PRESERVE_1_16 as f32;
        sampler_params.warp_seg_loop_mode = crate::instruments::sampler::SEG_LOOP_PINGPONG as f32;
        sampler_params.warp_seg_envelope = 0.5;

        let event = StepEvent {
            track: 0,
            samples_per_step: 6_000.0,
            resolved: test_resolved_step(),
            chord: ScheduledChordData {
                live_origins: [None; crate::audio::MAX_VOICES],
                count: 0,
                notes: [0.0; crate::audio::MAX_VOICES],
                durations: [0.0; crate::audio::MAX_VOICES],
                delays: [0.0; crate::audio::MAX_VOICES],
                step_transpose: 0.0,
            },
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params,
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Step {
                track: 0,
                step: 0,
                instrument_fingerprint: 0,
            },
        };

        assert!(super::enqueue_step_event(
            &queue,
            &snapshot,
            &mut track_output_events,
            0,
            1_000,
            0.0,
            48_000.0,
            0.0,
            event,
        ));

        let scheduled = queue.pop_owned().expect("scheduled step trigger");
        let ScheduledEventKind::ResolvedTrigger { sampler_params, .. } = scheduled.kind else {
            panic!("expected resolved trigger");
        };
        assert_eq!(
            sampler_params.warp_preserve,
            crate::instruments::warp_grid::PRESERVE_1_16 as f32
        );
        assert_eq!(
            sampler_params.warp_seg_loop_mode,
            crate::instruments::sampler::SEG_LOOP_PINGPONG as f32
        );
        assert!((sampler_params.warp_seg_envelope - 0.5).abs() < 0.0001);
    }

    #[test]
    fn resolve_effect_params_routes_modulator_params_to_effect_bank() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        let step = 3;
        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "modded effect".to_string(),
            input_channels: 6,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![
                ParamDescriptor {
                    name: "gain".to_string(),
                    min: 0.0,
                    max: 1.0,
                    default: 0.5,
                    kind: ParamKind::Continuous { unit: None },
                    scaling: ParamScaling::Linear,
                    node_param_idx: 12,
                    node_param_span: 1,
                    percent_ratio: false,
                    host_control: None,
                    ui_metadata: None,
                },
                ParamDescriptor {
                    name: "mod1_source".to_string(),
                    min: 0.0,
                    max: 8.0,
                    default: 0.0,
                    kind: ParamKind::Enum {
                        labels: vec!["off".to_string(), "lfo".to_string()],
                    },
                    scaling: ParamScaling::Linear,
                    node_param_idx: crate::instruments::voice_modulator::MOD_PARAM_BASE
                        + crate::instruments::voice_modulator::PARAM_SLOT_SOURCE as u32,
                    node_param_span: 1,
                    percent_ratio: false,
                    host_control: None,
                    ui_metadata: None,
                },
            ],
        });
        state.pattern.effect_chains[track][0].apply_descriptor_with_modulator(&desc, 42, 77);
        state.pattern.effect_chains[track][0].set_plock(step, 0, 0.75);
        state.pattern.effect_chains[track][0].set_plock(step, 1, 1.0);

        let snapshot = state.publish_scheduler_snapshot();
        let params = resolve_effect_params(&snapshot, track, step, None);

        assert_eq!(
            params,
            vec![
                ScheduledEffectParam::fixed(42, 12, 0.75),
                ScheduledEffectParam::fixed(
                    77,
                    crate::instruments::voice_modulator::PARAM_SLOT_SOURCE as u64,
                    1.0,
                ),
            ]
        );

        // Device-param print (bead eseq-prm): while a print latch is armed,
        // its values beat both the p-lock and the default at resolution time
        // — every trigger stamps all device params from the snapshot, so
        // without the substitution a held printing knob is actively reset to
        // its stale snapshot value on each passing step.
        state.device_print_override.set(
            track,
            vec![(
                crate::sequencer::DeviceParamPrintTarget::Effect {
                    slot_idx: 0,
                    param_idx: 0,
                },
                0.25,
            )],
        );
        let overrides = state.device_print_override.values_for_track(track);
        let params = resolve_effect_params(&snapshot, track, step, overrides.as_ref());
        assert_eq!(params[0], ScheduledEffectParam::fixed(42, 12, 0.25));
        assert_eq!(
            params[1],
            ScheduledEffectParam::fixed(
                77,
                crate::instruments::voice_modulator::PARAM_SLOT_SOURCE as u64,
                1.0,
            ),
            "untouched params keep their p-lock/default resolution",
        );
        assert!(
            state.device_print_override.values_for_track(track + 1).is_none(),
            "the override is track-scoped",
        );
        state.device_print_override.clear();
        assert!(state.device_print_override.values_for_track(track).is_none());
    }

    // eseq-ur4: a stale/legacy pool copy of an effect slot can carry an empty
    // `param_node_indices` while still reporting params. The old positional
    // fallback then treated descriptor param N as node param N — and Space
    // Echo's node param 16 is its sample-rate state slot, not a param, so a
    // knob-scale value landed there and the audio worker aborted on the next
    // block. An unknown layout must produce no params at all.
    #[test]
    fn effect_slot_without_param_layout_pushes_nothing() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        let step = 3;
        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "space echo-ish".to_string(),
            input_channels: 6,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![ParamDescriptor {
                name: "wow".to_string(),
                min: 0.0,
                max: 1.0,
                default: 0.5,
                kind: ParamKind::Continuous { unit: None },
                scaling: ParamScaling::Linear,
                // Descriptor param 16 maps to node param 20; node param 16 is
                // the device's sample-rate state slot.
                node_param_idx: 20,
                node_param_span: 1,
                percent_ratio: false,
                host_control: None,
                ui_metadata: None,
            }],
        });
        state.pattern.effect_chains[track][0].apply_descriptor_with_modulator(&desc, 42, 77);
        state.pattern.effect_chains[track][0].set_plock(step, 0, 0.75);

        let mut snapshot = (*state.publish_scheduler_snapshot()).clone();
        let stale_track = Arc::make_mut(&mut snapshot.tracks[track]);
        stale_track.effect_slots[0].param_node_indices.clear();

        assert!(resolve_effect_params(&snapshot, track, step, None).is_empty());
        assert!(resolve_effect_defaults(&snapshot, track).is_empty());
    }

    #[test]
    fn neuron_output_overrides_apply_only_with_matching_identity() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        state.pattern.instrument_slots[track]
            .apply_descriptor(&EffectDescriptor::builtin_sampler(), 12);
        let mut snapshot = (*state.publish_scheduler_snapshot()).clone();
        let mut neuron = ProjectNeuron::default();
        neuron
            .output_overrides
            .instrument
            .push(ProjectParamOverride {
                target_track: track,
                param_id: ParamNodeId {
                    logical_id: 12,
                    node_param_idx: crate::instruments::sampler::PARAM_SPEED as u32,
                },
                param_index: 12,
                value: 2.5,
            });
        snapshot.neural_networks = vec![ProjectNeuralNetwork {
            id: 1,
            name: "test".to_string(),
            enabled: true,
            num_neurons: 1,
            weights: vec![vec![0.0]],
            neurons: vec![neuron],
            ..ProjectNeuralNetwork::default()
        }];
        let mut event = StepEvent {
            track,
            samples_per_step: 1.0,
            resolved: test_resolved_step(),
            chord: ScheduledChordData {
                live_origins: [None; crate::audio::MAX_VOICES],
                count: 0,
                notes: [0.0; crate::audio::MAX_VOICES],
                durations: [0.0; crate::audio::MAX_VOICES],
                delays: [0.0; crate::audio::MAX_VOICES],
                step_transpose: 0.0,
            },
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: ScheduledSamplerParams::default(),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Network {
                seed: None,
                neuron: 0,
                instrument_fingerprint: 0,
            },
        };

        let parameter_events =
            apply_neuron_output_overrides(&snapshot, 0, Some(event.track), &mut event);
        assert!(parameter_events.instrument.is_empty());
        assert!(parameter_events.effects.is_empty());

        assert_eq!(event.sampler_params.playback_speed, 2.5);
        assert_eq!(
            event.instrument_params.as_slice(),
            &[ScheduledInstrumentParam {
                target: ScheduledInstrumentParamTarget::Synth,
                idx: crate::instruments::sampler::PARAM_SPEED,
                span: 1,
                value: 2.5,
            }]
        );

        let mut stale_snapshot = snapshot.clone();
        stale_snapshot.neural_networks[0].neurons[0]
            .output_overrides
            .instrument[0]
            .param_id = ParamNodeId {
            logical_id: 99,
            node_param_idx: crate::instruments::sampler::PARAM_SPEED as u32,
        };
        let mut stale_event = event.clone();
        stale_event.instrument_params.clear();
        stale_event.sampler_params = ScheduledSamplerParams::default();

        let parameter_events = apply_neuron_output_overrides(
            &stale_snapshot,
            0,
            Some(stale_event.track),
            &mut stale_event,
        );
        assert!(parameter_events.instrument.is_empty());
        assert!(parameter_events.effects.is_empty());

        assert!(stale_event.instrument_params.is_empty());
        assert_eq!(stale_event.sampler_params.playback_speed, 1.0);
    }

    #[test]
    fn neuron_effect_output_overrides_match_modulator_identity() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "modded effect".to_string(),
            input_channels: 6,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![ParamDescriptor {
                name: "mod1_source".to_string(),
                min: 0.0,
                max: 8.0,
                default: 0.0,
                kind: ParamKind::Enum {
                    labels: vec!["off".to_string(), "lfo".to_string()],
                },
                scaling: ParamScaling::Linear,
                node_param_idx: crate::instruments::voice_modulator::MOD_PARAM_BASE
                    + crate::instruments::voice_modulator::PARAM_SLOT_SOURCE as u32,
                node_param_span: 1,
                percent_ratio: false,
                host_control: None,
                ui_metadata: None,
            }],
        });
        state.pattern.effect_chains[track][0].apply_descriptor_with_modulator(&desc, 42, 77);
        let mut snapshot = (*state.publish_scheduler_snapshot()).clone();
        let mut neuron = ProjectNeuron::default();
        neuron
            .output_overrides
            .effects
            .push(ProjectEffectParamOverride {
                target_track: track,
                slot_index: 0,
                param_id: ParamNodeId {
                    logical_id: 77,
                    node_param_idx: crate::instruments::voice_modulator::PARAM_SLOT_SOURCE as u32,
                },
                param_index: 0,
                value: 1.0,
            });
        snapshot.neural_networks = vec![ProjectNeuralNetwork {
            id: 1,
            name: "test".to_string(),
            enabled: true,
            num_neurons: 1,
            weights: vec![vec![0.0]],
            neurons: vec![neuron],
            ..ProjectNeuralNetwork::default()
        }];
        let mut event = StepEvent {
            track,
            samples_per_step: 1.0,
            resolved: test_resolved_step(),
            chord: ScheduledChordData {
                live_origins: [None; crate::audio::MAX_VOICES],
                count: 0,
                notes: [0.0; crate::audio::MAX_VOICES],
                durations: [0.0; crate::audio::MAX_VOICES],
                delays: [0.0; crate::audio::MAX_VOICES],
                step_transpose: 0.0,
            },
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: ScheduledSamplerParams::default(),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Network {
                seed: None,
                neuron: 0,
                instrument_fingerprint: 0,
            },
        };

        let parameter_events =
            apply_neuron_output_overrides(&snapshot, 0, Some(event.track), &mut event);
        assert!(parameter_events.instrument.is_empty());
        assert!(parameter_events.effects.is_empty());

        assert_eq!(
            event.effect_params,
            vec![ScheduledEffectParam::fixed(
                77,
                crate::instruments::voice_modulator::PARAM_SLOT_SOURCE as u64,
                1.0,
            )]
        );

        let mut stale_snapshot = snapshot.clone();
        stale_snapshot.neural_networks[0].neurons[0]
            .output_overrides
            .effects[0]
            .param_id = ParamNodeId {
            logical_id: 42,
            node_param_idx: crate::instruments::voice_modulator::PARAM_SLOT_SOURCE as u32,
        };
        event.effect_params.clear();

        let parameter_events =
            apply_neuron_output_overrides(&stale_snapshot, 0, Some(event.track), &mut event);
        assert!(parameter_events.instrument.is_empty());
        assert!(parameter_events.effects.is_empty());

        assert!(event.effect_params.is_empty());
    }

    #[test]
    fn hidden_neuron_emits_target_parameter_events_without_network_trigger() {
        let state = SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        );
        let sampler_desc = EffectDescriptor::builtin_sampler();
        let sampler_speed_param_idx = sampler_desc
            .params
            .iter()
            .position(|param| param.name == "speed")
            .expect("sampler speed param");
        let sampler_speed_node_param_idx =
            sampler_desc.params[sampler_speed_param_idx].node_param_idx;
        state.pattern.instrument_slots[1].apply_descriptor(&sampler_desc, 12);
        state.pattern.effect_chains[1][0].apply_descriptor(&EffectDescriptor::builtin_filter(), 42);
        let mut snapshot = (*state.publish_scheduler_snapshot()).clone();
        let filter_param_idx = 0;
        let filter_node_param_idx =
            EffectDescriptor::builtin_filter().params[filter_param_idx].node_param_idx;
        let mut neuron = ProjectNeuron::default();
        neuron.route = None;
        neuron
            .output_overrides
            .instrument
            .push(ProjectParamOverride {
                target_track: 1,
                param_id: ParamNodeId {
                    logical_id: 12,
                    node_param_idx: sampler_speed_node_param_idx,
                },
                param_index: sampler_speed_param_idx,
                value: 1.75,
            });
        neuron
            .output_overrides
            .effects
            .push(ProjectEffectParamOverride {
                target_track: 1,
                slot_index: 0,
                param_id: ParamNodeId {
                    logical_id: 42,
                    node_param_idx: filter_node_param_idx,
                },
                param_index: filter_param_idx,
                value: 640.0,
            });
        snapshot.neural_networks = vec![ProjectNeuralNetwork {
            id: 1,
            name: "hidden".to_string(),
            enabled: true,
            num_neurons: 1,
            weights: vec![vec![0.0]],
            neurons: vec![neuron],
            ..ProjectNeuralNetwork::default()
        }];
        let event = StepEvent {
            track: 0,
            samples_per_step: 1.0,
            resolved: test_resolved_step(),
            chord: ScheduledChordData {
                live_origins: [None; crate::audio::MAX_VOICES],
                count: 0,
                notes: [0.0; crate::audio::MAX_VOICES],
                durations: [0.0; crate::audio::MAX_VOICES],
                delays: [0.0; crate::audio::MAX_VOICES],
                step_transpose: 0.0,
            },
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: ScheduledSamplerParams::default(),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Network {
                seed: None,
                neuron: 0,
                instrument_fingerprint: 0,
            },
        };
        let queue = ScheduledEventQueue::<8>::new();
        let mut track_output_events = Vec::new();

        assert!(super::enqueue_neural_output_with_midi_fx(
            &queue,
            &snapshot,
            &mut track_output_events,
            &mut None,
            &mut crate::process::ProcessRuntime::default(),
            None,
            7,
            1234,
            48_000.0,
            0.0,
            NeuralOutput {
                sample_time: 1234,
                event,
                emit_trigger: false,
            },
            false,
        ));

        let first = queue.pop_owned().expect("instrument parameter event");
        assert_eq!(first.pattern_epoch, 7);
        assert_eq!(first.sample_time, 1234);
        match first.kind {
            ScheduledEventKind::InstrumentParams {
                track,
                instrument_params,
                instrument_tensor_params,
            } => {
                assert_eq!(track, 1);
                assert!(instrument_tensor_params.is_empty());
                assert_eq!(
                    instrument_params.as_slice(),
                    &[ScheduledInstrumentParam {
                        target: ScheduledInstrumentParamTarget::Synth,
                        idx: sampler_speed_node_param_idx as u64,
                        span: 1,
                        value: 1.75,
                    }]
                );
            }
            other => panic!("expected instrument params, got {other:?}"),
        }

        let second = queue.pop_owned().expect("effect parameter event");
        assert_eq!(second.pattern_epoch, 7);
        assert_eq!(second.sample_time, 1234);
        match second.kind {
            ScheduledEventKind::EffectParams {
                track,
                effect_params,
            } => {
                assert_eq!(track, 1);
                assert_eq!(
                    effect_params,
                    vec![ScheduledEffectParam::fixed(
                        42,
                        filter_node_param_idx as u64,
                        640.0,
                    )]
                );
            }
            other => panic!("expected effect params, got {other:?}"),
        }
        assert!(queue.pop_owned().is_none());
    }

    #[test]
    fn routed_neuron_emits_cross_track_parameter_event_before_own_trigger() {
        let state = SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        );
        state.pattern.effect_chains[1][0].apply_descriptor(&EffectDescriptor::builtin_filter(), 42);
        let mut snapshot = (*state.publish_scheduler_snapshot()).clone();
        let filter_param_idx = 0;
        let filter_node_param_idx =
            EffectDescriptor::builtin_filter().params[filter_param_idx].node_param_idx;
        let mut neuron = ProjectNeuron::default();
        neuron.route = Some(0);
        neuron
            .output_overrides
            .effects
            .push(ProjectEffectParamOverride {
                target_track: 1,
                slot_index: 0,
                param_id: ParamNodeId {
                    logical_id: 42,
                    node_param_idx: filter_node_param_idx,
                },
                param_index: filter_param_idx,
                value: 900.0,
            });
        snapshot.neural_networks = vec![ProjectNeuralNetwork {
            id: 1,
            name: "cross".to_string(),
            enabled: true,
            num_neurons: 1,
            weights: vec![vec![0.0]],
            neurons: vec![neuron],
            ..ProjectNeuralNetwork::default()
        }];
        let event = StepEvent {
            track: 0,
            samples_per_step: 1.0,
            resolved: test_resolved_step(),
            chord: ScheduledChordData {
                live_origins: [None; crate::audio::MAX_VOICES],
                count: 0,
                notes: [0.0; crate::audio::MAX_VOICES],
                durations: [0.0; crate::audio::MAX_VOICES],
                delays: [0.0; crate::audio::MAX_VOICES],
                step_transpose: 0.0,
            },
            effect_params: Vec::new(),
            instrument_params: ScheduledInstrumentParams::new(),
            instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
            sampler_params: ScheduledSamplerParams::default(),
            rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
            rack_slot_params: Default::default(),
            source: EventSource::Network {
                seed: Some((0, 0)),
                neuron: 0,
                instrument_fingerprint: 0,
            },
        };
        let queue = ScheduledEventQueue::<8>::new();
        let mut track_output_events = Vec::new();

        assert!(super::enqueue_neural_output_with_midi_fx(
            &queue,
            &snapshot,
            &mut track_output_events,
            &mut None,
            &mut crate::process::ProcessRuntime::default(),
            None,
            7,
            1234,
            48_000.0,
            0.0,
            NeuralOutput {
                sample_time: 1234,
                event,
                emit_trigger: true,
            },
            false,
        ));

        let first = queue.pop_owned().expect("cross-track effect parameter event");
        match first.kind {
            ScheduledEventKind::EffectParams {
                track,
                effect_params,
            } => {
                assert_eq!(track, 1);
                assert_eq!(
                    effect_params,
                    vec![ScheduledEffectParam::fixed(
                        42,
                        filter_node_param_idx as u64,
                        900.0,
                    )]
                );
            }
            other => panic!("expected cross-track effect params, got {other:?}"),
        }

        let second = queue.pop_owned().expect("routed network trigger");
        match second.kind {
            ScheduledEventKind::NetworkTrigger {
                track,
                effect_params,
                source_neuron,
                ..
            } => {
                assert_eq!(track, 0);
                assert_eq!(source_neuron, 0);
                assert!(effect_params.is_empty());
            }
            other => panic!("expected routed network trigger, got {other:?}"),
        }
        assert!(queue.pop_owned().is_none());
    }

    #[test]
    fn resolve_instrument_plocks_preserves_param_node_spans() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        let step = 3;
        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "custom".to_string(),
            input_channels: 0,
            output_channels: 1,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: Vec::new(),
            params: vec![
                ParamDescriptor {
                    name: "cutoff".to_string(),
                    min: 80.0,
                    max: 12_000.0,
                    default: 7200.0,
                    kind: ParamKind::Continuous {
                        unit: Some("Hz".to_string()),
                    },
                    scaling: ParamScaling::Linear,
                    node_param_idx: 105,
                    node_param_span: 4,
                    percent_ratio: false,
                    host_control: None,
                    ui_metadata: None,
                },
                ParamDescriptor {
                    name: "__dgen_mod_active__cutoff".to_string(),
                    min: 0.0,
                    max: 1.0,
                    default: 0.0,
                    kind: ParamKind::Boolean,
                    scaling: ParamScaling::Linear,
                    node_param_idx: 109,
                    node_param_span: 1,
                    percent_ratio: false,
                    host_control: None,
                    ui_metadata: None,
                },
            ],
        });
        state.pattern.instrument_slots[track].apply_descriptor(&desc, 12);
        state.pattern.instrument_slots[track].set_plock(step, 0, 9155.0);
        state.pattern.instrument_slots[track].set_plock(step, 1, 1.0);

        let snapshot = state.publish_scheduler_snapshot();
        let params = resolve_instrument_plocks(&snapshot, track, step, None);

        assert_eq!(
            params.as_slice(),
            vec![
                ScheduledInstrumentParam {
                    target: ScheduledInstrumentParamTarget::Synth,
                    idx: 105,
                    span: 4,
                    value: 9155.0,
                },
                ScheduledInstrumentParam {
                    target: ScheduledInstrumentParamTarget::Synth,
                    idx: 109,
                    span: 1,
                    value: 1.0,
                },
            ]
        );
    }

    #[test]
    fn resolve_instrument_tensor_params_uses_default_and_step_plocked_matrix() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        let step = 9;
        let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
            name: "tensor instrument".to_string(),
            input_channels: 0,
            output_channels: 2,
            instrument_modulators: Vec::new(),
            declared_latency_samples: None,
            instrument_modulation_targets: Vec::new(),
            tensor_params: vec![TensorParamDescriptor {
                name: "strike_mask".to_string(),
                shape: vec![2, 2],
                cell_offset: 64,
                default: vec![0.1, 0.2, 0.3, 0.4],
                min: 0.0,
                max: 1.0,
            }],
            params: Vec::new(),
        });
        state.pattern.instrument_slots[track].apply_descriptor(&desc, 12);
        state.pattern.instrument_slots[track]
            .tensor_params
            .set_plock_cell(step, 0, 1, 0.95)
            .expect("tensor p-lock edit");

        let snapshot = state.publish_scheduler_snapshot();
        let defaults = super::resolve_instrument_tensor_params(&snapshot, track, 0);
        let plocked = super::resolve_instrument_tensor_params(&snapshot, track, step);
        let explicit_plocks = super::resolve_instrument_tensor_plocks(&snapshot, track, step);
        let default_only = super::resolve_instrument_tensor_defaults(&snapshot, track);

        assert_eq!(defaults.len(), 1);
        assert_eq!(defaults[0].cell_offset, 64);
        assert_eq!(defaults[0].values, vec![0.1, 0.2, 0.3, 0.4]);
        assert_eq!(default_only.as_slice(), defaults.as_slice());
        assert_eq!(plocked.len(), 1);
        assert_eq!(plocked[0].values, vec![0.1, 0.95, 0.3, 0.4]);
        assert_eq!(explicit_plocks.as_slice(), plocked.as_slice());
        assert_ne!(
            super::instrument_sound_fingerprint(
                &snapshot,
                track,
                ScheduledInstrumentParams::new().as_slice(),
                defaults.as_slice(),
            ),
            super::instrument_sound_fingerprint(
                &snapshot,
                track,
                ScheduledInstrumentParams::new().as_slice(),
                plocked.as_slice(),
            )
        );
    }

    #[test]
    fn track_note_spans_fold_later_notes_into_running_group() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;

        state.pattern.patterns[track].set_step_active(0, true);
        state.pattern.chord_data[track].add_note_with_duration(0, 0.0, 8.0);
        state.pattern.chord_data[track].add_note_with_duration(0, 4.0, 8.0);
        state.pattern.step_data[track].set(0, StepParam::Duration, 8.0);

        state.pattern.patterns[track].set_step_active(4, true);
        state.pattern.step_data[track].set(4, StepParam::Transpose, 7.0);
        state.pattern.step_data[track].set(4, StepParam::Duration, 4.0);

        let snapshot = state.publish_scheduler_snapshot();
        let first_group = track_note_spans_for_trigger(&snapshot, track, 0);
        assert_eq!(first_group.len(), 3);
        assert_eq!(first_group[0].transpose, 0.0);
        assert_eq!(first_group[1].transpose, 4.0);
        assert_eq!(first_group[2].transpose, 7.0);
        assert_eq!(first_group[2].start_beats, 1.0);
        assert_eq!(first_group[2].end_beats, 2.0);

        let later_group = track_note_spans_for_trigger(&snapshot, track, 4);
        assert!(later_group.is_empty());
    }

    #[test]
    fn track_note_spans_include_step_delay_in_start_time() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;

        state.pattern.patterns[track].set_step_active(0, true);
        state.pattern.step_data[track].set(0, StepParam::Delay, 0.5);
        state.pattern.step_data[track].set(0, StepParam::Duration, 0.5);

        state.pattern.patterns[track].set_step_active(1, true);
        state.pattern.step_data[track].set(1, StepParam::Transpose, 7.0);
        state.pattern.step_data[track].set(1, StepParam::Delay, 0.25);
        state.pattern.step_data[track].set(1, StepParam::Duration, 1.0);

        let snapshot = state.publish_scheduler_snapshot();
        let first_group = track_note_spans_for_trigger(&snapshot, track, 0);
        assert_eq!(first_group.len(), 1);
        assert_eq!(first_group[0].start_beats, 0.0);
        assert_eq!(first_group[0].end_beats, 0.125);

        let later_group = track_note_spans_for_trigger(&snapshot, track, 1);
        assert_eq!(later_group.len(), 1);
        assert_eq!(later_group[0].transpose, 7.0);
        assert_eq!(later_group[0].start_beats, 0.0);
        assert_eq!(later_group[0].end_beats, 0.25);
    }

    #[test]
    fn track_note_spans_include_per_note_delays_for_strums() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;

        state.pattern.patterns[track].set_step_active(0, true);
        state.pattern.chord_data[track].add_note_with_timing(0, 0.0, 1.0, 0.0);
        state.pattern.chord_data[track].add_note_with_timing(0, 4.0, 1.0, 0.25);
        state.pattern.chord_data[track].add_note_with_timing(0, 7.0, 1.0, 0.5);

        let snapshot = state.publish_scheduler_snapshot();
        let spans = track_note_spans_for_trigger(&snapshot, track, 0);

        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].transpose, 0.0);
        assert_eq!(spans[0].start_beats, 0.0);
        assert_eq!(spans[1].transpose, 4.0);
        assert_eq!(spans[1].start_beats, 0.0625);
        assert_eq!(spans[2].transpose, 7.0);
        assert_eq!(spans[2].start_beats, 0.125);
    }

    #[test]
    fn track_note_spans_include_strums_with_no_gridline_note() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;

        state.pattern.patterns[track].set_step_active(0, true);
        state.pattern.chord_data[track].add_note_with_timing(0, 0.0, 1.0, 0.25);
        state.pattern.chord_data[track].add_note_with_timing(0, 4.0, 1.0, 0.5);

        let snapshot = state.publish_scheduler_snapshot();
        let spans = track_note_spans_for_trigger(&snapshot, track, 0);

        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].start_beats, 0.0625);
        assert_eq!(spans[1].start_beats, 0.125);
    }

    #[test]
    fn scheduler_note_grouping_follows_staggered_piano_roll_pattern() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;

        state.pattern.patterns[track].set_step_active(0, true);
        state.pattern.chord_data[track].add_note_with_duration(0, 0.0, 12.0);
        state.pattern.chord_data[track].add_note_with_duration(0, 7.0, 4.0);
        state.pattern.step_data[track].set(0, StepParam::Duration, 12.0);

        state.pattern.patterns[track].set_step_active(4, true);
        state.pattern.step_data[track].set(4, StepParam::Transpose, 12.0);
        state.pattern.step_data[track].set(4, StepParam::Duration, 8.0);

        state.pattern.patterns[track].set_step_active(8, true);
        state.pattern.step_data[track].set(8, StepParam::Transpose, 19.0);
        state.pattern.step_data[track].set(8, StepParam::Duration, 2.0);

        state.pattern.patterns[track].set_step_active(12, true);
        state.pattern.step_data[track].set(12, StepParam::Transpose, 24.0);
        state.pattern.step_data[track].set(12, StepParam::Duration, 4.0);

        state.toggle_play();
        let snapshot = state.publish_scheduler_snapshot();
        let mut clock = SnapshotSequencerClock::new(48_000);
        let triggers = clock.process_chunk(84_000, &snapshot, &state);
        let active_trigger_steps = triggers
            .iter()
            .filter(|trigger| snapshot.tracks[trigger.track].steps[trigger.step].active)
            .map(|trigger| trigger.step)
            .collect::<Vec<_>>();
        assert_eq!(active_trigger_steps, vec![0, 4, 8, 12]);

        let first_group = track_note_spans_for_trigger(&snapshot, track, 0);
        let first_transposes = first_group
            .iter()
            .map(|note| note.transpose)
            .collect::<Vec<_>>();
        let first_starts = first_group
            .iter()
            .map(|note| note.start_beats)
            .collect::<Vec<_>>();
        let first_ends = first_group
            .iter()
            .map(|note| note.end_beats)
            .collect::<Vec<_>>();
        assert_eq!(first_transposes, vec![0.0, 7.0, 12.0, 19.0]);
        assert_eq!(first_starts, vec![0.0, 0.0, 1.0, 2.0]);
        assert_eq!(first_ends, vec![3.0, 1.0, 3.0, 2.5]);

        assert!(track_note_spans_for_trigger(&snapshot, track, 4).is_empty());
        assert!(track_note_spans_for_trigger(&snapshot, track, 8).is_empty());

        let next_group = track_note_spans_for_trigger(&snapshot, track, 12);
        assert_eq!(next_group.len(), 1);
        assert_eq!(next_group[0].transpose, 24.0);
        assert_eq!(next_group[0].start_beats, 0.0);
        assert_eq!(next_group[0].end_beats, 1.0);
    }

    #[test]
    fn active_note_spans_at_beat_exposes_current_sequenced_pool_for_live_join() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;

        state.pattern.patterns[track].set_step_active(0, true);
        state.pattern.chord_data[track].add_note_with_duration(0, 0.0, 8.0);
        state.pattern.chord_data[track].add_note_with_duration(0, 7.0, 4.0);
        state.pattern.step_data[track].set(0, StepParam::Duration, 8.0);

        state.pattern.patterns[track].set_step_active(4, true);
        state.pattern.step_data[track].set(4, StepParam::Transpose, 12.0);
        state.pattern.step_data[track].set(4, StepParam::Duration, 4.0);

        let snapshot = state.publish_scheduler_snapshot();
        let spans = track_active_note_spans_at_beat(&snapshot, track, 1.0, 0.25);
        let transposes = spans.iter().map(|span| span.transpose).collect::<Vec<_>>();

        assert_eq!(transposes, vec![0.0, 12.0]);
        assert!(spans.iter().all(|span| span.start_beats == 0.0));
        assert!(spans.iter().all(|span| span.end_beats <= 0.25));
    }

    #[test]
    fn midi_fx_window_events_clip_recorded_notes_to_tick_windows() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        state.pattern.track_params[track].set_midi_fx_chain(vec!["arp".to_string()]);
        let midi_fx_descriptors = lisp_host::load_midi_fx_descriptors();
        let arp_desc = midi_fx_descriptors
            .iter()
            .find(|desc| desc.name == "arp")
            .expect("arp descriptor");
        state.pattern.midi_fx_slots[track][0].apply_descriptor(arp_desc, 0);
        state.pattern.midi_fx_slots[track][0].defaults.set(0, 4.0);

        state.pattern.patterns[track].set_step_active(0, true);
        state.pattern.chord_data[track].add_note_with_duration(0, 0.0, 8.0);
        state.pattern.chord_data[track].add_note_with_duration(0, 4.0, 8.0);
        state.pattern.chord_data[track].add_note_with_duration(0, 7.0, 8.0);
        state.pattern.step_data[track].set(0, StepParam::Duration, 8.0);

        let snapshot = state.publish_scheduler_snapshot();
        let events = midi_fx_window_events_from_step(
            &snapshot,
            &midi_fx_descriptors,
            track,
            0,
            6_000.0,
            0.25,
            24_000.0,
            0.0,
            ResolvedStep {
                duration: 8.0,
                velocity: 0.8,
                speed: 1.0,
                aux_a: 0.0,
                aux_b: 0.0,
                transpose: 0.0,
                pan: 0.0,
                chop: 1.0,
                retrig: crate::sequencer::StepParam::Retrig.default_value(),
                retrig_rate: crate::sequencer::StepParam::RetrigRate.default_value(),
                variant: 0.0,
            },
            Vec::new(),
            ScheduledInstrumentParams::new(),
            ScheduledInstrumentTensorParams::new(),
        );

        assert_eq!(events.len(), 8);
        for (idx, event) in events.iter().enumerate() {
            assert_eq!(event.offset_beats, idx as f32 * 0.25);
            assert_eq!(event.samples_per_step, 6_000.0);
            assert_eq!(event.step_beats, 0.25);
            assert_eq!(event.resolved.duration, 1.0);
            assert_eq!(event.chord, vec![0.0, 4.0, 7.0]);
            let spans = event.note_spans.as_ref().expect("window spans");
            assert_eq!(spans.len(), 3);
            assert!(spans.iter().all(|span| span.start_beats == 0.0));
            assert!(spans.iter().all(|span| span.end_beats <= 0.25));
            assert_eq!(event.arp_phase_beats, idx as f32 * 0.25);
        }
    }

    #[test]
    fn midi_fx_window_events_do_not_treat_event_param_as_tick_rate() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        state.pattern.track_params[track].set_midi_fx_chain(vec!["trigger-to-track".to_string()]);
        let midi_fx_descriptors = lisp_host::load_midi_fx_descriptors();
        let trigger_desc = midi_fx_descriptors
            .iter()
            .find(|desc| desc.name == "trigger-to-track")
            .expect("trigger-to-track descriptor");
        state.pattern.midi_fx_slots[track][0].apply_descriptor(trigger_desc, 0);
        state.pattern.midi_fx_slots[track][0].defaults.set(0, 6.0);

        state.pattern.patterns[track].set_step_active(0, true);
        state.pattern.chord_data[track].add_note_with_duration(0, 0.0, 8.0);
        state.pattern.chord_data[track].add_note_with_duration(0, 7.0, 8.0);
        state.pattern.step_data[track].set(0, StepParam::Duration, 8.0);

        let snapshot = state.publish_scheduler_snapshot();
        assert!(
            super::midi_fx_clock_tick_beats(&snapshot, &midi_fx_descriptors, track, 0).is_none()
        );

        let events = midi_fx_window_events_from_step(
            &snapshot,
            &midi_fx_descriptors,
            track,
            0,
            48_000.0,
            2.0,
            24_000.0,
            0.0,
            ResolvedStep {
                duration: 8.0,
                velocity: 0.8,
                speed: 1.0,
                aux_a: 0.0,
                aux_b: 0.0,
                transpose: 0.0,
                pan: 0.0,
                chop: 1.0,
                retrig: crate::sequencer::StepParam::Retrig.default_value(),
                retrig_rate: crate::sequencer::StepParam::RetrigRate.default_value(),
                variant: 0.0,
            },
            Vec::new(),
            ScheduledInstrumentParams::new(),
            ScheduledInstrumentTensorParams::new(),
        );

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].samples_per_step, 48_000.0);
        assert_eq!(events[0].step_beats, 2.0);
        assert_eq!(
            events[0]
                .note_spans
                .as_ref()
                .expect("source note spans")
                .len(),
            2
        );
    }

    #[test]
    fn midi_fx_window_events_do_not_clock_spatial_harmonic_delay() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        state.pattern.track_params[track]
            .set_midi_fx_chain(vec!["spatial-harmonic-delay".to_string()]);
        let midi_fx_descriptors = lisp_host::load_midi_fx_descriptors();
        let spatial_desc = midi_fx_descriptors
            .iter()
            .find(|desc| desc.name == "spatial-harmonic-delay")
            .expect("spatial-harmonic-delay descriptor");
        state.pattern.midi_fx_slots[track][0].apply_descriptor(spatial_desc, 0);
        state.pattern.midi_fx_slots[track][0].defaults.set(0, 4.0);

        state.pattern.patterns[track].set_step_active(0, true);
        state.pattern.chord_data[track].add_note_with_duration(0, 0.0, 4.0);
        state.pattern.step_data[track].set(0, StepParam::Duration, 4.0);

        let snapshot = state.publish_scheduler_snapshot();
        assert!(
            super::midi_fx_clock_tick_beats(&snapshot, &midi_fx_descriptors, track, 0).is_none()
        );

        let events = midi_fx_window_events_from_step(
            &snapshot,
            &midi_fx_descriptors,
            track,
            0,
            48_000.0,
            1.0,
            48_000.0,
            0.0,
            ResolvedStep {
                duration: 4.0,
                velocity: 0.8,
                speed: 1.0,
                aux_a: 0.0,
                aux_b: 0.0,
                transpose: 0.0,
                pan: 0.0,
                chop: 1.0,
                retrig: crate::sequencer::StepParam::Retrig.default_value(),
                retrig_rate: crate::sequencer::StepParam::RetrigRate.default_value(),
                variant: 0.0,
            },
            Vec::new(),
            ScheduledInstrumentParams::new(),
            ScheduledInstrumentTensorParams::new(),
        );

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].samples_per_step, 48_000.0);
        assert_eq!(events[0].step_beats, 1.0);
        let spans = events[0].note_spans.as_ref().expect("source note spans");
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].start_beats, 0.0);
        assert_eq!(spans[0].end_beats, 1.0);
    }

    #[test]
    fn midi_fx_window_events_clock_beat_repeat_over_source_duration() {
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let track = 0;
        state.pattern.track_params[track].set_midi_fx_chain(vec!["beat-repeat".to_string()]);
        let midi_fx_descriptors = lisp_host::load_midi_fx_descriptors();
        let repeat_desc = midi_fx_descriptors
            .iter()
            .find(|desc| desc.name == "beat-repeat")
            .expect("beat-repeat descriptor");
        state.pattern.midi_fx_slots[track][0].apply_descriptor(repeat_desc, 0);
        state.pattern.midi_fx_slots[track][0].defaults.set(0, 4.0);

        state.pattern.patterns[track].set_step_active(0, true);
        state.pattern.chord_data[track].add_note_with_duration(0, 0.0, 4.0);
        state.pattern.step_data[track].set(0, StepParam::Duration, 4.0);

        let snapshot = state.publish_scheduler_snapshot();
        assert_eq!(
            super::midi_fx_clock_tick_beats(&snapshot, &midi_fx_descriptors, track, 0),
            Some(0.25)
        );

        let events = midi_fx_window_events_from_step(
            &snapshot,
            &midi_fx_descriptors,
            track,
            0,
            48_000.0,
            1.0,
            48_000.0,
            0.0,
            ResolvedStep {
                duration: 4.0,
                velocity: 0.8,
                speed: 1.0,
                aux_a: 0.0,
                aux_b: 0.0,
                transpose: 0.0,
                pan: 0.0,
                chop: 1.0,
                retrig: crate::sequencer::StepParam::Retrig.default_value(),
                retrig_rate: crate::sequencer::StepParam::RetrigRate.default_value(),
                variant: 0.0,
            },
            Vec::new(),
            ScheduledInstrumentParams::new(),
            ScheduledInstrumentTensorParams::new(),
        );

        assert_eq!(events.len(), 4);
        for (idx, event) in events.iter().enumerate() {
            assert_eq!(event.offset_beats, idx as f32 * 0.25);
            assert_eq!(event.samples_per_step, 12_000.0);
            assert_eq!(event.step_beats, 0.25);
            assert_eq!(event.resolved.duration, 1.0);
            assert_eq!(event.chord, vec![0.0]);
        }
    }

    #[test]
    fn event_driven_live_midi_fx_processes_pending_note_once() {
        let state = Arc::new(SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        state.pattern.track_params[0].set_midi_fx_chain(vec!["trigger-to-track".to_string()]);
        let trigger_desc = lisp_host::load_midi_fx_descriptor("trigger-to-track")
            .expect("trigger-to-track descriptor");
        state.pattern.midi_fx_slots[0][0].apply_descriptor(&trigger_desc, 0);
        state.pattern.midi_fx_slots[0][0].defaults.set(0, 2.0);
        let snapshot = state.publish_scheduler_snapshot();
        let mut runtime = lisp_host::ScratchControlRuntime::new(
            Arc::clone(&state),
            vec![Vec::new(), Vec::new()],
            vec![
                EffectDescriptor::builtin_sampler(),
                EffectDescriptor::builtin_sampler(),
            ],
            0,
            0,
        );
        runtime
            .eval(&lisp_host::load_midi_fx_library_source())
            .unwrap();
        let queue = ScheduledEventQueue::<8>::new();
        let mut live_tracks: [super::LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| super::LiveMidiFxTrackState::default());
        live_tracks[0].notes.push(super::LiveMidiFxNote {
            generation: 0,
            source: None,
            transpose: 7.0,
            velocity: 0.8,
            pending_event: true,
        });

        assert!(super::schedule_live_midi_fx(
            Some(&mut runtime),
            &state,
            &snapshot,
            &queue,
            0,
            1_000,
            0.0,
            512,
            48_000,
            &mut live_tracks,
            false,
        ));

        let mut tracks = Vec::new();
        while let Some(event) = queue.pop_owned() {
            match event.kind {
                ScheduledEventKind::ResolvedTrigger {
                    track, resolved, ..
                } => {
                    assert_eq!(event.sample_time, 1_000);
                    assert_eq!(resolved.transpose, 7.0);
                    tracks.push(track);
                }
                other => panic!("expected resolved trigger, got {other:?}"),
            }
        }
        tracks.sort_unstable();
        assert_eq!(tracks, vec![0, 1]);

        assert!(super::schedule_live_midi_fx(
            Some(&mut runtime),
            &state,
            &snapshot,
            &queue,
            0,
            1_256,
            0.0,
            512,
            48_000,
            &mut live_tracks,
            false,
        ));
        assert!(queue.pop_owned().is_none());
    }

    #[test]
    fn live_midi_fx_holds_follow_source_identity_across_ports_channels_and_transpose() {
        use crate::sequencer::{KeyboardTrigger, LiveNoteSource};
        let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
        let snapshot = state.publish_scheduler_snapshot();
        let (tx, rx) = std::sync::mpsc::channel();
        let mut live_tracks: [super::LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| super::LiveMidiFxTrackState::default());
        let note = |port, channel| KeyboardTrigger {
            generation: 0,
            source: Some(LiveNoteSource::Midi { port, channel, note: 60 }),
            track: 0, transpose: 0.0, velocity: 0.8, note_off: false, variant: 0,
        };
        let a = note(0, 0);
        let b = note(1, 0);
        let c = note(0, 1);
        for event in [a, b, c] { tx.send(event).unwrap(); }
        super::drain_live_keyboard_inputs(&rx, &snapshot, 1000, &mut live_tracks);
        assert_eq!(live_tracks[0].notes.len(), 3);
        live_tracks[0].notes[0].pending_event = false;
        tx.send(KeyboardTrigger { transpose: 12.0, velocity: 0.6, ..a }).unwrap();
        super::drain_live_keyboard_inputs(&rx, &snapshot, 1100, &mut live_tracks);
        assert_eq!(live_tracks[0].notes.len(), 3, "repress replaces only its own hold");
        let updated = live_tracks[0].notes.iter().find(|n| n.source == a.source).unwrap();
        assert_eq!(updated.transpose, 12.0);
        assert_eq!(updated.velocity, 0.6);
        assert!(updated.pending_event);
        for event in [b, c] {
            tx.send(KeyboardTrigger { note_off: true, ..event }).unwrap();
        }
        super::drain_live_keyboard_inputs(&rx, &snapshot, 1200, &mut live_tracks);
        assert_eq!(live_tracks[0].notes.len(), 1);
        assert_eq!(live_tracks[0].notes[0].source, a.source);
        assert_eq!(live_tracks[0].next_tick_sample, 1000);
        // Release carries the original pitch, as it does after a keyboard
        // octave change. The source identity still closes the updated hold.
        tx.send(KeyboardTrigger { note_off: true, ..a }).unwrap();
        super::drain_live_keyboard_inputs(&rx, &snapshot, 1300, &mut live_tracks);
        assert!(live_tracks[0].notes.is_empty());
        assert_eq!(live_tracks[0].next_tick_sample, 0);
        assert!(!live_tracks[0].quantize_next_tick);
    }

    #[test]
    fn live_midi_fx_start_quantizes_to_next_tick() {
        let rendered_sample = 48_000;
        let samples_per_quarter = 24_000.0;

        assert_eq!(
            quantized_live_tick_sample(rendered_sample, 1.25, 0.25, samples_per_quarter),
            rendered_sample
        );
        assert_eq!(
            quantized_live_tick_sample(rendered_sample, 1.30, 0.25, samples_per_quarter),
            rendered_sample + 4_800
        );
    }

    // ------------------------------------------------------------------
    // Song mode: deterministic scheduler tests (docs/song-mode-spec.md 14.3)
    // ------------------------------------------------------------------

    fn song_mode_configure_pattern(data: &mut crate::sequencer::TrackPatternData, transpose: f32) {
        data.track_params.num_steps = 16;
        for step in 0..16 {
            data.track_bits[step / 64] |= 1 << (step % 64);
            data.step_data[step][StepParam::Transpose.index()] = transpose;
        }
    }

    /// Two tracks, three scenes. Scene `s` resolves every track to a fully
    /// active 16-step pattern with transpose `s + 1`, so an observed trigger
    /// identifies which row's snapshot scheduled it. Track 0 additionally has
    /// an extra pool pattern (transpose 9) used as a row override target;
    /// its id is returned.
    fn song_mode_fixture() -> (Arc<SequencerState>, crate::sequencer::PatternId) {
        let state = Arc::new(SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        let override_id = state.with_scenes_mut(|scenes| {
            let snapshots = vec![
                crate::sequencer::PatternSnapshot::new_default(2, &[]),
                crate::sequencer::PatternSnapshot::new_default(2, &[]),
                crate::sequencer::PatternSnapshot::new_default(2, &[]),
            ];
            *scenes = crate::sequencer::ProjectScenes::from_pattern_snapshots(&snapshots, 0);
            for scene in 0..3 {
                for track in 0..2 {
                    let id = scenes.scenes[scene].cells[track].expect("scene cell");
                    assert!(scenes.track_pools[track].edit(id, |data| {
                        song_mode_configure_pattern(data, (scene + 1) as f32);
                    }));
                }
            }
            let mut extra = scenes.track_pools[0]
                .get(crate::sequencer::PatternId(1))
                .expect("source pattern")
                .clone();
            song_mode_configure_pattern(&mut extra, 9.0);
            scenes.track_pools[0].insert(extra)
        });
        (state, override_id)
    }

    fn song_mode_row(
        id: u64,
        start_beat: f64,
        scene: usize,
        overrides: Vec<(usize, u64)>,
    ) -> crate::sequencer::ProjectSongRow {
        crate::sequencer::ProjectSongRow {
            id: crate::sequencer::SongRowId(id),
            start_beat,
            scene: Some(scene),
            overrides: overrides
                .into_iter()
                .map(|(track, pattern_id)| crate::sequencer::ProjectSongTrackOverride::new(track, Some(pattern_id)))
                .collect(),
            rack_clips: Vec::new(),
        }
    }

    fn song_mode_commit(
        state: &SequencerState,
        rows: Vec<crate::sequencer::ProjectSongRow>,
        end_beat: f64,
        loop_enabled: bool,
    ) {
        let next_row_id = rows.iter().map(|row| row.id.0 + 1).max().unwrap_or(0);
        state.set_committed_song(Some(crate::sequencer::ProjectSong {
            rows,
            end_beat,
            loop_enabled,
            loop_range: None,
            next_row_id,
        }));
    }

    /// Song-mode graph harness: a variable `line` graph of 2 nodes seeded from track 0 with a
    /// 2-step delay, node 1 routed to track 1, resetting every 4 beats.
    /// Scene 0 leaves the 0->1 edge at weight 0 (silent); scene 1 opens it
    /// and starts node 1 hot on every reset, so node 1 fires alone one step
    /// after each reset, before the first seed arrives. The live session
    /// stays on scene 0 throughout, as it does in the app until the control
    /// thread mirrors the audible row.
    fn song_graph_scene_fixture() -> Arc<SequencerState> {
        let (state, _) = song_mode_fixture();
        publish_test_graph_sequencer(
            Arc::clone(&state),
            r#"
            (def-sequencer "song-row-graph"
              :shape (line :default 2 :min 1 :max 4)
              :energy-decay 1
              :reset-every 4
              :seed-on-reset 0
              :max-poly 8
              :max-poly-selection :deterministic
              :duration (steps 1)
              (def-node nrn
                :resolution :16
                :delay 2
                :quantize :16
                :route 1
                :seed-from 0
                :reduce :sum
                :params ((threshold :float 0 4 :default 0.5))
                :state ((energy :leak (per-step :energy-decay)))
                :update (if (>= (energy) (param :threshold))
                          (emit :note (in-note) :vel (in-vel))
                          false))
              (edges
                :from nrn
                :to nrn
                :topology (all-to-all)
                :gather (edge :weight)
                :params ((weight :float -1 1 :default 0))))
            "#,
        );
        let published = state
            .published_sequencers()
            .into_iter()
            .find(|seq| seq.name == "song-row-graph")
            .expect("published graph");
        let manifest = published.graph.as_ref().expect("graph manifest");
        let edge_group = crate::graph::edge_set_group_id(&manifest.edge_sets[0]);
        let overrides = |weight: f64, hot: f64| ProjectGraphOverrides {
            sequencer_id: published.id,
            sequencer_name: published.name.clone(),
            owner_rack: None,
            node_intrinsics: vec![ProjectGraphNodeIntrinsicOverride {
                group: "nrn".to_string(),
                instance: 1,
                resolution: None,
                delay_steps: None,
                quantize: None,
                route: None,
                route_variant: None,
                seed_from: Some(ProjectGraphSeedFrom::Tracks(Vec::new())),
                seed_on_reset: Some(hot),
                duration: None,
                swing: None,
                neural_group: None,
                process_chain: None,
            }],
            node_params: Vec::new(),
            edge_params: vec![ProjectGraphEdgeParamOverride {
                group: edge_group.clone(),
                from: 0,
                to: 1,
                param: "weight".to_string(),
                value: weight,
            }],
            reset_every_beats: None,
            max_poly: None,
            max_poly_selection: None,
            node_count: None,
            group_gain: None,
            group_coupling: None,
            group_trace_decay: None,
            group_coupling_scale: None,
            group_excite_floor: None,
        };
        state.with_scenes_mut(|scenes| {
            scenes.scenes[0].graph_overrides = vec![overrides(0.0, 0.0)];
            scenes.scenes[1].graph_overrides = vec![overrides(1.0, 2.0)];
        });
        state
    }

    /// Drive a committed song through the production lookahead in small
    /// blocks, with graph runtimes reconciled from the LIVE snapshot and
    /// rewound first (as the worker does on Play), and return track-1 graph triggers as
    /// `(sample, transpose)`.
    fn drive_song_graph(
        state: &Arc<SequencerState>,
        rows: Vec<crate::sequencer::ProjectSongRow>,
        end_beat: f64,
    ) -> Vec<(u64, f32)> {
        song_mode_commit(state, rows, end_beat, false);
        let song = state.preflight_runtime_song().expect("preflight song");
        state.transport.playing.store(true, Ordering::Relaxed);
        let base = state.publish_scheduler_snapshot();
        let samples_per_quarter = 48_000.0 * 60.0 / base.transport.bpm as f64;
        let queue = Box::new(ScheduledEventQueue::<256>::new());
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        let manifests = state
            .published_sequencers()
            .into_iter()
            .filter_map(|seq| seq.graph)
            .collect::<Vec<_>>();
        reconcile_graph_runtimes(
            manifests,
            &base.graph_overrides,
            &[],
            &mut scheduler.graph_runtimes,
            &mut scheduler.graph_manifests,
            0.0,
        );
        // Play rewinds every graph before the song's first chunk.
        for graph in &mut scheduler.graph_runtimes {
            graph.reset_transport(0.0);
        }
        scheduler.song = Some(
            crate::sequencer::SongPlaybackRuntime::new(song, 0.0, samples_per_quarter)
                .expect("song playback runtime"),
        );
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime =
            Some(lisp_host::scratch_runtime_with_fallbacks(Arc::clone(state), 0, 0));
        let block = 1_000_usize;
        let end_sample = (end_beat * samples_per_quarter) as u64;
        let mut scheduled_until = 0_u64;
        let mut rendered = 0_u64;
        let mut fires = Vec::new();
        while rendered < end_sample {
            let result = schedule_playing_lookahead(
                &mut scheduler,
                state,
                &base,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                base.transport.pattern_epoch,
                rendered,
                4_000,
                48_000,
                block,
                samples_per_quarter,
                scheduled_until,
                false,
                false,
            );
            scheduled_until = result.scheduled_until_sample;
            fires.extend(
                observed_triggers(&queue)
                    .into_iter()
                    .filter(|event| event.kind == ScheduledTriggerKind::Network && event.track == 1)
                    .map(|event| (event.sample_time, event.transpose)),
            );
            rendered += block as u64;
        }
        fires.sort_by_key(|(sample, _)| *sample);
        fires
    }

    /// An arranged switch onto a scene must drive the graph exactly as
    /// starting the transport on that scene does: the row's own graph
    /// overrides govern from its first beat (here the reset boundary), not
    /// the live session's until the control thread mirrors the row.
    #[test]
    fn song_row_switch_drives_graph_like_a_fresh_start_on_that_scene() {
        run_with_scheduler_stack(|| {
            let beat = 24_000_u64;
            let fresh = drive_song_graph(
                &song_graph_scene_fixture(),
                vec![song_mode_row(1, 0.0, 1, Vec::new())],
                4.0,
            );
            assert!(!fresh.is_empty(), "scene 1 opens the graph edge");

            let switched = drive_song_graph(
                &song_graph_scene_fixture(),
                vec![
                    song_mode_row(1, 0.0, 0, Vec::new()),
                    song_mode_row(2, 4.0, 1, Vec::new()),
                ],
                8.0,
            );
            let second_row = switched
                .iter()
                .filter(|(sample, _)| *sample >= 4 * beat)
                .map(|(sample, transpose)| (sample - 4 * beat, *transpose))
                .collect::<Vec<_>>();
            assert_eq!(second_row, fresh);
        });
    }

    /// Play on an empty arrangement auto-latches the selected scene (takes
    /// spec 10): the scene latch hands scene-level authority to the session,
    /// so the graph must run the live scene's overrides, not the unscened
    /// row's empty set.
    #[test]
    fn scene_latched_song_drives_graph_from_the_live_scene() {
        run_with_scheduler_stack(|| {
            let fresh = drive_song_graph(
                &song_graph_scene_fixture(),
                vec![song_mode_row(1, 0.0, 1, Vec::new())],
                4.0,
            );
            assert!(!fresh.is_empty(), "scene 1 opens the graph edge");

            let state = song_graph_scene_fixture();
            // The auto-latch launches the selected scene into the session.
            state
                .launch_scene(
                    1,
                    2,
                    &[-1, -1],
                    &[48_000, 48_000],
                    &[String::from("a"), String::from("b")],
                    &[crate::sequencer::InstrumentType::Sampler, crate::sequencer::InstrumentType::Sampler],
                )
                .expect("launch scene 1");
            state.latch_song_manual_override_all(2);
            let mut empty = song_mode_row(1, 0.0, 0, Vec::new());
            empty.scene = None;
            let latched = drive_song_graph(&state, vec![empty], 4.0);
            assert_eq!(latched, fresh);
        });
    }

    /// A first row whose overrides change the graph's node count rebuilds
    /// the runtime on the Play rewind beat; the rebuilt graph must still run
    /// that rewind (and its reset seeds) instead of free-running from a
    /// realign.
    #[test]
    fn graph_rebuilt_on_the_play_beat_plays_like_a_fresh_start() {
        run_with_scheduler_stack(|| {
            let fresh = drive_song_graph(
                &song_graph_scene_fixture(),
                vec![song_mode_row(1, 0.0, 1, Vec::new())],
                4.0,
            );
            assert!(!fresh.is_empty(), "scene 1 opens the graph edge");

            let state = song_graph_scene_fixture();
            state.with_scenes_mut(|scenes| {
                scenes.scenes[0].graph_overrides[0].node_count = Some(3);
            });
            let rebuilt = drive_song_graph(&state, vec![song_mode_row(1, 0.0, 1, Vec::new())], 4.0);
            assert_eq!(rebuilt, fresh);
        });
    }

    /// A quantized session launch onto a scene, landing on its reset
    /// boundary, must drive the graph exactly as starting the transport on
    /// that scene does, even though the control-side mirror (and the worker's
    /// reconcile to the live scene) lands a few blocks after the boundary.
    #[test]
    fn session_boundary_launch_drives_graph_like_a_fresh_start_on_that_scene() {
        use crate::quantized_launch::{LaunchQuantize, PatternLaunchTarget, QuantizedLaunchOwner};

        run_with_scheduler_stack(|| {
            let beat = 24_000_u64;
            let fresh = drive_song_graph(
                &song_graph_scene_fixture(),
                vec![song_mode_row(1, 0.0, 1, Vec::new())],
                4.0,
            );
            assert!(!fresh.is_empty(), "scene 1 opens the graph edge");

            let state = song_graph_scene_fixture();
            state.transport.playing.store(true, Ordering::Relaxed);
            let mut base = state.publish_scheduler_snapshot();
            let launch = state
                .preflight_pattern_launch_snapshot(&PatternLaunchTarget::Scene { scene: 1 })
                .expect("scene 1 preflights");
            state
                .quantized_launches()
                .schedule(
                    PatternLaunchTarget::Scene { scene: 1 },
                    LaunchQuantize::Bar,
                    QuantizedLaunchOwner::Transport,
                    3,
                    2,
                    Some(launch),
                )
                .expect("schedule boundary launch");
            let queue = Box::new(ScheduledEventQueue::<256>::new());
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let manifests = state
                .published_sequencers()
                .into_iter()
                .filter_map(|seq| seq.graph)
                .collect::<Vec<_>>();
            reconcile_graph_runtimes(
                manifests,
                &base.graph_overrides,
                &[],
                &mut scheduler.graph_runtimes,
                &mut scheduler.graph_manifests,
                0.0,
            );
            scheduler.graph_overrides_applied = Some(base.graph_overrides.clone());
            let mut loaded = base.graph_overrides.clone();
            for graph in &mut scheduler.graph_runtimes {
                graph.reset_transport(0.0);
            }
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut scratch_runtime =
                Some(lisp_host::scratch_runtime_with_fallbacks(Arc::clone(&state), 0, 0));
            let block = 1_000_u64;
            let mut scheduled_until = 0_u64;
            let mut rendered = 0_u64;
            let mut mirrored = false;
            let mut fires = Vec::new();
            while rendered < 8 * beat {
                state.quantized_launches().process_scheduler(
                    &mut scheduler.quantized_launches,
                    rendered as f64 / beat as f64,
                    scheduler.clock.total_beats,
                    true,
                    false,
                );
                // The control thread mirrors a few blocks after the boundary
                // sounds; the worker then reconciles graphs to the live scene.
                if !mirrored && rendered >= 4 * beat + 3 * block {
                    for due in state.quantized_launches().drain_valid_due() {
                        state
                            .launch_scene_mirror(
                                1,
                                2,
                                &[-1, -1],
                                &[48_000, 48_000],
                                &[String::from("a"), String::from("b")],
                                &[crate::sequencer::InstrumentType::Sampler, crate::sequencer::InstrumentType::Sampler],
                            )
                            .expect("mirror scene 1");
                        state.quantized_launches().acknowledge_mirror(due.token).expect("ack");
                    }
                    base = state.latest_scheduler_snapshot();
                    if base.graph_overrides != loaded {
                        reconcile_graph_runtimes(
                            scheduler.graph_manifests.clone(),
                            &base.graph_overrides,
                            &[],
                            &mut scheduler.graph_runtimes,
                            &mut scheduler.graph_manifests,
                            scheduler.clock.total_beats,
                        );
                        loaded = base.graph_overrides.clone();
                        scheduler.graph_overrides_applied = Some(loaded.clone());
                    }
                    mirrored = true;
                }
                let result = schedule_playing_lookahead(
                    &mut scheduler,
                    &state,
                    &base,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    base.transport.pattern_epoch,
                    rendered,
                    4_000,
                    48_000,
                    block as usize,
                    24_000.0,
                    scheduled_until,
                    false,
                    false,
                );
                scheduled_until = result.scheduled_until_sample;
                fires.extend(
                    observed_triggers(&queue)
                        .into_iter()
                        .filter(|event| event.kind == ScheduledTriggerKind::Network && event.track == 1)
                        .map(|event| (event.sample_time, event.transpose)),
                );
                rendered += block;
            }
            assert!(mirrored);
            fires.sort_by_key(|(sample, _)| *sample);
            let after_launch = fires
                .iter()
                .filter(|(sample, _)| (4 * beat..8 * beat).contains(sample))
                .map(|(sample, transpose)| (sample - 4 * beat, *transpose))
                .collect::<Vec<_>>();
            assert_eq!(after_launch, fresh);
        });
    }

    /// The control thread publishes a boundary launch's mirror before it
    /// acks, but the worker loads its snapshot before draining the ack, so a
    /// pass can see the install released while its base is still the old
    /// scene. The graph must hold the launch's overrides through that pass,
    /// not swing back to the old scene's and forward again.
    #[test]
    fn graph_holds_a_mirrored_launchs_overrides_until_the_live_scene_catches_up() {
        use crate::quantized_launch::{LaunchQuantize, PatternLaunchTarget, QuantizedLaunchOwner};

        run_with_scheduler_stack(|| {
            let state = song_graph_scene_fixture();
            state.transport.playing.store(true, Ordering::Relaxed);
            let base = state.publish_scheduler_snapshot();
            let launch = state
                .preflight_pattern_launch_snapshot(&PatternLaunchTarget::Scene { scene: 1 })
                .expect("scene 1 preflights");
            let launched = launch.graph_overrides.clone();
            assert_ne!(launched, base.graph_overrides);
            state
                .quantized_launches()
                .schedule(
                    PatternLaunchTarget::Scene { scene: 1 },
                    LaunchQuantize::Bar,
                    QuantizedLaunchOwner::Transport,
                    3,
                    2,
                    Some(launch),
                )
                .expect("schedule boundary launch");

            let queue = Box::new(ScheduledEventQueue::<256>::new());
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            let manifests = state
                .published_sequencers()
                .into_iter()
                .filter_map(|seq| seq.graph)
                .collect::<Vec<_>>();
            reconcile_graph_runtimes(
                manifests,
                &base.graph_overrides,
                &[],
                &mut scheduler.graph_runtimes,
                &mut scheduler.graph_manifests,
                0.0,
            );
            scheduler.graph_overrides_applied = Some(base.graph_overrides.clone());
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut scratch_runtime = None;
            let mut pass = |scheduler: &mut SchedulerLookaheadState, rendered: u64, until: u64| {
                schedule_playing_lookahead(
                    scheduler,
                    &state,
                    &base,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    base.transport.pattern_epoch,
                    rendered,
                    24_000,
                    48_000,
                    6_000,
                    24_000.0,
                    until,
                    false,
                    false,
                )
                .scheduled_until_sample
            };

            // The bar boundary (sample 96_000) installs the launch.
            state.quantized_launches().process_scheduler(
                &mut scheduler.quantized_launches,
                0.0,
                scheduler.clock.total_beats,
                true,
                false,
            );
            let until = pass(&mut scheduler, 96_000, 0);
            assert_eq!(scheduler.graph_overrides_applied.as_deref(), Some(&launched[..]));

            // Mirror acked while this pass still holds the scene-0 base.
            state.quantized_launches().process_scheduler(
                &mut scheduler.quantized_launches,
                4.0,
                scheduler.clock.total_beats,
                true,
                false,
            );
            let due = state.quantized_launches().drain_valid_due();
            assert_eq!(due.len(), 1);
            state.quantized_launches().acknowledge_mirror(due[0].token).expect("ack");
            state.quantized_launches().process_scheduler(
                &mut scheduler.quantized_launches,
                4.1,
                scheduler.clock.total_beats,
                true,
                false,
            );
            pass(&mut scheduler, 102_000, until);
            assert_eq!(scheduler.graph_overrides_applied.as_deref(), Some(&launched[..]));
        });
    }

    /// Run the production lookahead pass in song mode from sample 0 and
    /// return the observed triggers plus the scheduler-authoritative song
    /// notices. `samples_per_quarter` is 24_000 (48 kHz at the default
    /// 120 BPM), so one default 16th step is 6_000 samples.
    fn drive_song_lookahead(
        state: &Arc<SequencerState>,
        runtime: Arc<crate::sequencer::RuntimeSong>,
        block: usize,
        lookahead: u64,
    ) -> (
        Vec<ObservedTrigger>,
        Vec<crate::sequencer::SongPlaybackNotice>,
    ) {
        state.transport.playing.store(true, Ordering::Relaxed);
        let base = state.publish_scheduler_snapshot();
        let samples_per_quarter = 48_000.0 * 60.0 / base.transport.bpm as f64;
        // Heap-allocated: the inline event slots are too large for the
        // harness thread stack alongside the lookahead pass itself.
        let queue = Box::new(ScheduledEventQueue::<128>::new());
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        scheduler.song = Some(
            crate::sequencer::SongPlaybackRuntime::new(runtime, 0.0, samples_per_quarter)
                .expect("song playback runtime"),
        );
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = None;
        schedule_playing_lookahead(
            &mut scheduler,
            state,
            &base,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            base.transport.pattern_epoch,
            0,
            lookahead,
            48_000,
            block,
            samples_per_quarter,
            0,
            false,
            false,
        );
        (
            observed_triggers(&queue),
            state.drain_song_playback_notices(),
        )
    }

    fn song_row_applied(
        notices: &[crate::sequencer::SongPlaybackNotice],
    ) -> Vec<crate::sequencer::AudibleSongRowApplied> {
        notices
            .iter()
            .filter_map(|notice| match notice {
                crate::sequencer::SongPlaybackNotice::RowApplied(applied) => Some(*applied),
                _ => None,
            })
            .collect()
    }

    /// Row ordinal governing `sample` per the scheduler's own application
    /// records (the latest record at or before the sample).
    fn song_row_at_sample(
        applied: &[crate::sequencer::AudibleSongRowApplied],
        sample: u64,
    ) -> usize {
        applied
            .iter()
            .filter(|record| record.effective_sample <= sample)
            .next_back()
            .expect("a row must govern every scheduled sample")
            .row_ordinal
    }

    fn start_runtime_at_beat(
        song: Arc<crate::sequencer::RuntimeSong>,
        beat: f64,
        mailbox: &crate::sequencer::SongPlaybackMailbox,
    ) -> crate::sequencer::SongPlaybackRuntime {
        let samples_per_quarter = 24_000.0;
        let mut runtime =
            crate::sequencer::SongPlaybackRuntime::new(song, 0.0, samples_per_quarter)
                .expect("song playback runtime");
        let plan = runtime.next_chunk(
            (beat * samples_per_quarter) as u64,
            beat,
            samples_per_quarter as usize,
            mailbox,
        );
        assert!(matches!(
            plan,
            crate::sequencer::SongChunkPlan::Schedule { .. }
        ));
        mailbox.drain_notices();
        runtime
    }

    /// User repro (unified-transport rev 3): a lane silent for a gap row
    /// re-enters on the next row with a note on step 1 — that boundary
    /// trigger must fire, on the first pass, at the boundary sample.
    #[test]
    fn row_boundary_step_zero_trigger_fires_when_a_lane_re_enters() {
        std::thread::Builder::new()
            .name("row-boundary-harness".to_string())
            .stack_size(super::SCHEDULER_THREAD_STACK_SIZE)
            .spawn(row_boundary_step_zero_trigger_body)
            .expect("harness thread")
            .join()
            .expect("harness thread joins");
    }

    fn row_boundary_step_zero_trigger_body() {
        let (state, _) = song_mode_fixture();
        // Row 0 [0, 4): track 0 explicitly empty (the gap), track 1 plays.
        // Row 1 [4, 8): scene 1 — every step active on both tracks.
        let mut gap_row = song_mode_row(10, 0.0, 0, Vec::new());
        gap_row.overrides = vec![crate::sequencer::ProjectSongTrackOverride::new(0, None)];
        song_mode_commit(
            &state,
            vec![gap_row, song_mode_row(11, 4.0, 1, Vec::new())],
            8.0,
            false,
        );
        let runtime = state.preflight_runtime_song().expect("preflight");
        // 8 beats at 24_000 samples/quarter = 192_000 samples; one default
        // 16th step is 6_000 samples. Row 1 starts at sample 96_000.
        let (triggers, _notices) = drive_song_lookahead(&state, runtime, 128, 192_000);
        let track0: Vec<_> = triggers
            .iter()
            .filter(|trigger| trigger.track == 0)
            .collect();
        assert!(
            !track0.is_empty(),
            "track 0 must sound once its row re-enters"
        );
        let first = track0[0];
        // The boundary split floors fractional samples, so the boundary
        // chunk can start one sample early — the trigger may land at
        // boundary-1. Anything later than a couple hundred samples is a
        // missed downbeat.
        assert!(
            first.sample_time + 2 >= 96_000 && first.sample_time < 96_000 + 256,
            "the re-entry row's STEP 1 must fire at the boundary (sample \
             96000), got sample {}",
            first.sample_time
        );
        // Every step of the 16-step row must fire across [4, 8): 16 steps.
        assert_eq!(
            track0.len(),
            16,
            "all 16 steps of the re-entry row must sound on the first pass"
        );
    }

    /// The fractional variant — captured arrangements stamp UNQUANTIZED row
    /// boundaries. A gap running a hair past an exact cycle multiple wraps
    /// the silenced lane's clock into step 0 just before the boundary
    /// (trigger suppressed, dedup memory updated), and without the
    /// source-change step-memory reset the re-entry row's step-0 downbeat
    /// is swallowed — the user's "drums skip the first kick" bug.
    #[test]
    fn fractional_row_boundary_does_not_swallow_the_downbeat() {
        std::thread::Builder::new()
            .name("fractional-row-boundary-harness".to_string())
            .stack_size(super::SCHEDULER_THREAD_STACK_SIZE)
            .spawn(fractional_row_boundary_body)
            .expect("harness thread")
            .join()
            .expect("harness thread joins");
    }

    fn fractional_row_boundary_body() {
        let (state, _) = song_mode_fixture();
        // The gap row spans [0, 4.003): one full 4-beat cycle plus a hair,
        // so the silenced lane derives step 0 again just before the
        // boundary. Row 1 re-enters at the fractional beat 4.003.
        let mut gap_row = song_mode_row(10, 0.0, 0, Vec::new());
        gap_row.overrides = vec![crate::sequencer::ProjectSongTrackOverride::new(0, None)];
        song_mode_commit(
            &state,
            vec![gap_row, song_mode_row(11, 4.003, 1, Vec::new())],
            8.0,
            false,
        );
        let runtime = state.preflight_runtime_song().expect("preflight");
        let boundary_sample = (4.003 * 24_000.0) as u64;
        let (triggers, _notices) = drive_song_lookahead(&state, runtime, 128, 192_000);
        let track0: Vec<_> = triggers
            .iter()
            .filter(|trigger| trigger.track == 0)
            .collect();
        assert!(!track0.is_empty(), "track 0 must sound after the boundary");
        let first = track0[0];
        assert!(
            first.sample_time + 2 >= boundary_sample
                && first.sample_time < boundary_sample + 256,
            "the fractional re-entry's step-0 downbeat must fire at the \
             boundary (sample {boundary_sample}), got sample {}",
            first.sample_time
        );
    }

    #[test]
    fn song_rebuild_remaps_from_clock_beat_and_preserves_the_sounding_anchor() {
        let (state, _) = song_mode_fixture();
        song_mode_commit(
            &state,
            vec![
                song_mode_row(10, 0.0, 0, Vec::new()),
                song_mode_row(11, 4.0, 1, Vec::new()),
                song_mode_row(12, 8.0, 2, Vec::new()),
            ],
            12.0,
            false,
        );
        let original = state.preflight_runtime_song().expect("preflight original");
        let mut runtime = start_runtime_at_beat(
            Arc::clone(&original),
            5.0,
            state.song_playback(),
        );
        assert_eq!(runtime.current_row(), 1);
        assert!((runtime.row_clock_anchor(1).0 - 4.0).abs() < 1e-9);

        // Move the governing row's start without changing what it resolves.
        // A row-index-based rebuild would either retain ordinal 1 by accident
        // or move its phase anchor to beat 2.
        song_mode_commit(
            &state,
            vec![
                song_mode_row(20, 0.0, 0, Vec::new()),
                song_mode_row(21, 2.0, 1, Vec::new()),
                song_mode_row(22, 7.0, 2, Vec::new()),
            ],
            12.0,
            false,
        );
        let rebuilt = state.preflight_runtime_song().expect("preflight rebuild");
        runtime.rebuild_song(Arc::clone(&rebuilt), 5.0);

        assert!(
            Arc::ptr_eq(runtime.song(), &rebuilt),
            "identical sounding source/offset identity swaps immediately"
        );
        assert_eq!(
            runtime.current_row(),
            rebuilt.row_index_at_beat(5.0).unwrap(),
            "the cursor is selected from the runtime clock beat"
        );
        assert!(
            (runtime.row_clock_anchor(runtime.current_row()).0 - 4.0).abs() < 1e-9,
            "an immediate remap must not move the sounding phase anchor"
        );
        assert!(
            state.song_playback().drain_notices().is_empty(),
            "an immediate identity-compatible remap never re-enters the row"
        );
    }

    #[test]
    fn song_rebuild_with_a_changed_current_row_waits_for_the_next_boundary() {
        let (state, _) = song_mode_fixture();
        song_mode_commit(
            &state,
            vec![
                song_mode_row(10, 0.0, 0, Vec::new()),
                song_mode_row(11, 4.0, 1, Vec::new()),
                song_mode_row(12, 8.0, 2, Vec::new()),
            ],
            12.0,
            false,
        );
        let original = state.preflight_runtime_song().expect("preflight original");
        let mut runtime = start_runtime_at_beat(
            Arc::clone(&original),
            5.0,
            state.song_playback(),
        );

        song_mode_commit(
            &state,
            vec![
                song_mode_row(20, 0.0, 0, Vec::new()),
                song_mode_row(21, 3.0, 2, Vec::new()),
                song_mode_row(22, 10.0, 1, Vec::new()),
            ],
            12.0,
            false,
        );
        let rebuilt = state.preflight_runtime_song().expect("preflight rebuild");
        runtime.rebuild_song(Arc::clone(&rebuilt), 5.0);
        assert!(
            Arc::ptr_eq(runtime.song(), &original),
            "changed sounding identity stays on the old immutable song"
        );

        let before_boundary = runtime.next_chunk(
            7 * 24_000,
            7.0,
            24_000,
            state.song_playback(),
        );
        assert!(matches!(
            before_boundary,
            crate::sequencer::SongChunkPlan::Schedule { row: 1, .. }
        ));
        assert!(Arc::ptr_eq(runtime.song(), &original));
        assert!(
            state.song_playback().drain_notices().is_empty(),
            "the rebuilt row must not apply before the old row boundary"
        );

        let at_boundary = runtime.next_chunk(
            8 * 24_000,
            8.0,
            24_000,
            state.song_playback(),
        );
        assert!(matches!(
            at_boundary,
            crate::sequencer::SongChunkPlan::Schedule {
                row_changed: true,
                ..
            }
        ));
        assert!(Arc::ptr_eq(runtime.song(), &rebuilt));
        assert_eq!(runtime.current_row(), rebuilt.row_index_at_beat(8.0).unwrap());
        let applied = song_row_applied(&state.song_playback().drain_notices());
        assert_eq!(applied.len(), 1, "{applied:?}");
        assert!((applied[0].effective_beat - 8.0).abs() < 1e-9);
        assert!(!applied[0].wrapped);
    }

    #[test]
    fn song_rebuild_past_the_new_end_uses_the_existing_end_and_loop_rules() {
        let (state, _) = song_mode_fixture();
        song_mode_commit(
            &state,
            vec![
                song_mode_row(10, 0.0, 0, Vec::new()),
                song_mode_row(11, 4.0, 1, Vec::new()),
            ],
            12.0,
            false,
        );
        let original = state.preflight_runtime_song().expect("preflight original");

        let exercise = |loop_enabled: bool| {
            let mut runtime = start_runtime_at_beat(
                Arc::clone(&original),
                5.0,
                state.song_playback(),
            );
            song_mode_commit(
                &state,
                vec![
                    song_mode_row(20, 0.0, 0, Vec::new()),
                    song_mode_row(21, 2.0, 2, Vec::new()),
                ],
                4.0,
                loop_enabled,
            );
            let rebuilt = state.preflight_runtime_song().expect("preflight rebuild");
            runtime.rebuild_song(rebuilt, 5.0);
            let plan = runtime.next_chunk(
                5 * 24_000,
                5.0,
                24_000,
                state.song_playback(),
            );
            let notices = state.song_playback().drain_notices();
            (plan, notices)
        };

        let (ended, notices) = exercise(false);
        assert!(matches!(ended, crate::sequencer::SongChunkPlan::Ended));
        assert!(
            notices.iter().any(|notice| matches!(
                notice,
                crate::sequencer::SongPlaybackNotice::Ended { end_beat, .. }
                    if (*end_beat - 4.0).abs() < 1e-9
            )),
            "{notices:?}"
        );

        // A loop end that lands behind the playhead never wraps it (the
        // loop brace rule: wraps happen only when the playhead reaches the
        // end), so the shrunk song ends here too.
        let (looped, notices) = exercise(true);
        assert!(matches!(looped, crate::sequencer::SongChunkPlan::Ended), "{notices:?}");
        assert!(
            !notices.iter().any(|notice| matches!(
                notice,
                crate::sequencer::SongPlaybackNotice::RowApplied(applied) if applied.wrapped
            )),
            "{notices:?}"
        );
    }

    /// Push regions are stored in song beats, and the scheduler folds them
    /// in at `song_beat_at(clock)`: the clock reads zero at a mid-song Play
    /// and again after every loop wrap, so a push at beat 3 must still be
    /// found at beat 3 then (eseq-vum0).
    #[test]
    fn song_beat_at_maps_the_clock_through_a_mid_song_start_and_a_wrap() {
        let (state, _) = song_mode_fixture();
        state.set_committed_song(Some(crate::sequencer::ProjectSong {
            rows: vec![song_mode_row(0, 0.0, 0, Vec::new())],
            end_beat: 12.0,
            loop_enabled: true,
            loop_range: Some((2.0, 6.0)),
            next_row_id: 1,
        }));
        let song = state.preflight_runtime_song().expect("preflight");
        let spq = 24_000.0;
        let mailbox = state.song_playback();
        let mut runtime =
            crate::sequencer::SongPlaybackRuntime::new(Arc::clone(&song), 3.0, spq).expect("runtime");
        assert_eq!(runtime.song_beat_at(0.0), 3.0, "Play at beat 3: clock zero is song beat 3");
        assert_eq!(runtime.song_beat_at(1.5), 4.5);

        let (mut at, mut clock, mut wrapped_once) = (0u64, 0.0, false);
        for _ in 0..8 {
            match runtime.next_chunk(at, clock, 24_000, mailbox) {
                crate::sequencer::SongChunkPlan::Schedule { frames, wrapped, .. } => {
                    if wrapped {
                        clock = 0.0;
                        wrapped_once = true;
                        assert_eq!(runtime.song_beat_at(clock), 2.0, "the wrap lands on the loop start");
                    }
                    at += frames as u64;
                    clock += frames as f64 / spq;
                }
                crate::sequencer::SongChunkPlan::Ended => panic!("a looping song never ends"),
            }
        }
        assert!(wrapped_once, "the run crossed the loop end");
        assert!((runtime.song_beat_at(clock) - (2.0 + clock)).abs() < 1e-9);
    }

    #[test]
    fn song_loop_wraps_inside_the_loop_brace() {
        let (state, _) = song_mode_fixture();
        state.set_committed_song(Some(crate::sequencer::ProjectSong {
            rows: vec![
                song_mode_row(0, 0.0, 0, Vec::new()),
                song_mode_row(1, 4.0, 1, Vec::new()),
            ],
            end_beat: 12.0,
            loop_enabled: true,
            loop_range: Some((2.0, 6.0)),
            next_row_id: 2,
        }));
        let song = state.preflight_runtime_song().expect("preflight");
        let spq = 24_000.0;
        let mailbox = state.song_playback();

        let mut runtime =
            crate::sequencer::SongPlaybackRuntime::new(Arc::clone(&song), 0.0, spq).expect("runtime");
        // Chunks stop at the row boundary (4) and then at the loop end (6).
        let mut at = 0u64;
        let mut clock = 0.0;
        let mut wraps = Vec::new();
        for _ in 0..6 {
            match runtime.next_chunk(at, clock, 48_000, mailbox) {
                crate::sequencer::SongChunkPlan::Schedule { frames, wrapped, .. } => {
                    if wrapped {
                        wraps.push(at);
                        clock = 0.0;
                    }
                    at += frames as u64;
                    clock += frames as f64 / spq;
                }
                crate::sequencer::SongChunkPlan::Ended => panic!("a looping song never ends"),
            }
        }
        assert_eq!(wraps.first(), Some(&(6 * 24_000)), "the first wrap is at the loop end");
        let applied: Vec<(f64, bool)> = mailbox
            .drain_notices()
            .into_iter()
            .filter_map(|notice| match notice {
                crate::sequencer::SongPlaybackNotice::RowApplied(a) => Some((a.effective_beat, a.wrapped)),
                _ => None,
            })
            .collect();
        assert_eq!(&applied[..3], &[(0.0, false), (4.0, false), (2.0, true)], "{applied:?}");
        let position = mailbox.shared().position_beats(6 * 24_000 + 12_000).expect("active");
        assert!((position - 2.5).abs() < 1e-6, "half a beat past the wrap: {position}");

        // Started past the loop end: no wrap, the song plays on.
        let mut runtime =
            crate::sequencer::SongPlaybackRuntime::new(Arc::clone(&song), 8.0, spq).expect("runtime");
        runtime.set_open_ended(true);
        for step in 0..4 {
            match runtime.next_chunk(step * 24_000, step as f64, 24_000, mailbox) {
                crate::sequencer::SongChunkPlan::Schedule { wrapped, .. } => assert!(!wrapped),
                crate::sequencer::SongChunkPlan::Ended => panic!("open-ended"),
            }
        }
    }

    /// Editing the brace mid-pass takes effect at once and in time: the
    /// shared position (UI playhead, audio tracks) switches to the new loop
    /// on the next chunk, the wrap lands exactly on the new end, and an end
    /// moved behind the playhead lets it play straight on.
    #[test]
    fn a_loop_brace_edit_mid_pass_wraps_at_the_new_end_at_once() {
        let (state, _) = song_mode_fixture();
        let commit = |range: (f64, f64)| {
            state.set_committed_song(Some(crate::sequencer::ProjectSong {
                rows: vec![song_mode_row(0, 0.0, 0, Vec::new())],
                end_beat: 32.0,
                loop_enabled: true,
                loop_range: Some(range),
                next_row_id: 1,
            }));
            state.preflight_runtime_song().expect("preflight")
        };
        let spq = 24_000.0;
        let mailbox = state.song_playback();
        let mut runtime =
            crate::sequencer::SongPlaybackRuntime::new(commit((0.0, 16.0)), 0.0, spq).expect("runtime");
        // Play to beat 2, then shorten the brace to end at beat 4.
        for beat in 0..2u64 {
            runtime.next_chunk(beat * 24_000, beat as f64, 24_000, mailbox);
        }
        runtime.rebuild_song(commit((1.0, 4.0)), 2.0);
        let plan = runtime.next_chunk(2 * 24_000, 2.0, 96_000, mailbox);
        assert!(
            matches!(plan, crate::sequencer::SongChunkPlan::Schedule { frames: 48_000, .. }),
            "the chunk stops at the new loop end: {plan:?}"
        );
        let shared = mailbox.shared();
        let after_end = shared.position_beats(4 * 24_000 + 6_000).expect("active");
        assert!((after_end - 1.25).abs() < 1e-6, "the playhead wraps at the new end: {after_end}");
        let plan = runtime.next_chunk(4 * 24_000, 4.0, 24_000, mailbox);
        assert!(matches!(plan, crate::sequencer::SongChunkPlan::Schedule { wrapped: true, .. }));

        // Back in the loop (song beat 2 after the wrap to 1): move the brace
        // behind the head, which is at beat 3 by the next chunk.
        runtime.next_chunk(5 * 24_000, 1.0, 24_000, mailbox);
        runtime.rebuild_song(commit((0.0, 2.0)), 2.0);
        for step in 0..4u64 {
            let plan = runtime.next_chunk((6 + step) * 24_000, 2.0 + step as f64, 24_000, mailbox);
            assert!(
                matches!(plan, crate::sequencer::SongChunkPlan::Schedule { wrapped: false, .. }),
                "a brace behind the head never wraps it: {plan:?}"
            );
        }
        let on = shared.position_beats(9 * 24_000).expect("active");
        assert!(on > 4.0, "plays straight on: {on}");
    }

    #[test]
    fn song_row_boundary_inside_block_splits_scheduling() {
        run_with_scheduler_stack(|| {
            let (state, _) = song_mode_fixture();
            song_mode_commit(
                &state,
                vec![
                    song_mode_row(0, 0.0, 0, Vec::new()),
                    song_mode_row(1, 1.5, 1, Vec::new()),
                ],
                4.0,
                false,
            );
            let runtime = state.preflight_runtime_song().expect("preflight");
            let (events, notices) = drive_song_lookahead(&state, runtime, 16_000, 96_000);
            let applied = song_row_applied(&notices);
            assert_eq!(applied[0].row_ordinal, 0);
            assert_eq!(applied[0].effective_sample, 0);
            let row1 = applied
                .iter()
                .find(|record| record.row_ordinal == 1)
                .expect("row 1 applied");
            // Beat 1.5 at 24_000 samples per quarter: exactly where the
            // scheduler clock crosses beat 1.5, inside the [32_000, 48_000)
            // processing block — not at either block edge.
            assert!(
                (35_999..=36_000).contains(&row1.effective_sample),
                "{row1:?}"
            );
            assert!((row1.effective_beat - 1.5).abs() < 1e-9);
            assert!(!row1.wrapped);
            let boundary = row1.effective_sample;
            let track0: Vec<_> = events.iter().filter(|event| event.track == 0).collect();
            assert!(
                track0.iter().any(|event| event.sample_time < boundary),
                "expected pre-boundary steps: {track0:#?}"
            );
            assert!(
                track0.iter().any(|event| event.sample_time == boundary),
                "expected the coincident step exactly at the boundary: {track0:#?}"
            );
            for event in &track0 {
                let expected = if event.sample_time < boundary { 1.0 } else { 2.0 };
                assert_eq!(
                    event.transpose, expected,
                    "split at {boundary}: {event:?}"
                );
            }
        });
    }

    /// Repro for the arrtest3 "drone lane drops a loop at row boundaries"
    /// report: track 1 is an 8-step pattern with ONLY step 0 active (a
    /// half-bar clip whose trigger lands exactly on every even beat), pinned
    /// to the same pool pattern across rows whose start beats — including
    /// the exact fractional splice boundaries from the project file — often
    /// coincide with its step-0 crossing. Every 2-beat loop must schedule
    /// exactly one trigger, regardless of scheduler block size and of how
    /// the lookahead pass is paced.
    #[test]
    fn song_boundary_coincident_drone_trigger_never_drops() {
        {
            let state = Arc::new(SequencerState::new(
                2,
                vec![default_empty_effect_chain(), default_empty_effect_chain()],
            ));
            let drone_id = state.with_scenes_mut(|scenes| {
                let snapshots = vec![
                    crate::sequencer::PatternSnapshot::new_default(2, &[]),
                    crate::sequencer::PatternSnapshot::new_default(2, &[]),
                    crate::sequencer::PatternSnapshot::new_default(2, &[]),
                ];
                *scenes = crate::sequencer::ProjectScenes::from_pattern_snapshots(&snapshots, 0);
                for scene in 0..3 {
                    let id = scenes.scenes[scene].cells[0].expect("scene cell");
                    assert!(scenes.track_pools[0].edit(id, |data| {
                        song_mode_configure_pattern(data, (scene + 1) as f32);
                    }));
                    let id = scenes.scenes[scene].cells[1].expect("scene cell");
                    assert!(scenes.track_pools[1].edit(id, |data| {
                        data.track_params.num_steps = 8;
                        data.track_bits = [1, 0, 0, 0];
                        data.step_data[0][StepParam::Transpose.index()] = 7.0;
                        data.step_data[0][StepParam::Duration.index()] = 8.0;
                    }));
                }
                scenes.scenes[0].cells[1].expect("drone cell")
            });
            let drone = |offset_steps: f64| crate::sequencer::ProjectSongTrackOverride {
                track: 1,
                pattern_id: Some(drone_id.0),
                take_id: None,
                offset_steps,
            };
            // Row starts and drone offsets lifted verbatim from
            // tests/fixtures/projects/arrtest3.json (track 6), through beat 28.
            let rows = vec![
                song_mode_row(437, 0.0, 0, Vec::new()),
                {
                    let mut row = song_mode_row(481, 8.0, 0, Vec::new());
                    row.overrides = vec![drone(0.0)];
                    row
                },
                {
                    let mut row = song_mode_row(459, 9.994709105451298, 0, Vec::new());
                    row.overrides = vec![drone(7.978836421805191)];
                    row
                },
                {
                    let mut row = song_mode_row(476, 12.0, 0, Vec::new());
                    row.overrides = vec![drone(0.0)];
                    row
                },
                {
                    let mut row = song_mode_row(439, 13.055999999917828, 1, Vec::new());
                    row.overrides = vec![drone(4.223999999671314)];
                    row
                },
                {
                    let mut row = song_mode_row(475, 14.0, 1, Vec::new());
                    row.overrides = vec![drone(0.0)];
                    row
                },
                {
                    let mut row = song_mode_row(440, 14.266308332895033, 0, Vec::new());
                    row.overrides = vec![drone(1.0652333315801314)];
                    row
                },
                {
                    let mut row = song_mode_row(441, 14.393673416895028, 1, Vec::new());
                    row.overrides = vec![drone(1.5746936675801138)];
                    row
                },
                {
                    let mut row = song_mode_row(480, 16.0, 1, Vec::new());
                    row.overrides = vec![drone(0.0)];
                    row
                },
                {
                    let mut row = song_mode_row(442, 20.474304416895237, 1, Vec::new());
                    row.overrides = vec![drone(1.8972176675809465)];
                    row
                },
                {
                    let mut row = song_mode_row(478, 26.0, 1, Vec::new());
                    row.overrides = vec![drone(0.0)];
                    row
                },
            ];
            song_mode_commit(&state, rows, 28.0, false);
            let runtime = state.preflight_runtime_song().expect("preflight");
            state.transport.playing.store(true, Ordering::Relaxed);
            let base = state.publish_scheduler_snapshot();
            let samples_per_quarter = 48_000.0 * 60.0 / base.transport.bpm as f64;
            let end_sample = (28.0 * samples_per_quarter) as u64;

            for &block in &[128usize, 256, 480, 512, 1000, 16_000] {
                let state = Arc::clone(&state);
                let runtime = Arc::clone(&runtime);
                let base = Arc::clone(&base);
                let triggers: Vec<ObservedTrigger> = run_with_scheduler_stack(move || {
                    let queue = Box::new(ScheduledEventQueue::<128>::new());
                    let mut scheduler = SchedulerLookaheadState::new(48_000);
                    scheduler.song = Some(
                        crate::sequencer::SongPlaybackRuntime::new(
                            runtime,
                            0.0,
                            samples_per_quarter,
                        )
                        .expect("song playback runtime"),
                    );
                    let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                        std::array::from_fn(|_| LiveMidiFxTrackState::default());
                    let mut scratch_runtime = None;
                    // Incremental pacing like production: `rendered` creeps
                    // forward and every pass extends the horizon by at most
                    // the 4-block lookahead window.
                    let mut scheduled_until = 0_u64;
                    let mut rendered = 0_u64;
                    let mut triggers: Vec<ObservedTrigger> = Vec::new();
                    while rendered < end_sample + 48_000 {
                        let result = schedule_playing_lookahead(
                            &mut scheduler,
                            &state,
                            &base,
                            &queue,
                            &mut scratch_runtime,
                            &live_midi_fx_tracks,
                            base.transport.pattern_epoch,
                            rendered,
                            (block * 4) as u64,
                            48_000,
                            block,
                            samples_per_quarter,
                            scheduled_until,
                            false,
                            false,
                        );
                        scheduled_until = result.scheduled_until_sample;
                        triggers.extend(observed_triggers(queue.as_ref()));
                        rendered += block as u64;
                    }
                    let _ = state.drain_song_playback_notices();
                    triggers
                });
                let drone_hits: Vec<u64> = triggers
                    .iter()
                    .filter(|event| event.track == 1)
                    .map(|event| event.sample_time)
                    .collect();
                // One trigger per 2-beat loop: beats 0, 2, 4, ... 26.
                let expected: Vec<u64> = (0..14)
                    .map(|loop_idx| (loop_idx as f64 * 2.0 * samples_per_quarter) as u64)
                    .collect();
                assert_eq!(
                    drone_hits.len(),
                    expected.len(),
                    "block={block}: expected one drone trigger per loop, got {drone_hits:?}"
                );
                for (hit, want) in drone_hits.iter().zip(&expected) {
                    let delta = hit.abs_diff(*want);
                    assert!(
                        delta <= 2,
                        "block={block}: drone trigger at {hit} expected near {want} ({drone_hits:?})"
                    );
                }
            }
        }
    }

    /// Install a two-chunk take (256 + 40 = 296 steps, transposes 5/6) on
    /// track 0 and return its id. Chunks are MAX_STEPS-long 16th-timebase
    /// patterns, so one chunk spans 64 beats.
    #[test]
    fn song_sample_boundaries_and_events_are_independent_of_chunk_size() {
        run_with_scheduler_stack(|| {
            let (state, _) = song_mode_fixture();
            state.transport.bpm.store(137, Ordering::Relaxed);
            let row_beats = [0.0, 0.50037, 1.00314];
            let end_beat = 2.00271;
            song_mode_commit(&state, row_beats.iter().enumerate().map(|(row, beat)| {
                song_mode_row(row as u64, *beat, row, Vec::new())
            }).collect(), end_beat, false);
            let song = state.preflight_runtime_song().unwrap();
            let samples_per_quarter = 48_000.0 * 60.0 / 137.0;
            let expected_rows: Vec<_> = row_beats.iter().map(|beat| {
                (beat * samples_per_quarter).ceil() as u64
            }).collect();
            let end_sample = (end_beat * samples_per_quarter).ceil() as u64;
            let mut reference = None;
            for block in [1, 127, 512, 16_000] {
                let (events, notices) = drive_song_lookahead(&state, Arc::clone(&song), block, end_sample + 1);
                let row_samples: Vec<_> = song_row_applied(&notices).iter()
                    .map(|row| row.effective_sample).collect();
                assert_eq!(row_samples, expected_rows, "block={block}");
                assert!(notices.iter().any(|notice| matches!(notice,
                    crate::sequencer::SongPlaybackNotice::Ended { end_sample: actual, .. }
                    if *actual == end_sample)), "block={block}");
                let trace: Vec<_> = events.iter().map(|event| {
                    assert!(event.sample_time < end_sample);
                    (event.sample_time, event.track, event.transpose.to_bits())
                }).collect();
                if let Some(reference) = reference.as_ref() {
                    assert_eq!(&trace, reference, "block={block}");
                } else { reference = Some(trace); }
            }
        });
    }

    fn song_mode_install_take(state: &SequencerState) -> crate::sequencer::TakeId {
        state.with_scenes_mut(|scenes| {
            let mut chunk = scenes.track_pools[0]
                .get(crate::sequencer::PatternId(1))
                .expect("source pattern")
                .clone();
            chunk.track_params.num_steps = crate::sequencer::MAX_STEPS;
            for step in 0..crate::sequencer::MAX_STEPS {
                chunk.track_bits[step / 64] |= 1 << (step % 64);
                chunk.step_data[step][StepParam::Transpose.index()] = 5.0;
            }
            let mut chunk_b = chunk.clone();
            for step in 0..crate::sequencer::MAX_STEPS {
                chunk_b.step_data[step][StepParam::Transpose.index()] = 6.0;
            }
            let chunk_a = scenes.track_pools[0].insert(chunk);
            let sound = scenes.track_pools[0].refs(chunk_a).expect("chunk refs");
            // Chunks share the take's one Patch/Mix pair (§16.4) — keep the
            // fixture on-model so entity-sweep double-application bugs are
            // observable here.
            let chunk_b = scenes.track_pools[0].insert_with_refs(chunk_b, sound);
            scenes.take_pools[0].insert(None, vec![chunk_a, chunk_b], 296, sound)
        })
    }

    /// Note edit-through (docs/realtime-arrangement-feedback-spec.md 5.1):
    /// a step edit to the pattern the SOUNDING row resolves is audible inside
    /// that row. `replace_song_in_place` swaps the row `Arc`s and the
    /// Arrangement capture is OPEN-ENDED (docs/song-mode-spec.md 7.4): the
    /// song end is not a stopping point while recording. A take that grooves
    /// past the old song length used to be cut off there and committed —
    /// `Ended` reaches `handle_song_playback_ended`, which for capture calls
    /// the stop-COMMIT. Open-ended, the last row simply keeps playing and
    /// the stop-commit extends `end_beat` to the Stop beat. Plain song
    /// playback still ends exactly as before.
    #[test]
    fn open_ended_capture_plays_past_the_song_end_instead_of_ending() {
        run_with_scheduler_stack(|| {
            let (state, _) = song_mode_fixture();
            // Two rows, song ending at beat 8, NOT looping.
            song_mode_commit(
                &state,
                vec![
                    song_mode_row(0, 0.0, 0, Vec::new()),
                    song_mode_row(1, 4.0, 1, Vec::new()),
                ],
                8.0,
                false,
            );
            let runtime = state.preflight_runtime_song().expect("preflight");
            let samples_per_quarter = 24_000.0;
            let mailbox = state.song_playback();

            // Drive `next_chunk` from beat zero out past the song end. One
            // beat per call, so the end boundary is crossed on the ninth.
            let drive = |open_ended: bool| -> (Vec<bool>, usize) {
                let mut playback = crate::sequencer::SongPlaybackRuntime::new(
                    Arc::clone(&runtime),
                    0.0,
                    samples_per_quarter,
                )
                .expect("song playback runtime");
                playback.set_open_ended(open_ended);
                let mut ended = Vec::new();
                for beat in 0..12 {
                    let plan = playback.next_chunk(
                        (beat as f64 * samples_per_quarter) as u64,
                        beat as f64,
                        samples_per_quarter as usize,
                        mailbox,
                    );
                    ended.push(matches!(plan, crate::sequencer::SongChunkPlan::Ended));
                }
                let end_notices = mailbox
                    .drain_notices()
                    .iter()
                    .filter(|notice| {
                        matches!(notice, crate::sequencer::SongPlaybackNotice::Ended { .. })
                    })
                    .count();
                (ended, end_notices)
            };

            let (ended, end_notices) = drive(true);
            assert!(
                ended.iter().all(|ended| !ended),
                "open-ended capture must never stop at the song end: {ended:?}"
            );
            assert_eq!(
                end_notices, 0,
                "an Ended notice is what tears the capture down and commits it"
            );

            let (ended, end_notices) = drive(false);
            assert!(
                ended.iter().any(|ended| *ended),
                "plain song playback still ends at the song end"
            );
            assert_eq!(end_notices, 1);
        });
    }

    /// lookahead reads `row_snapshot(row)` per chunk, so steps ahead of the
    /// playhead change while the row itself is never re-entered — no
    /// retrigger, no clock disturbance — and the edit survives the loop wrap.
    #[test]
    fn song_step_edit_reaches_the_sounding_row_without_re_entering_it() {
        run_with_scheduler_stack(|| {
            let (state, _) = song_mode_fixture();
            // One 8-beat row looping on itself: the 4-beat scene-0 pattern
            // (transpose 1) tiles twice per pass.
            song_mode_commit(&state, vec![song_mode_row(0, 0.0, 0, Vec::new())], 8.0, true);
            let runtime = state.preflight_runtime_song().expect("preflight");
            state.transport.playing.store(true, Ordering::Relaxed);
            let base = state.publish_scheduler_snapshot();
            let samples_per_quarter = 48_000.0 * 60.0 / base.transport.bpm as f64;
            let loop_samples = (8.0 * samples_per_quarter) as u64;

            let queue = Box::new(ScheduledEventQueue::<128>::new());
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler.song = Some(
                crate::sequencer::SongPlaybackRuntime::new(runtime, 0.0, samples_per_quarter)
                    .expect("song playback runtime"),
            );
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut scratch_runtime = None;
            let block = 4_800_usize;
            let mut scheduled_until = 0_u64;
            let mut rendered = 0_u64;
            let mut triggers: Vec<ObservedTrigger> = Vec::new();
            let mut applied: Vec<crate::sequencer::AudibleSongRowApplied> = Vec::new();
            // The edit lands one beat in, while the row is sounding.
            let edit_at = samples_per_quarter as u64;
            let mut edited = false;
            let mut edit_horizon = 0_u64;

            while rendered < loop_samples * 2 {
                let result = schedule_playing_lookahead(
                    &mut scheduler,
                    &state,
                    &base,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    base.transport.pattern_epoch,
                    rendered,
                    (block * 4) as u64,
                    48_000,
                    block,
                    samples_per_quarter,
                    scheduled_until,
                    false,
                    false,
                );
                scheduled_until = result.scheduled_until_sample;
                triggers.extend(observed_triggers(queue.as_ref()));
                applied.extend(song_row_applied(&state.drain_song_playback_notices()));
                rendered += block as u64;

                if !edited && rendered >= edit_at {
                    // The performer edits the pool pattern the sounding row
                    // resolved, then the control thread re-preflights and
                    // hands the rows over — the production `Refresh` path.
                    state.with_scenes_mut(|scenes| {
                        let id = scenes.scenes[0].cells[0].expect("scene 0 cell");
                        assert!(scenes.track_pools[0].edit(id, |data| {
                            for step in 0..16 {
                                data.step_data[step][StepParam::Transpose.index()] = 7.0;
                            }
                        }));
                    });
                    let refreshed = state.preflight_runtime_song().expect("re-preflight");
                    assert!(
                        scheduler
                            .song
                            .as_mut()
                            .expect("song runtime")
                            .replace_song_in_place(refreshed),
                        "a note edit keeps row layout identical, so the swap must succeed"
                    );
                    edited = true;
                    // Everything already scheduled keeps the old content.
                    edit_horizon = scheduled_until;
                }
            }

            let track0: Vec<&ObservedTrigger> =
                triggers.iter().filter(|event| event.track == 0).collect();
            assert!(
                track0
                    .iter()
                    .filter(|event| event.sample_time < edit_horizon)
                    .all(|event| event.transpose == 1.0),
                "already-scheduled steps must not be rewritten: {track0:#?}"
            );
            let after: Vec<&&ObservedTrigger> = track0
                .iter()
                .filter(|event| event.sample_time >= edit_horizon)
                .collect();
            assert!(
                !after.is_empty() && after.iter().all(|event| event.transpose == 7.0),
                "steps ahead of the playhead in the SOUNDING row carry the edit: {track0:#?}"
            );
            assert!(
                after
                    .iter()
                    .any(|event| event.sample_time >= loop_samples),
                "the edit must survive the loop wrap: {track0:#?}"
            );

            // The row is never re-entered off a boundary: only the initial
            // application and the loop wraps apply it, all at beat zero.
            assert!(
                applied.iter().all(|record| record.row_ordinal == 0
                    && record.effective_beat.abs() < 1e-9),
                "no retrigger: rows apply only at their own start ({applied:?})"
            );
            let wraps = applied.iter().filter(|record| record.wrapped).count();
            assert_eq!(
                applied.len(),
                wraps + 1,
                "one initial application plus one per wrap ({applied:?})"
            );
        });
    }

    #[test]
    fn song_rebuild_ahead_changes_future_playback_without_reentering_the_sounding_row() {
        run_with_scheduler_stack(|| {
            let (state, _) = song_mode_fixture();
            song_mode_commit(
                &state,
                vec![
                    song_mode_row(10, 0.0, 0, Vec::new()),
                    song_mode_row(11, 8.0, 1, Vec::new()),
                ],
                12.0,
                false,
            );
            let original = state.preflight_runtime_song().expect("preflight original");
            state.transport.playing.store(true, Ordering::Relaxed);
            let base = state.publish_scheduler_snapshot();
            let samples_per_quarter = 48_000.0 * 60.0 / base.transport.bpm as f64;
            let queue = Box::new(ScheduledEventQueue::<128>::new());
            let mut scheduler = SchedulerLookaheadState::new(48_000);
            scheduler.song = Some(
                crate::sequencer::SongPlaybackRuntime::new(
                    original,
                    0.0,
                    samples_per_quarter,
                )
                .expect("song playback runtime"),
            );
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut scratch_runtime = None;
            let block = 4_800_usize;
            let mut scheduled_until = 0_u64;
            let mut rendered = 0_u64;
            let mut triggers = Vec::new();
            let mut applied = Vec::new();
            let edit_at = samples_per_quarter as u64;
            let end_sample = (12.0 * samples_per_quarter) as u64;
            let mut edited = false;

            while rendered < end_sample {
                let result = schedule_playing_lookahead(
                    &mut scheduler,
                    &state,
                    &base,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    base.transport.pattern_epoch,
                    rendered,
                    (block * 4) as u64,
                    48_000,
                    block,
                    samples_per_quarter,
                    scheduled_until,
                    false,
                    false,
                );
                scheduled_until = result.scheduled_until_sample;
                triggers.extend(observed_triggers(queue.as_ref()));
                applied.extend(song_row_applied(&state.drain_song_playback_notices()));
                rendered += block as u64;

                if !edited && rendered >= edit_at {
                    // The edit is seven beats ahead and outside the current
                    // lookahead horizon. Scene 2 replaces scene 1 there.
                    song_mode_commit(
                        &state,
                        vec![
                            song_mode_row(20, 0.0, 0, Vec::new()),
                            song_mode_row(21, 8.0, 2, Vec::new()),
                        ],
                        12.0,
                        false,
                    );
                    let rebuilt = state.preflight_runtime_song().expect("preflight rebuild");
                    let clock_beat = scheduler.clock.total_beats;
                    scheduler
                        .song
                        .as_mut()
                        .expect("song runtime")
                        .rebuild_song(rebuilt, clock_beat);
                    edited = true;
                }
            }

            let after_boundary: Vec<_> = triggers
                .iter()
                .filter(|event| {
                    event.track == 0
                        && event.sample_time >= (8.0 * samples_per_quarter) as u64
                })
                .collect();
            assert!(
                !after_boundary.is_empty()
                    && after_boundary
                        .iter()
                        .all(|event| event.transpose == 3.0),
                "the edit ahead must govern when reached: {after_boundary:#?}"
            );
            let sounding_row_entries: Vec<_> = applied
                .iter()
                .filter(|notice| notice.effective_beat < 8.0)
                .collect();
            assert_eq!(
                sounding_row_entries.len(),
                1,
                "the sounding row is entered once at Start, never by Rebuild: {applied:?}"
            );
            assert!(sounding_row_entries[0].effective_beat.abs() < 1e-9);
            assert!(
                applied
                    .iter()
                    .any(|notice| (notice.effective_beat - 8.0).abs() < 1e-9),
                "the rebuilt future row applies at its ordinary boundary: {applied:?}"
            );
        });
    }

    #[test]
    fn preflight_expands_take_rows_at_chunk_boundaries_and_take_end() {
        let (state, _) = song_mode_fixture();
        let take = song_mode_install_take(&state);
        let (chunk_a, chunk_b) = state.with_scenes_mut(|scenes| {
            let take = scenes.take_pools[0].get(take).expect("take");
            (take.chunks[0], take.chunks[1])
        });
        let mut row = song_mode_row(0, 0.0, 0, Vec::new());
        row.overrides = vec![crate::sequencer::ProjectSongTrackOverride::new_take(
            0,
            take.0,
            0.0,
        )];
        song_mode_commit(&state, vec![row], 100.0, false);
        let runtime = state.preflight_runtime_song().expect("preflight");

        // One project row expands to three runtime rows: chunk 0 at beat 0,
        // chunk 1 at beat 64 (256 steps of a 16th timebase), and the silent
        // tail at beat 74 (296 steps). All share the project row's id.
        assert_eq!(runtime.rows.len(), 3);
        assert!(runtime
            .rows
            .iter()
            .all(|row| row.id == crate::sequencer::SongRowId(0)));
        let starts: Vec<f64> = runtime.rows.iter().map(|row| row.start_beat).collect();
        assert!((starts[0] - 0.0).abs() < 1e-9, "{starts:?}");
        assert!((starts[1] - 64.0).abs() < 1e-9, "{starts:?}");
        assert!((starts[2] - 74.0).abs() < 1e-9, "{starts:?}");

        // Take lane: content is the governing chunk, identity is the TakeId,
        // chunk-local offsets restart at 0, and the tail is silent (no wrap).
        assert_eq!(runtime.rows[0].resolved_pattern_ids[0], Some(chunk_a));
        assert_eq!(runtime.rows[1].resolved_pattern_ids[0], Some(chunk_b));
        assert_eq!(runtime.rows[2].resolved_pattern_ids[0], None);
        assert_eq!(
            runtime.rows[0].resolved_sources[0],
            crate::sequencer::LaneSource::Take(take)
        );
        assert_eq!(
            runtime.rows[1].resolved_sources[0],
            crate::sequencer::LaneSource::Take(take)
        );
        assert_eq!(
            runtime.rows[2].resolved_sources[0],
            crate::sequencer::LaneSource::Empty
        );
        assert!((runtime.rows[0].lane_offsets[0] - 0.0).abs() < 1e-6);
        assert!((runtime.rows[1].lane_offsets[0] - 0.0).abs() < 1e-6);

        // The scene-resolved lane on track 1 stays phase-continuous across
        // the synthetic splits: 64 beats = 256 steps ≡ 0 (mod 16), 74 beats
        // = 296 steps ≡ 8 (mod 16).
        assert!((runtime.rows[1].lane_offsets[1] - 0.0).abs() < 1e-6);
        assert!((runtime.rows[2].lane_offsets[1] - 8.0).abs() < 1e-6);
        assert_eq!(
            runtime.rows[1].resolved_sources[1],
            crate::sequencer::LaneSource::Pattern(crate::sequencer::PatternId(1))
        );

        // Chunk boundaries are NOT a source change: no accumulator reset for
        // the take lane (or anyone else). The take end IS one for the lane.
        let mut resets = [false; MAX_TRACKS];
        crate::scheduler::mark_song_row_accum_resets(&runtime.rows[0], &runtime.rows[1], &mut resets);
        assert!(resets.iter().all(|reset| !reset), "{resets:?}");
        crate::scheduler::mark_song_row_accum_resets(&runtime.rows[1], &runtime.rows[2], &mut resets);
        assert!(resets[0], "take end silences the lane -> reset");
        assert!(!resets[1], "unrelated lane keeps its accumulator");
    }

    #[test]
    fn preflight_take_offset_resolves_mid_chunk_and_clips_short_spans() {
        let (state, _) = song_mode_fixture();
        let take = song_mode_install_take(&state);
        // Row 0 plays scenes; row 1 at beat 10 re-enters the take at step
        // 12.5; row 2 at beat 20 returns to the scene — the take span never
        // reaches a chunk boundary, so no synthetic split is inserted.
        let mut take_row = song_mode_row(1, 10.0, 0, Vec::new());
        take_row.overrides = vec![crate::sequencer::ProjectSongTrackOverride::new_take(
            0,
            take.0,
            12.5,
        )];
        song_mode_commit(
            &state,
            vec![
                song_mode_row(0, 0.0, 0, Vec::new()),
                take_row,
                song_mode_row(2, 20.0, 1, Vec::new()),
            ],
            32.0,
            false,
        );
        let runtime = state.preflight_runtime_song().expect("preflight");
        assert_eq!(runtime.rows.len(), 3, "no synthetic splits");
        assert_eq!(
            runtime.rows[1].resolved_sources[0],
            crate::sequencer::LaneSource::Take(take)
        );
        assert!((runtime.rows[1].lane_offsets[0] - 12.5).abs() < 1e-6);
    }

    #[test]
    fn manual_latch_schedules_track_from_live_snapshot_until_cleared() {
        run_with_scheduler_stack(|| {
            let (state, _) = song_mode_fixture();
            // Live session state: track 0 plays a distinct pattern
            // (transpose 9). Row content is scene 1 (transpose 2).
            state
                .apply_song_row(0, &[], 2, &[], &[], &[], &[], true)
                .expect("seed live state from scene 0");
            let live = state.with_scenes_mut(|scenes| {
                scenes.track_pools[0]
                    .get(crate::sequencer::PatternId(4))
                    .expect("override pool pattern")
                    .clone()
            });
            let mut live_snapshot = crate::sequencer::PatternSnapshot::new_default(2, &[]);
            live_snapshot.set_track_pattern_data(0, live);
            assert!(live_snapshot.restore_track(&state, 0));
            song_mode_commit(
                &state,
                vec![song_mode_row(0, 0.0, 1, Vec::new())],
                4.0,
                false,
            );
            let runtime = state.preflight_runtime_song().expect("preflight");

            // Latched: track 0 schedules from the LIVE snapshot (transpose
            // 9, free-running), track 1 from the song row (transpose 2).
            state.latch_song_manual_override([0]);
            let (events, _) =
                drive_song_lookahead(&state, Arc::clone(&runtime), 16_000, 48_000);
            assert!(!events.is_empty());
            for event in &events {
                let expected = if event.track == 0 { 9.0 } else { 2.0 };
                assert_eq!(
                    event.transpose, expected,
                    "latched track plays the live pattern: {event:?}"
                );
            }

            // Back to Song: the row's content resumes for track 0.
            state.clear_song_manual_latch();
            let (events, _) = drive_song_lookahead(&state, runtime, 16_000, 48_000);
            assert!(events.iter().any(|event| event.track == 0));
            for event in &events {
                assert_eq!(
                    event.transpose, 2.0,
                    "cleared latch restores song resolution: {event:?}"
                );
            }
        });
    }

    /// A latched (session-mode) track stays phase-locked to `song_beat` across
    /// a song loop wrap: looping `[4, 8)` (Bar 2), `[6, 8)` (1/2 bar), or
    /// `[7, 8)` (1/4 bar) on a 32-step (2-bar) pattern replays that exact slice
    /// instead of jumping back to beat 0 (step 0).
    #[test]
    fn latched_track_loop_wrap_replays_loop_slice_instead_of_beat_zero() {
        run_with_scheduler_stack(|| {
            for (loop_start, loop_end, expected_after_wrap) in [
                (4.0, 8.0, vec![4.0, 5.0, 6.0, 7.0]),
                (6.0, 8.0, vec![6.0, 7.0, 6.0, 7.0]),
                (7.0, 8.0, vec![7.0, 7.0, 7.0, 7.0]),
            ] {
                let (state, _) = song_mode_fixture();
                // 32-step (8-beat = 2-bar) live pattern with a unique pitch on
                // every beat: step 4*b has transpose b (0.0..=7.0).
                let mut live = state.with_scenes_mut(|scenes| {
                    scenes.track_pools[0]
                        .get(crate::sequencer::PatternId(1))
                        .expect("pool pattern")
                        .clone()
                });
                live.track_params.num_steps = 32;
                live.track_params.timebase = crate::sequencer::Timebase::Sixteenth;
                live.track_bits = [0; 4];
                for beat in 0..8usize {
                    let step = beat * 4;
                    live.track_bits[step / 64] |= 1 << (step % 64);
                    live.step_data[step][crate::sequencer::StepParam::Transpose.index()] =
                        beat as f32;
                }
                let mut live_snapshot = crate::sequencer::PatternSnapshot::new_default(2, &[]);
                live_snapshot.set_track_pattern_data(0, live);
                assert!(live_snapshot.restore_track(&state, 0));

                state.set_committed_song(Some(crate::sequencer::ProjectSong {
                    rows: vec![song_mode_row(0, 0.0, 0, Vec::new())],
                    end_beat: 16.0,
                    loop_enabled: true,
                    loop_range: Some((loop_start, loop_end)),
                    next_row_id: 1,
                }));
                let runtime = state.preflight_runtime_song().expect("preflight");
                state.latch_song_manual_override([0]);

                // 120 BPM => 24_000 samples/beat. Drive 12 beats: beats 0..8
                // reach `loop_end`, then 4 more beats wrap inside `[loop_start, loop_end)`.
                let (events, _) =
                    drive_song_lookahead(&state, Arc::clone(&runtime), 12_000, 12 * 24_000);
                let post_wrap: Vec<f32> = events
                    .iter()
                    .filter(|event| event.track == 0 && event.sample_time >= 8 * 24_000)
                    .map(|event| event.transpose)
                    .collect();
                assert_eq!(
                    post_wrap, expected_after_wrap,
                    "loop [{loop_start}, {loop_end}) must replay its own slice on latched track 0"
                );
            }
        });
    }

    /// A track added while the song plays is invisible to the preflighted
    /// row snapshots (frozen at Play). The lookahead merge must append the
    /// live lane so the clock steps it: without that, the new track neither
    /// triggers nor publishes a playhead until the next transport start.
    #[test]
    fn track_added_after_preflight_schedules_and_publishes_its_playhead() {
        run_with_scheduler_stack(|| {
            let (state, _) = song_mode_fixture();
            song_mode_commit(
                &state,
                vec![song_mode_row(0, 0.0, 1, Vec::new())],
                4.0,
                false,
            );
            let runtime = state.preflight_runtime_song().expect("preflight");

            // Mid-play add: the live state grows to 3 tracks AFTER preflight
            // froze 2-track rows; the add path latches the new lane
            // (`latch_new_track_if_session_held`).
            let mut live = state.with_scenes_mut(|scenes| {
                scenes.track_pools[0]
                    .get(crate::sequencer::PatternId(1))
                    .expect("pool pattern")
                    .clone()
            });
            song_mode_configure_pattern(&mut live, 9.0);
            let mut live_snapshot = crate::sequencer::PatternSnapshot::new_default(3, &[]);
            live_snapshot.set_track_pattern_data(2, live);
            assert!(live_snapshot.restore_track(&state, 2));
            state.transport.num_tracks.store(3, Ordering::Release);
            state.latch_song_manual_override([2]);
            state.transport.track_playheads[2].store(u32::MAX, Ordering::Relaxed);

            let (events, _) =
                drive_song_lookahead(&state, Arc::clone(&runtime), 16_000, 48_000);
            assert!(
                events
                    .iter()
                    .any(|event| event.track == 2 && event.transpose == 9.0),
                "the added track schedules from its live lane: {events:?}"
            );
            for event in &events {
                if event.track < 2 {
                    assert_eq!(
                        event.transpose, 2.0,
                        "row-governed lanes keep the song's content: {event:?}"
                    );
                }
            }
            assert_ne!(
                state.transport.track_playheads[2].load(Ordering::Relaxed),
                u32::MAX,
                "the added track's playhead is published"
            );
        });
    }

    #[test]
    fn song_recorded_launch_does_not_retrigger_the_partial_step() {
        run_with_scheduler_stack(|| {
            for (bpm, delta) in [120, 137].into_iter().flat_map(|bpm| {
                [-0.001, -0.00001, 0.0, 0.00001, 0.001].map(|delta| (bpm, delta))
            }) {
                let (state, pattern) = song_mode_fixture();
                state.transport.bpm.store(bpm, Ordering::Relaxed);
                let samples_per_beat = 48_000.0 * 60.0 / bpm as f64;
                let beat = 4.0 + delta;
                let mut incoming = song_mode_row(1, beat, 1, vec![(0, pattern.0)]);
                // Recorded launches retain the free-running pattern phase.
                incoming.overrides[0].offset_steps = (beat * 4.0) % 16.0;
                song_mode_commit(&state, vec![
                    song_mode_row(0, 0.0, 0, Vec::new()), incoming,
                ], 5.0, false);
                let song = state.preflight_runtime_song().unwrap();
                for block in [127, 512, 16_000] {
                    let (events, _) = drive_song_lookahead(&state, Arc::clone(&song), block, (5.0 * samples_per_beat).ceil() as u64);
                    let hits: Vec<_> = events.iter().filter(|event| event.track == 0)
                        .map(|event| event.sample_time).collect();
                    assert_eq!(hits, (0..20).map(|step| (step as f64 * 0.25 * samples_per_beat).ceil() as u64).collect::<Vec<_>>(),
                        "bpm={bpm} delta={delta} block={block}: recorded launch must preserve the step grid");
                }
            }
        });
    }

    #[test]
    fn song_near_bar_launch_emits_one_incoming_step_zero() {
        run_with_scheduler_stack(|| {
            for bpm in [120, 137] {
                for delta in [-0.001, -0.00001, 0.0, 0.00001, 0.001] {
                    let (state, _) = song_mode_fixture();
                    state.transport.bpm.store(bpm, Ordering::Relaxed);
                    let boundary_beat = 4.0 + delta;
                    song_mode_commit(&state, vec![
                        song_mode_row(0, 0.0, 0, Vec::new()),
                        song_mode_row(1, boundary_beat, 1, Vec::new()),
                    ], 5.0, false);
                    let song = state.preflight_runtime_song().unwrap();
                    let samples_per_beat = 48_000.0 * 60.0 / bpm as f64;
                    let boundary = (boundary_beat * samples_per_beat).ceil() as u64;
                    for block in [127, 512, 16_000] {
                        let (events, _) = drive_song_lookahead(
                            &state, Arc::clone(&song), block,
                            (5.0 * samples_per_beat).ceil() as u64,
                        );
                        let near: Vec<_> = events.iter().filter(|event| {
                            event.track == 0 && event.sample_time >= boundary
                                && event.sample_time < boundary + 100
                        }).collect();
                        assert_eq!(near.len(), 1,
                            "bpm={bpm} delta={delta} block={block}: {near:?}");
                        assert_eq!(near[0].sample_time, boundary);
                        assert_eq!(near[0].transpose, 2.0);
                    }
                }
            }
        });
    }

    #[test]
    fn song_unquantized_row_boundary_keeps_sample_offset() {
        run_with_scheduler_stack(|| {
            let (state, _) = song_mode_fixture();
            // 1.50037 beats * 24_000 samples/beat = 36_008.88: on no step,
            // block, or launch-quantize grid (spec 8.2).
            song_mode_commit(
                &state,
                vec![
                    song_mode_row(0, 0.0, 0, Vec::new()),
                    song_mode_row(1, 1.50037, 1, Vec::new()),
                ],
                4.0,
                false,
            );
            let runtime = state.preflight_runtime_song().expect("preflight");
            let (events, notices) = drive_song_lookahead(&state, runtime, 16_000, 96_000);
            let applied = song_row_applied(&notices);
            let row1 = applied
                .iter()
                .find(|record| record.row_ordinal == 1)
                .expect("row 1 applied");
            assert_eq!(row1.effective_sample, 36_009,
                "a boundary uses the first sample at or after its authored beat");
            assert!((row1.effective_beat - 1.50037).abs() < 1e-9);
            assert_ne!(row1.effective_sample % 16_000, 0, "must not snap to block edges");
            assert_ne!(row1.effective_sample % 6_000, 0, "must not snap to the step grid");
            let boundary = row1.effective_sample;
            // The step just before the boundary still comes from the old
            // row. The new row anchors its lanes at its own start beat
            // (takes spec 7.2: rows re-anchor, free-run is gone), so its
            // step 0 fires exactly at the unquantized boundary sample.
            let track0: Vec<_> = events.iter().filter(|event| event.track == 0).collect();
            let before = track0
                .iter()
                .filter(|event| event.sample_time < boundary)
                .max_by_key(|event| event.sample_time)
                .expect("step before the boundary");
            assert_eq!(before.sample_time, 36_000, "{before:?}");
            assert_eq!(before.transpose, 1.0);
            let after = track0
                .iter()
                .filter(|event| event.sample_time >= boundary)
                .min_by_key(|event| event.sample_time)
                .expect("step after the boundary");
            assert_eq!(after.sample_time, 36_009,
                "the anchored row's step 0 must fire at the boundary: {after:?}");
            assert_eq!(after.transpose, 2.0);
        });
    }

    /// Anchored clip phase (takes spec 7.1/7.2): a clip whose row starts at
    /// a beat that is NOT a multiple of the pattern length plays step 0 at
    /// its start beat (free-run would land mid-pattern), and a stored
    /// `offset_steps` shifts the start point into the pattern.
    #[test]
    fn song_row_clip_anchors_step_zero_at_its_start_beat() {
        run_with_scheduler_stack(|| {
            let (state, override_id) = song_mode_fixture();
            // Step-indexed transposes on the override pattern so a trigger
            // identifies its step: transpose = 100 + step.
            state.with_scenes_mut(|scenes| {
                assert!(scenes.track_pools[0].edit(override_id, |data| {
                    for step in 0..16 {
                        data.step_data[step][StepParam::Transpose.index()] = 100.0 + step as f32;
                    }
                }));
            });
            // Row 1 starts at beat 5.0 — not a multiple of the 4-beat
            // pattern cycle. Free-run would start at step 4.
            song_mode_commit(
                &state,
                vec![
                    song_mode_row(0, 0.0, 0, Vec::new()),
                    song_mode_row(1, 5.0, 1, vec![(0, override_id.0)]),
                ],
                8.0,
                false,
            );
            let runtime = state.preflight_runtime_song().expect("preflight");
            let (events, _) = drive_song_lookahead(&state, runtime, 16_000, 240_000);
            let clip: Vec<_> = events
                .iter()
                .filter(|event| event.track == 0 && event.transpose >= 100.0)
                .collect();
            let first = clip.first().expect("clip triggers");
            assert_eq!(first.sample_time, 120_000, "step 0 fires at the row start");
            assert_eq!(first.transpose, 100.0, "clip starts at step 0, not free-run");
            assert_eq!(clip[1].sample_time, 126_000);
            assert_eq!(clip[1].transpose, 101.0);

            // A stored offset starts the clip that many steps in.
            let mut offset_row = song_mode_row(1, 5.0, 1, vec![(0, override_id.0)]);
            offset_row.overrides[0].offset_steps = 4.0;
            song_mode_commit(
                &state,
                vec![song_mode_row(0, 0.0, 0, Vec::new()), offset_row],
                8.0,
                false,
            );
            let runtime = state.preflight_runtime_song().expect("preflight");
            assert_eq!(runtime.rows[1].lane_offsets[0], 4.0);
            let (events, _) = drive_song_lookahead(&state, runtime, 16_000, 240_000);
            let first = events
                .iter()
                .find(|event| event.track == 0 && event.transpose >= 100.0)
                .expect("clip triggers");
            assert_eq!(first.sample_time, 120_000);
            assert_eq!(
                first.transpose, 104.0,
                "offset 4 steps: the clip starts at step 4 at its start beat"
            );
        });
    }

    #[test]
    fn song_row_scene_plus_override_applies_atomically() {
        run_with_scheduler_stack(|| {
            let (state, override_id) = song_mode_fixture();
            song_mode_commit(
                &state,
                vec![
                    song_mode_row(0, 0.0, 0, Vec::new()),
                    song_mode_row(1, 1.0, 1, vec![(0, override_id.0)]),
                ],
                2.0,
                false,
            );
            let runtime = state.preflight_runtime_song().expect("preflight");
            assert_eq!(runtime.rows[1].resolved_pattern_ids[0], Some(override_id));
            let (events, notices) = drive_song_lookahead(&state, runtime, 16_000, 48_000);
            let applied = song_row_applied(&notices);
            let boundary = applied
                .iter()
                .find(|record| record.row_ordinal == 1)
                .expect("row 1 applied")
                .effective_sample;
            assert!((23_999..=24_000).contains(&boundary));
            for event in &events {
                let expected = match (event.track, event.sample_time < boundary) {
                    (0, true) => 1.0,
                    // The override is part of the row's single state: track 0
                    // schedules from the override pattern from the first
                    // post-boundary sample on.
                    (0, false) => 9.0,
                    (1, true) => 1.0,
                    (1, false) => 2.0,
                    _ => continue,
                };
                assert_eq!(event.transpose, expected, "split at {boundary}: {event:?}");
            }
            assert!(
                events.iter().all(|event| !(event.track == 0 && event.transpose == 2.0)),
                "track 0 must never expose an intermediate scene-without-override state: {events:#?}"
            );
            // Both halves of the row state flip at the same boundary sample.
            assert!(events
                .iter()
                .any(|e| e.track == 0 && e.sample_time == boundary && e.transpose == 9.0));
            assert!(events
                .iter()
                .any(|e| e.track == 1 && e.sample_time == boundary && e.transpose == 2.0));
        });
    }

    #[test]
    fn song_row_transition_accum_reset_is_diff_aware() {
        run_with_scheduler_stack(|| {
            let (state, override_id) = song_mode_fixture();
            let mut silence_row = song_mode_row(2, 2.0, 0, Vec::new());
            silence_row.overrides = vec![crate::sequencer::ProjectSongTrackOverride::new(1, None)];
            song_mode_commit(
                &state,
                vec![
                    song_mode_row(0, 0.0, 0, Vec::new()),
                    // Row 1 changes ONLY track 0 (override); track 1 keeps
                    // scene 0's pattern through the boundary.
                    song_mode_row(1, 1.0, 0, vec![(0, override_id.0)]),
                    // Row 2 drops the override (track 0 changes back) and
                    // explicitly empties track 1.
                    silence_row,
                ],
                3.0,
                false,
            );
            let runtime = state.preflight_runtime_song().expect("preflight");

            let mut resets = [false; MAX_TRACKS];
            crate::scheduler::lookahead::mark_song_row_accum_resets(
                &runtime.rows[0],
                &runtime.rows[1],
                &mut resets,
            );
            assert!(resets[0], "track 0's resolved pattern changed");
            assert!(
                !resets[1],
                "track 1 plays the same pattern through the boundary and must keep \
                 its accumulator state"
            );

            let mut resets = [false; MAX_TRACKS];
            crate::scheduler::lookahead::mark_song_row_accum_resets(
                &runtime.rows[1],
                &runtime.rows[2],
                &mut resets,
            );
            assert!(resets[0], "override removed: track 0 changes back");
            assert!(resets[1], "explicit-empty is a pattern change for track 1");

            // Marking is additive: an already-pending reset survives an
            // unchanged-track boundary.
            let mut resets = [false; MAX_TRACKS];
            resets[1] = true;
            crate::scheduler::lookahead::mark_song_row_accum_resets(
                &runtime.rows[0],
                &runtime.rows[1],
                &mut resets,
            );
            assert!(resets[1], "pending flags are preserved");
        });
    }

    #[test]
    fn song_explicit_empty_override_silences_only_its_track() {
        run_with_scheduler_stack(|| {
            let (state, _override_id) = song_mode_fixture();
            let mut silence_row = song_mode_row(1, 1.0, 0, Vec::new());
            silence_row.overrides = vec![crate::sequencer::ProjectSongTrackOverride::new(0, None)];
            song_mode_commit(
                &state,
                vec![song_mode_row(0, 0.0, 0, Vec::new()), silence_row],
                2.0,
                false,
            );
            let runtime = state.preflight_runtime_song().expect("preflight");
            // Explicit-empty resolves to no pattern even though scene 0's
            // cell for track 0 holds one.
            assert_eq!(runtime.rows[1].resolved_pattern_ids[0], None);
            assert!(runtime.rows[1].scheduler_snapshot.tracks[0].scene_silenced);
            let (events, notices) = drive_song_lookahead(&state, runtime, 16_000, 48_000);
            let applied = song_row_applied(&notices);
            let boundary = applied
                .iter()
                .find(|record| record.row_ordinal == 1)
                .expect("row 1 applied")
                .effective_sample;
            assert!(
                events
                    .iter()
                    .all(|event| !(event.track == 0 && event.sample_time >= boundary)),
                "track 0 must be silent from the boundary on: {events:#?}"
            );
            // Track 1 keeps playing scene 0's pattern through the boundary.
            assert!(events
                .iter()
                .any(|event| event.track == 1
                    && event.sample_time >= boundary
                    && event.transpose == 1.0));
        });
    }

    #[test]
    fn song_loop_reapplies_row_zero_without_stale_override_or_duplicate_trigger() {
        run_with_scheduler_stack(|| {
            let (state, override_id) = song_mode_fixture();
            song_mode_commit(
                &state,
                vec![
                    song_mode_row(0, 0.0, 0, Vec::new()),
                    song_mode_row(1, 1.0, 0, vec![(0, override_id.0)]),
                ],
                2.0,
                true,
            );
            let runtime = state.preflight_runtime_song().expect("preflight");
            // 2.5 song cycles: two loop wraps inside the horizon.
            let (events, notices) = drive_song_lookahead(&state, runtime, 16_000, 120_000);
            let applied = song_row_applied(&notices);
            let wraps: Vec<_> = applied.iter().filter(|record| record.wrapped).collect();
            assert!(wraps.len() >= 2, "expected two wraps: {applied:#?}");
            let first_wrap = wraps[0];
            assert_eq!(first_wrap.row_ordinal, 0);
            assert_eq!(first_wrap.effective_beat, 0.0);
            assert!((47_999..=48_000).contains(&first_wrap.effective_sample), "{first_wrap:?}");
            // Row assignment follows the scheduler's own application records:
            // after each wrap, row zero governs again (no stale override).
            let track0: Vec<_> = events.iter().filter(|event| event.track == 0).collect();
            for event in &track0 {
                let expected = match song_row_at_sample(&applied, event.sample_time) {
                    0 => 1.0,
                    1 => 9.0,
                    other => panic!("unexpected row ordinal {other}"),
                };
                assert_eq!(
                    event.transpose, expected,
                    "override must not leak across the wrap: {event:?}"
                );
            }
            // Exactly one edge trigger at the wrap sample, from row zero.
            let wrap_edge: Vec<_> = track0
                .iter()
                .filter(|event| event.sample_time == first_wrap.effective_sample)
                .collect();
            assert_eq!(
                wrap_edge.len(),
                1,
                "exactly one edge trigger at the wrap: {wrap_edge:#?}"
            );
            assert_eq!(wrap_edge[0].transpose, 1.0);
        });
    }

    #[test]
    fn song_large_lookahead_window_does_not_apply_rows_early() {
        run_with_scheduler_stack(|| {
            let (state, _) = song_mode_fixture();
            song_mode_commit(
                &state,
                vec![
                    song_mode_row(0, 0.0, 0, Vec::new()),
                    song_mode_row(1, 1.5, 1, Vec::new()),
                ],
                4.0,
                false,
            );
            let runtime = state.preflight_runtime_song().expect("preflight");
            // One scheduling block covers the whole song; the boundary must
            // still split it at its exact sample rather than moving to
            // either edge of the huge block (spec 14.3).
            let (events, notices) = drive_song_lookahead(&state, runtime, 96_000, 96_000);
            let applied = song_row_applied(&notices);
            let row1 = applied
                .iter()
                .find(|record| record.row_ordinal == 1)
                .expect("row 1 applied");
            assert!((35_999..=36_000).contains(&row1.effective_sample), "{row1:?}");
            let boundary = row1.effective_sample;
            let track0: Vec<_> = events.iter().filter(|event| event.track == 0).collect();
            for event in &track0 {
                let expected = if event.sample_time < boundary { 1.0 } else { 2.0 };
                assert_eq!(event.transpose, expected, "{event:?}");
            }
            assert!(track0.iter().any(|event| event.sample_time < boundary));
            assert!(track0.iter().any(|event| event.sample_time >= boundary));
        });
    }

    #[test]
    fn song_end_stops_scheduling_and_notifies_control() {
        run_with_scheduler_stack(|| {
            let (state, _) = song_mode_fixture();
            song_mode_commit(
                &state,
                vec![
                    song_mode_row(0, 0.0, 0, Vec::new()),
                    song_mode_row(1, 1.0, 1, Vec::new()),
                ],
                2.0,
                false,
            );
            let runtime = state.preflight_runtime_song().expect("preflight");
            let (events, notices) = drive_song_lookahead(&state, runtime, 16_000, 96_000);
            let end_sample = notices
                .iter()
                .find_map(|notice| match notice {
                    crate::sequencer::SongPlaybackNotice::Ended {
                        end_beat,
                        end_sample,
                    } => {
                        assert!((*end_beat - 2.0).abs() < 1e-9);
                        Some(*end_sample)
                    }
                    _ => None,
                })
                .expect("end notice");
            assert!((47_999..=48_000).contains(&end_sample), "{end_sample}");
            assert!(
                events.iter().all(|event| event.sample_time < end_sample),
                "nothing may be scheduled at or past end_beat: {events:#?}"
            );
            assert!(events
                .iter()
                .any(|event| (41_999..=42_000).contains(&event.sample_time)));
        });
    }

    #[test]
    fn song_preflight_rejects_dangling_row_reference() {
        let (state, _) = song_mode_fixture();
        song_mode_commit(
            &state,
            vec![song_mode_row(0, 0.0, 0, vec![(0, 99)])],
            4.0,
            false,
        );
        let err = state.preflight_runtime_song().expect_err("dangling override");
        assert!(err.contains("pattern 99"), "{err}");
        assert!(err.contains("row 1"), "{err}");
    }

    #[test]
    fn song_apply_row_is_one_atomic_control_transition() {
        let (state, override_id) = song_mode_fixture();
        // A stale live override on track 1 must not survive the row.
        state.with_scenes_mut(|scenes| {
            scenes.track_overrides[1] = Some(crate::sequencer::PatternId(2));
        });
        let epoch_before = state.transport.pattern_epoch.load(Ordering::Relaxed);
        let version_before = state.scheduler_snapshot_version();
        let sample_ids = state
            .apply_song_row(1, &[(0, Some(override_id))], 2, &[], &[], &[], &[], true)
            .expect("apply song row");
        assert_eq!(sample_ids.len(), 2);
        state.with_scenes_mut(|scenes| {
            assert_eq!(scenes.current_scene, 1);
            assert_eq!(scenes.track_overrides[0], Some(override_id));
            assert_eq!(scenes.track_overrides[1], None, "stale override must be cleared");
        });
        assert_eq!(state.current_scene_index(), 1);
        assert_eq!(
            state.transport.pattern_epoch.load(Ordering::Relaxed),
            epoch_before + 1,
            "one epoch bump for the whole transition"
        );
        assert_eq!(
            state.scheduler_snapshot_version(),
            version_before + 1,
            "one snapshot publish for the whole transition"
        );

        // A rejected row is side-effect free.
        let version_before = state.scheduler_snapshot_version();
        let err = state
            .apply_song_row(7, &[], 2, &[], &[], &[], &[], true)
            .expect_err("missing scene");
        assert!(err.contains("scene 8"), "{err}");
        assert_eq!(state.scheduler_snapshot_version(), version_before);
        assert_eq!(state.current_scene_index(), 1);

        // Explicit-empty override: track 0 is scene-silenced without falling
        // back to the scene cell; track 1 restores normally.
        state
            .apply_song_row(0, &[(0, None)], 2, &[], &[], &[], &[], true)
            .expect("apply explicit-empty row");
        assert!(state.is_scene_silenced(0));
        assert!(!state.is_scene_silenced(1));
    }

    /// Regression: a quantized scene launch must sound the NEW pattern's
    /// first step exactly at the quantize boundary. The old control-side
    /// apply ran after the boundary had rendered — the epoch bump dropped
    /// the in-flight events and the resync seek marked the boundary step as
    /// already played, silencing every first-step hit. The scheduler now
    /// splits the lookahead chunk at the boundary and schedules at/after it
    /// from the launch's prebuilt snapshot (song-row semantics).
    #[test]
    fn boundary_launch_schedules_the_new_patterns_first_step_at_the_boundary() {
        run_with_scheduler_stack(boundary_launch_first_step_body)
    }

    fn boundary_launch_first_step_body() {
        use crate::quantized_launch::{
            LaunchQuantize, PatternLaunchTarget, QuantizedLaunchOwner,
        };
        use crate::sequencer::PatternSnapshot;
        use std::sync::Arc;

        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.replace_pattern_repository(
            vec![
                PatternSnapshot::new_default(1, &[]),
                PatternSnapshot::new_default(1, &[]),
            ],
            0,
        );
        state.transport.playing.store(true, Ordering::Relaxed);
        // Scene 0 (the base snapshot) has no active steps; the target scene's
        // prebuilt snapshot has a hit on step 0. Any trigger the lookahead
        // enqueues can therefore only come from the launched snapshot.
        let base_snapshot = state.publish_scheduler_snapshot();
        let mut prebuilt = (*state.latest_scheduler_snapshot()).clone();
        Arc::make_mut(&mut prebuilt.tracks[0]).steps[0].active = true;
        prebuilt.transport.playing = true;
        prebuilt.transport.current_pattern = 1;
        let prebuilt = Arc::new(prebuilt);

        state
            .quantized_launches()
            .schedule(
                PatternLaunchTarget::Scene { scene: 1 },
                LaunchQuantize::Bar,
                QuantizedLaunchOwner::Transport,
                2,
                1,
                Some(Arc::clone(&prebuilt)),
            )
            .expect("schedule boundary launch");

        let queue = ScheduledEventQueue::<64>::new();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        // Session mode, playing: the request routes to the boundary-split
        // machinery with a frontier-quantized deadline (bar boundary 4.0).
        state.quantized_launches().process_scheduler(
            &mut scheduler.quantized_launches,
            0.0,
            scheduler.clock.total_beats,
            true,
            false,
        );
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = None;
        // 120 BPM at 48k: samples_per_quarter 24_000, bar boundary at sample
        // 96_000. Schedule far enough past it in one pass.
        schedule_playing_lookahead(
            &mut scheduler,
            &state,
            &base_snapshot,
            &queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            base_snapshot.transport.pattern_epoch,
            0,
            120_000,
            48_000,
            6_000,
            24_000.0,
            0,
            false,
            false,
        );

        let mut triggers = Vec::new();
        while let Some(event) = queue.pop_owned() {
            if let ScheduledEventKind::ResolvedTrigger { track, step, .. } = event.kind {
                triggers.push((event.sample_time, track, step));
            }
        }
        // The boundary maps to samples with the same floor arithmetic song
        // rows use (spec 8.2): exact up to ±1 sample of float accumulation.
        let (first_sample, first_track, first_step) =
            *triggers.first().expect("the launched pattern's step 0 must sound");
        assert!(
            first_sample.abs_diff(96_000) <= 1,
            "the launched pattern's step 0 must sound at the bar boundary: {triggers:?}"
        );
        assert_eq!((first_track, first_step), (0, 0), "{triggers:?}");
        // The boundary application reaches the control thread as a
        // scheduler-applied due stamped with the boundary beat.
        state.quantized_launches().process_scheduler(
            &mut scheduler.quantized_launches,
            4.0,
            scheduler.clock.total_beats,
            true,
            false,
        );
        let due = state.quantized_launches().drain_valid_due();
        assert_eq!(due.len(), 1);
        assert!(due[0].scheduler_applied);
        assert_eq!(due[0].deadline_beats, 4.0);
        // Until the control-side mirror acknowledges, chunks schedule from
        // the launch snapshot override.
        assert!(scheduler
            .quantized_launches
            .session_snapshot(&base_snapshot)
            .is_some_and(|snapshot| Arc::ptr_eq(&snapshot, &prebuilt)));
        assert_eq!(scheduler.quantized_launches.adopted_pattern(), Some(1));
        state
            .quantized_launches()
            .acknowledge_mirror(due[0].token)
            .expect("ack");
        state.quantized_launches().process_scheduler(
            &mut scheduler.quantized_launches,
            4.1,
            scheduler.clock.total_beats,
            true,
            false,
        );
        assert!(scheduler
            .quantized_launches
            .session_snapshot(&base_snapshot)
            .is_none());
        // The ack releases the snapshot override but NOT the adoption: the
        // control thread publishes the mirrored snapshot BEFORE it acks, and
        // the worker drains the ack a whole loop iteration before it compares
        // patterns. Releasing here would let the mirror's pattern change fire
        // the resync (queue clear + seek) the boundary split exists to avoid.
        assert_eq!(scheduler.quantized_launches.adopted_pattern(), Some(1));
        assert!(
            scheduler.quantized_launches.observe_pattern_switch(1),
            "the mirrored pattern is adopted, not resynced"
        );
        assert_eq!(scheduler.quantized_launches.adopted_pattern(), None);
        // Spent: a later switch back to the same scene resyncs normally.
        assert!(!scheduler.quantized_launches.observe_pattern_switch(1));
    }

    /// Two owners quantized to the same boundary (a scene launch plus a track
    /// launch) are BOTH made audible: every due is reported as
    /// scheduler-applied, so the control-side mirror skips the epoch bump for
    /// both and a single-slot override would silently drop one launch's
    /// content.
    #[test]
    fn concurrent_boundary_launches_all_reach_the_chunk_snapshot() {
        use crate::quantized_launch::{
            LaunchQuantize, PatternLaunchTarget, QuantizedLaunchOwner,
        };
        use std::sync::Arc;

        let state = Arc::new(SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        state.transport.playing.store(true, Ordering::Relaxed);
        let base_snapshot = state.publish_scheduler_snapshot();
        let mut scene_launch = (*state.latest_scheduler_snapshot()).clone();
        Arc::make_mut(&mut scene_launch.tracks[0]).steps[0].active = true;
        scene_launch.transport.current_pattern = 1;
        let scene_launch = Arc::new(scene_launch);
        let mut track_launch = (*state.latest_scheduler_snapshot()).clone();
        Arc::make_mut(&mut track_launch.tracks[1]).steps[1].active = true;
        let track_launch = Arc::new(track_launch);

        state
            .quantized_launches()
            .schedule(
                PatternLaunchTarget::Scene { scene: 1 },
                LaunchQuantize::Quarter,
                QuantizedLaunchOwner::Transport,
                2,
                2,
                Some(Arc::clone(&scene_launch)),
            )
            .expect("schedule scene launch");
        state
            .quantized_launches()
            .schedule(
                PatternLaunchTarget::SceneTracks {
                    scene: 0,
                    tracks: vec![1],
                },
                LaunchQuantize::Quarter,
                QuantizedLaunchOwner::SceneMacro(3),
                2,
                2,
                Some(Arc::clone(&track_launch)),
            )
            .expect("schedule track launch");

        let mut scheduler = SchedulerLookaheadState::new(48_000);
        state
            .quantized_launches()
            .process_scheduler(&mut scheduler.quantized_launches, 0.3, 0.3, true, false);
        // Both land on the same quarter boundary (1.0) and install together.
        let (_, install) = scheduler
            .quantized_launches
            .next_session_chunk(1.0, 1_000.0, 4_096);
        assert!(matches!(
            install,
            crate::quantized_launch::SessionLaunchInstall::AllTracks
        ));
        let merged = scheduler
            .quantized_launches
            .session_snapshot(&base_snapshot)
            .expect("both overrides");
        assert!(
            Arc::ptr_eq(&merged.tracks[0], &scene_launch.tracks[0]),
            "the scene launch must still schedule its own tracks"
        );
        assert!(
            Arc::ptr_eq(&merged.tracks[1], &track_launch.tracks[1]),
            "the track launch overrides the scene launch on its mask"
        );
        assert_eq!(scheduler.quantized_launches.adopted_pattern(), Some(1));

        // Both dues report scheduler-applied, and each ack releases only its
        // own override.
        state
            .quantized_launches()
            .process_scheduler(&mut scheduler.quantized_launches, 1.05, 1.05, true, false);
        let due = state.quantized_launches().drain_valid_due();
        assert_eq!(due.len(), 2);
        assert!(due.iter().all(|entry| entry.scheduler_applied));
        for entry in &due {
            state
                .quantized_launches()
                .acknowledge_mirror(entry.token)
                .expect("ack");
        }
        state
            .quantized_launches()
            .process_scheduler(&mut scheduler.quantized_launches, 1.1, 1.1, true, false);
        assert!(scheduler
            .quantized_launches
            .session_snapshot(&base_snapshot)
            .is_none());
    }

    /// A prebuilt launch snapshot freezes bpm/track count at preflight, up to
    /// a whole quantize interval before the boundary. The clock derives its
    /// beat rate from the chunk snapshot while the surrounding chunk math uses
    /// the live one, so the live transport must win for the override window.
    #[test]
    fn boundary_launch_override_follows_the_live_tempo_not_the_preflight_one() {
        use crate::quantized_launch::{
            LaunchQuantize, PatternLaunchTarget, QuantizedLaunchOwner,
        };
        use std::sync::Arc;

        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.transport.playing.store(true, Ordering::Relaxed);
        state.transport.bpm.store(120, Ordering::Relaxed);
        let mut prebuilt = (*state.publish_scheduler_snapshot()).clone();
        Arc::make_mut(&mut prebuilt.tracks[0]).steps[0].active = true;
        let prebuilt = Arc::new(prebuilt);
        // Tempo edited while the launch waits for its boundary.
        state.transport.bpm.store(90, Ordering::Relaxed);
        let base_snapshot = state.publish_scheduler_snapshot();

        state
            .quantized_launches()
            .schedule(
                PatternLaunchTarget::Scene { scene: 0 },
                LaunchQuantize::Quarter,
                QuantizedLaunchOwner::Transport,
                1,
                1,
                Some(Arc::clone(&prebuilt)),
            )
            .expect("schedule scene launch");
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        state
            .quantized_launches()
            .process_scheduler(&mut scheduler.quantized_launches, 0.3, 0.3, true, false);
        scheduler
            .quantized_launches
            .next_session_chunk(1.0, 1_000.0, 4_096);
        let override_snapshot = scheduler
            .quantized_launches
            .session_snapshot(&base_snapshot)
            .expect("installed override");
        assert_eq!(
            override_snapshot.transport.bpm, 90,
            "the override window must advance the clock at the live tempo"
        );
        assert_eq!(
            override_snapshot.transport.num_tracks,
            base_snapshot.transport.num_tracks
        );
        assert!(
            Arc::ptr_eq(&override_snapshot.tracks[0], &prebuilt.tracks[0]),
            "the launched content still comes from the prebuilt snapshot"
        );
    }

    /// Track-mask boundary launches merge only the launched tracks over the
    /// live base snapshot, and a transport stop degrades pending boundary
    /// launches to the immediate control-side path.
    #[test]
    fn boundary_launch_track_mask_merges_over_base_and_stop_flushes_pending() {
        use crate::quantized_launch::{
            LaunchQuantize, PatternLaunchTarget, QuantizedLaunchOwner,
        };
        use std::sync::Arc;

        let state = Arc::new(SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        state.transport.playing.store(true, Ordering::Relaxed);
        let base_snapshot = state.publish_scheduler_snapshot();
        let mut prebuilt = (*state.latest_scheduler_snapshot()).clone();
        Arc::make_mut(&mut prebuilt.tracks[0]).steps[0].active = true;
        Arc::make_mut(&mut prebuilt.tracks[1]).steps[0].active = true;
        let prebuilt = Arc::new(prebuilt);

        state
            .quantized_launches()
            .schedule(
                PatternLaunchTarget::SceneTracks {
                    scene: 0,
                    tracks: vec![0],
                },
                LaunchQuantize::Quarter,
                QuantizedLaunchOwner::Transport,
                1,
                2,
                Some(Arc::clone(&prebuilt)),
            )
            .expect("schedule track launch");
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        state.quantized_launches().process_scheduler(
            &mut scheduler.quantized_launches,
            0.3,
            0.3,
            true,
            false,
        );
        // Chunk clamps to the quarter boundary (1.0): 0.7 beats at 1_000
        // samples per quarter.
        let (frames, _) = scheduler
            .quantized_launches
            .next_session_chunk(0.3, 1_000.0, 4_096);
        assert_eq!(frames, 700);
        // On the boundary: install, launched track resets its accumulator.
        let (frames, install) = scheduler
            .quantized_launches
            .next_session_chunk(1.0, 1_000.0, 4_096);
        assert_eq!(frames, 4_096);
        assert!(matches!(
            install,
            crate::quantized_launch::SessionLaunchInstall::Tracks(ref tracks)
                if tracks == &vec![0]
        ));
        let merged = scheduler
            .quantized_launches
            .session_snapshot(&base_snapshot)
            .expect("merged override");
        assert!(Arc::ptr_eq(&merged.tracks[0], &prebuilt.tracks[0]));
        assert!(Arc::ptr_eq(&merged.tracks[1], &base_snapshot.tracks[1]));
        assert_eq!(
            scheduler.quantized_launches.adopted_pattern(),
            None,
            "track launches never change the scene index"
        );

        // Second pending launch, then transport stop: it degrades to an
        // immediately-due legacy launch (scheduler_applied false).
        state
            .quantized_launches()
            .schedule(
                PatternLaunchTarget::SceneTracks {
                    scene: 0,
                    tracks: vec![1],
                },
                LaunchQuantize::Bar,
                QuantizedLaunchOwner::SceneMacro(9),
                1,
                2,
                Some(Arc::clone(&prebuilt)),
            )
            .expect("schedule second launch");
        state.quantized_launches().process_scheduler(
            &mut scheduler.quantized_launches,
            1.2,
            1.2,
            true,
            false,
        );
        state.quantized_launches().process_scheduler(
            &mut scheduler.quantized_launches,
            1.3,
            1.3,
            false,
            false,
        );
        let due = state.quantized_launches().drain_valid_due();
        let second = due
            .iter()
            .find(|entry| {
                entry.target
                    == PatternLaunchTarget::SceneTracks {
                        scene: 0,
                        tracks: vec![1],
                    }
            })
            .expect("stopped transport flushes the pending boundary launch");
        assert!(!second.scheduler_applied);
        // The stop also dropped the installed-but-unmirrored override.
        assert!(scheduler
            .quantized_launches
            .session_snapshot(&base_snapshot)
            .is_none());
    }

    // ── Track rolling (docs/rolling-core-spec.md, phase 1) ──────────────────

    use super::{schedule_roll_hits, RollState};
    use crate::sequencer::RollCommand;

    /// 48kHz at the default 120bpm: 24_000 samples per quarter.
    const ROLL_TEST_SPQ: f64 = 24_000.0;

    fn roll_test_state(held: &[(usize, f32)]) -> (Arc<SequencerState>, SchedulerLookaheadState) {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.toggle_play();
        state.transport.roll_mode.store(true, Ordering::Release);
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        for (track, transpose) in held {
            scheduler.roll.apply_commands(&[RollCommand::NoteOn {
                track: *track,
                transpose: *transpose,
                variant: None,
            }]);
        }
        (state, scheduler)
    }

    fn drive_roll_chunks(
        state: &Arc<SequencerState>,
        scheduler: &mut SchedulerLookaheadState,
        queue: &ScheduledEventQueue<64>,
        rendered: u64,
        scheduled_until: u64,
    ) -> u64 {
        let snapshot = state.publish_scheduler_snapshot();
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = None;
        schedule_playing_lookahead(
            scheduler,
            state,
            &snapshot,
            queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            rendered,
            24_000,
            48_000,
            12_000,
            ROLL_TEST_SPQ,
            scheduled_until,
            false,
            false,
        )
        .scheduled_until_sample
    }

    /// Pop every enqueued ResolvedTrigger as (sample_time, chord notes, velocity).
    fn drain_roll_triggers(queue: &ScheduledEventQueue<64>) -> Vec<(u64, Vec<f32>, f32)> {
        let mut triggers = Vec::new();
        while let Some(event) = queue.pop_owned() {
            if let ScheduledEventKind::ResolvedTrigger {
                chord, resolved, ..
            } = event.kind
            {
                triggers.push((
                    event.sample_time,
                    chord.notes[..chord.count].to_vec(),
                    resolved.velocity,
                ));
            }
        }
        triggers
    }

    #[test]
    fn roll_emits_boundary_exact_hits_on_the_straight_grid() {
        run_with_scheduler_stack(|| {
            let (state, mut scheduler) = roll_test_state(&[(0, 3.0)]);
            // Default rate: 1/16 → 0.25 beats → 6_000 samples at 120bpm/48kHz.
            let queue = ScheduledEventQueue::<64>::new();
            drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
            let triggers = drain_roll_triggers(&queue);
            assert_eq!(
                triggers.iter().map(|(sample, ..)| *sample).collect::<Vec<_>>(),
                vec![0, 6_000, 12_000, 18_000],
            );
            for (_, notes, velocity) in &triggers {
                // F4: track default velocity, held transpose as the single note.
                assert_eq!(notes.as_slice(), &[3.0]);
                assert_eq!(*velocity, StepParam::Velocity.default_value());
            }
        });
    }

    #[test]
    fn roll_emits_boundary_exact_hits_on_the_triplet_grid() {
        run_with_scheduler_stack(|| {
            let (state, mut scheduler) = roll_test_state(&[(0, 3.0)]);
            state
                .transport
                .roll_rate
                .store(Timebase::SixteenthTriplet as u32, Ordering::Release);
            // 1/16t → 1/6 beat → 4_000 samples.
            let queue = ScheduledEventQueue::<64>::new();
            drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
            let triggers = drain_roll_triggers(&queue);
            assert_eq!(
                triggers.iter().map(|(sample, ..)| *sample).collect::<Vec<_>>(),
                vec![0, 4_000, 8_000, 12_000, 16_000, 20_000],
            );
        });
    }

    #[test]
    fn roll_rate_switch_mid_hold_reschedules_future_boundaries_only() {
        run_with_scheduler_stack(|| {
            let (state, mut scheduler) = roll_test_state(&[(0, 3.0)]);
            let queue = ScheduledEventQueue::<64>::new();
            let scheduled_until = drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
            assert_eq!(scheduled_until, 24_000);
            drain_roll_triggers(&queue);

            // F2: the rate is re-read each pass — no scheduler-side state to
            // reshape. Boundaries already enqueued stay; new ones use the new grid.
            state
                .transport
                .roll_rate
                .store(Timebase::ThirtySecond as u32, Ordering::Release);
            scheduler
                .roll
                .apply_commands(&[RollCommand::SetRate {
                    rate: Timebase::ThirtySecond,
                }]);
            drive_roll_chunks(&state, &mut scheduler, &queue, 24_000, scheduled_until);
            let triggers = drain_roll_triggers(&queue);
            // 1/32 → 0.125 beats → 3_000 samples, starting at beat 1.0.
            assert_eq!(
                triggers.iter().map(|(sample, ..)| *sample).collect::<Vec<_>>(),
                vec![24_000, 27_000, 30_000, 33_000, 36_000, 39_000, 42_000, 45_000],
            );
        });
    }

    #[test]
    fn roll_note_off_cancels_every_hit_not_yet_scheduled() {
        run_with_scheduler_stack(|| {
            let (state, mut scheduler) = roll_test_state(&[(0, 3.0)]);
            let queue = ScheduledEventQueue::<64>::new();
            let scheduled_until = drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
            assert_eq!(drain_roll_triggers(&queue).len(), 4);

            // F3: the note-off is drained before the lookahead extends, so no
            // further boundary is enqueued.
            let generation_before = scheduler.roll.generation;
            scheduler.roll.apply_commands(&[RollCommand::NoteOff {
                track: 0,
                transpose: 3.0,
                variant: None,
            }]);
            assert!(scheduler.roll.generation > generation_before);
            drive_roll_chunks(&state, &mut scheduler, &queue, 24_000, scheduled_until);
            assert!(drain_roll_triggers(&queue).is_empty());
        });
    }

    #[test]
    fn roll_mode_off_emits_nothing_even_with_held_notes() {
        run_with_scheduler_stack(|| {
            let (state, mut scheduler) = roll_test_state(&[(0, 3.0)]);
            state.transport.roll_mode.store(false, Ordering::Release);
            let queue = ScheduledEventQueue::<64>::new();
            drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
            assert!(drain_roll_triggers(&queue).is_empty());
        });
    }

    #[test]
    fn held_transposes_emit_as_a_chord_and_duplicate_presses_collapse() {
        run_with_scheduler_stack(|| {
            let (state, mut scheduler) = roll_test_state(&[(0, 3.0), (0, 7.0)]);
            // Duplicate press of an already-held transpose is a no-op (set
            // semantics — spec 3).
            scheduler.roll.apply_commands(&[RollCommand::NoteOn {
                track: 0,
                transpose: 3.0,
                variant: None,
            }]);
            assert_eq!(scheduler.roll.held[0].as_slice(), &[(3.0, None), (7.0, None)]);
            let queue = ScheduledEventQueue::<64>::new();
            drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
            let triggers = drain_roll_triggers(&queue);
            assert_eq!(triggers.len(), 4);
            for (_, notes, _) in &triggers {
                assert_eq!(notes.as_slice(), &[3.0, 7.0]);
            }
        });
    }

    /// docs/rack-pad-variants-spec.md: two variant pads of one member both
    /// roll at transpose 0 but stay two voices, each hit naming its variant,
    /// and the record feedback carries it into the step.
    #[test]
    fn rolled_pad_variants_hit_separately_and_record_their_variant() {
        run_with_scheduler_stack(|| {
            let (state, mut scheduler) = roll_test_state(&[]);
            scheduler.roll.apply_commands(&[
                RollCommand::NoteOn { track: 0, transpose: 0.0, variant: Some(1) },
                RollCommand::NoteOn { track: 0, transpose: 0.0, variant: Some(2) },
            ]);
            assert_eq!(scheduler.roll.held[0].len(), 2, "two voices, not one");
            let queue = ScheduledEventQueue::<64>::new();
            drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
            let mut variants = Vec::new();
            while let Some(event) = queue.pop_owned() {
                if let ScheduledEventKind::ResolvedTrigger { resolved, .. } = event.kind {
                    variants.push(resolved.variant as u32);
                }
            }
            assert!(variants.contains(&1) && variants.contains(&2), "{variants:?}");
            let recorded: Vec<Option<u32>> =
                state.drain_roll_recorded_hits().iter().map(|hit| hit.variant).collect();
            assert!(recorded.contains(&Some(1)) && recorded.contains(&Some(2)), "{recorded:?}");
        });
    }

    #[test]
    fn clear_all_empties_held_state_and_bumps_the_generation() {
        let mut roll = RollState::new();
        roll.apply_commands(&[
            RollCommand::NoteOn {
                track: 0,
                transpose: 3.0,
                variant: None,
            },
            RollCommand::NoteOn {
                track: 2,
                transpose: -5.0,
                variant: None,
            },
        ]);
        assert!(roll.any_held());
        let generation_before = roll.generation;
        roll.apply_commands(&[RollCommand::ClearAll]);
        assert!(!roll.any_held());
        assert!(roll.generation > generation_before);
        // ClearAll on an already-empty state does not churn the generation.
        let settled = roll.generation;
        roll.clear_all();
        assert_eq!(roll.generation, settled);
    }

    #[test]
    fn schedule_roll_hits_scans_half_open_chunk_ranges() {
        run_with_scheduler_stack(|| {
            // A boundary exactly at chunk_end belongs to the NEXT chunk; one
            // exactly at chunk_start belongs to this chunk — no double fire, no
            // gap, across an f64-accumulated chunk seam.
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            let snapshot = state.publish_scheduler_snapshot();
            let mut roll = RollState::new();
            roll.apply_commands(&[RollCommand::NoteOn {
                track: 0,
                transpose: 0.0,
                variant: None,
            }]);
            let queue = ScheduledEventQueue::<64>::new();
            let mut track_output_events = Vec::new();
            for (chunk_start, chunk_end, chunk_start_sample) in
                [(0.0, 0.5, 0), (0.5, 1.0, 12_000)]
            {
                assert!(schedule_roll_hits(
                    &queue,
                    &snapshot,
                    &mut track_output_events,
                    &state,
                    &SnapshotSequencerClock::new(48_000),
                    &mut roll,
                    0.25,
                    chunk_start,
                    chunk_end,
                    chunk_start_sample,
                    chunk_start_sample,
                    ROLL_TEST_SPQ,
                    0,
                    0.0,
                ));
            }
            let triggers = drain_roll_triggers(&queue);
            assert_eq!(
                triggers.iter().map(|(sample, ..)| *sample).collect::<Vec<_>>(),
                vec![0, 6_000, 12_000, 18_000],
            );
        });
    }

    #[test]
    fn rolled_hits_feed_back_boundary_exact_record_positions() {
        run_with_scheduler_stack(|| {
            let (state, mut scheduler) = roll_test_state(&[(0, 3.0)]);
            state
                .transport
                .roll_rate
                .store(Timebase::ThirtySecond as u32, Ordering::Release);
            let queue = ScheduledEventQueue::<64>::new();
            drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
            let hits = state.drain_roll_recorded_hits();
            // One beat at 1/32 = 8 hits; the default 1/16 track timebase puts
            // two hits per step, the off-grid one as a 0.5-step delay (F5:
            // grids finer than the timebase land as sub-step delays).
            let positions: Vec<(usize, f32)> =
                hits.iter().map(|hit| (hit.step, hit.delay)).collect();
            assert_eq!(
                positions,
                vec![
                    (0, 0.0),
                    (0, 0.5),
                    (1, 0.0),
                    (1, 0.5),
                    (2, 0.0),
                    (2, 0.5),
                    (3, 0.0),
                    (3, 0.5),
                ],
            );
            for hit in &hits {
                assert_eq!(hit.track, 0);
                assert_eq!(hit.transpose, 3.0);
                assert_eq!(hit.velocity, 1.0);
                assert!((hit.duration_steps - 0.5).abs() < 1e-6);
            }
            assert!((hits[1].beat - 0.125).abs() < 1e-9);
            // The drain is destructive: nothing left behind.
            assert!(state.drain_roll_recorded_hits().is_empty());
        });
    }

    #[test]
    fn rolled_triplet_hits_record_fractional_step_delays() {
        run_with_scheduler_stack(|| {
            let (state, mut scheduler) = roll_test_state(&[(0, 3.0), (0, 7.0)]);
            state
                .transport
                .roll_rate
                .store(Timebase::SixteenthTriplet as u32, Ordering::Release);
            let queue = ScheduledEventQueue::<64>::new();
            drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
            let hits = state.drain_roll_recorded_hits();
            // 6 triplet boundaries per beat, two held transposes per boundary.
            assert_eq!(hits.len(), 12);
            let expected = [
                (0, 0.0_f32),
                (0, 2.0 / 3.0),
                (1, 1.0 / 3.0),
                (2, 0.0),
                (2, 2.0 / 3.0),
                (3, 1.0 / 3.0),
            ];
            for (boundary, (step, delay)) in expected.iter().enumerate() {
                for note in 0..2 {
                    let hit = &hits[boundary * 2 + note];
                    assert_eq!(hit.step, *step, "boundary {boundary}");
                    assert!(
                        (hit.delay - delay).abs() < 1e-4,
                        "boundary {boundary}: delay {} != {delay}",
                        hit.delay,
                    );
                    assert!((hit.duration_steps - 2.0 / 3.0).abs() < 1e-4);
                }
                assert_eq!(hits[boundary * 2].transpose, 3.0);
                assert_eq!(hits[boundary * 2 + 1].transpose, 7.0);
            }
        });
    }

    /// Drive one lookahead pass with an intentionally grid-unaligned frontier
    /// (block 1300 / target 5000 samples) so the catch-up seam is exercised.
    fn drive_roll_chunks_unaligned(
        state: &Arc<SequencerState>,
        scheduler: &mut SchedulerLookaheadState,
        queue: &ScheduledEventQueue<64>,
        rendered: u64,
        scheduled_until: u64,
    ) -> u64 {
        let snapshot = state.publish_scheduler_snapshot();
        let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
            std::array::from_fn(|_| LiveMidiFxTrackState::default());
        let mut scratch_runtime = None;
        schedule_playing_lookahead(
            scheduler,
            state,
            &snapshot,
            queue,
            &mut scratch_runtime,
            &live_midi_fx_tracks,
            snapshot.transport.pattern_epoch,
            rendered,
            5_000,
            48_000,
            1_300,
            ROLL_TEST_SPQ,
            scheduled_until,
            false,
            false,
        )
        .scheduled_until_sample
    }

    #[test]
    fn roll_press_catches_a_scheduled_but_unrendered_line() {
        run_with_scheduler_stack(|| {
            // The lookahead frontier passes a 1/16 line before the press
            // drains, but the render head has not reached it yet. Catch-up
            // emits that line retroactively — it is still the next AUDIBLE
            // boundary, so the hit lands sample-exact on the grid.
            let (state, mut scheduler) = roll_test_state(&[]);
            let queue = ScheduledEventQueue::<64>::new();
            let frontier = drive_roll_chunks_unaligned(&state, &mut scheduler, &queue, 0, 0);
            assert_eq!(frontier, 5_000, "frontier must sit mid-grid for this test");
            let frontier =
                drive_roll_chunks_unaligned(&state, &mut scheduler, &queue, 1_500, frontier);
            assert_eq!(frontier, 6_500, "frontier must sit past the 6000 line");
            assert!(drain_roll_triggers(&queue).is_empty());

            // Press drained with the 6000 line behind the frontier but ahead
            // of the render head (5800) — the line hasn't sounded yet.
            scheduler.roll.apply_commands(&[RollCommand::NoteOn {
                track: 0,
                transpose: 3.0,
                variant: None,
            }]);
            drive_roll_chunks_unaligned(&state, &mut scheduler, &queue, 5_800, frontier);
            let triggers = drain_roll_triggers(&queue);
            assert_eq!(
                triggers.iter().map(|(sample, ..)| *sample).collect::<Vec<_>>(),
                vec![6_000],
                "the scheduled-past, unrendered line is caught sample-exact",
            );
            let hits = state.drain_roll_recorded_hits();
            assert_eq!(
                hits.iter().map(|hit| (hit.step, hit.beat)).collect::<Vec<_>>(),
                vec![(1, 0.25)],
            );
        });
    }

    #[test]
    fn roll_press_after_the_line_rendered_waits_for_the_next_boundary() {
        run_with_scheduler_stack(|| {
            // The render head has passed beat 0 by 1000 samples when the
            // press drains. A retroactive emission would fire immediately —
            // ~21ms late, an audible one-off swing — so the line counts as
            // missed and the first hit waits for the next boundary (F1).
            let (state, mut scheduler) = roll_test_state(&[]);
            let queue = ScheduledEventQueue::<64>::new();
            let frontier = drive_roll_chunks_unaligned(&state, &mut scheduler, &queue, 0, 0);

            scheduler.roll.apply_commands(&[RollCommand::NoteOn {
                track: 0,
                transpose: 3.0,
                variant: None,
            }]);
            drive_roll_chunks_unaligned(&state, &mut scheduler, &queue, 1_001, frontier);
            let triggers = drain_roll_triggers(&queue);
            assert_eq!(
                triggers.iter().map(|(sample, ..)| *sample).collect::<Vec<_>>(),
                vec![6_000],
            );
            let hits = state.drain_roll_recorded_hits();
            assert_eq!(
                hits.iter().map(|hit| (hit.step, hit.beat)).collect::<Vec<_>>(),
                vec![(1, 0.25)],
            );
        });
    }

    #[test]
    fn roll_press_far_behind_a_line_waits_for_the_next_boundary() {
        run_with_scheduler_stack(|| {
            let (state, mut scheduler) = roll_test_state(&[]);
            let queue = ScheduledEventQueue::<64>::new();
            let frontier = drive_roll_chunks_unaligned(&state, &mut scheduler, &queue, 0, 0);

            // Render head has caught up to the frontier: beat 0 is ~108ms
            // gone, so F1 semantics hold and the first hit waits for the
            // next line.
            scheduler.roll.apply_commands(&[RollCommand::NoteOn {
                track: 0,
                transpose: 3.0,
                variant: None,
            }]);
            drive_roll_chunks_unaligned(&state, &mut scheduler, &queue, frontier, frontier);
            let triggers = drain_roll_triggers(&queue);
            assert_eq!(
                triggers.iter().map(|(sample, ..)| *sample).collect::<Vec<_>>(),
                vec![6_000],
            );
            let hits = state.drain_roll_recorded_hits();
            assert_eq!(
                hits.iter().map(|hit| (hit.step, hit.beat)).collect::<Vec<_>>(),
                vec![(1, 0.25)],
            );
        });
    }

    #[test]
    fn roll_press_catches_every_unrendered_line_when_frontier_leads_by_more_than_one_grid() {
        run_with_scheduler_stack(|| {
            // The frontier can lead the render head by more than one grid
            // line (lookahead target + early-groove discovery lead at fine
            // roll rates). Every line in (rendered, frontier) is still
            // audible, so catch-up emits all of them, not only the latest.
            let (state, mut scheduler) = roll_test_state(&[]);
            state
                .transport
                .roll_rate
                .store(Timebase::SixtyFourth as u32, Ordering::Release);
            // 1/64 → 0.0625 beat → 1_500 samples.
            let queue = ScheduledEventQueue::<64>::new();
            let frontier = drive_roll_chunks_unaligned(&state, &mut scheduler, &queue, 0, 0);
            assert_eq!(frontier, 5_000, "frontier must lead several 1/64 lines");
            assert!(drain_roll_triggers(&queue).is_empty());

            scheduler.roll.apply_commands(&[RollCommand::NoteOn {
                track: 0,
                transpose: 3.0,
                variant: None,
            }]);
            drive_roll_chunks_unaligned(&state, &mut scheduler, &queue, 500, frontier);
            let triggers = drain_roll_triggers(&queue);
            assert_eq!(
                triggers.iter().map(|(sample, ..)| *sample).collect::<Vec<_>>(),
                vec![1_500, 3_000, 4_500],
                "every unrendered line behind the frontier is caught, in order",
            );
        });
    }

    #[test]
    fn roll_hits_in_a_single_chunk_call_reach_the_output_reads() {
        run_with_scheduler_stack(|| {
            // The app's worker extends the horizon about one block per call,
            // so each call runs one chunk. Roll hits enqueue after that
            // chunk's last in-loop feed; they must still reach `:output`.
            let (state, mut scheduler) = roll_test_state(&[(0, 3.0)]);
            let queue = ScheduledEventQueue::<64>::new();
            let snapshot = state.publish_scheduler_snapshot();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut scratch_runtime = None;
            let frontier = schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                512,
                48_000,
                512,
                ROLL_TEST_SPQ,
                0,
                false,
                false,
            )
            .scheduled_until_sample;
            assert_eq!(frontier, 512, "exactly one chunk ran");
            assert_eq!(drain_roll_triggers(&queue).len(), 1, "the beat-0 roll hit");
            let timeline = scheduler.process_runtime.track_harmony_timeline(0.01, 0.02);
            assert!(
                timeline[0]
                    .first()
                    .is_some_and(|(_, harmony)| !harmony.chord.is_empty()),
                "track 0's roll hit is visible to :output reads: {timeline:?}",
            );
        });
    }

    #[test]
    fn roll_hits_on_a_swung_track_match_sequenced_swing_offsets() {
        run_with_scheduler_stack(|| {
            let (state, mut scheduler) = roll_test_state(&[(0, 3.0)]);
            state.pattern.track_params[0].set_swing(75.0);
            state.pattern.track_params[0].set_swing_resolution(SwingResolution::Sixteenth);
            let queue = ScheduledEventQueue::<64>::new();
            drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
            let triggers = drain_roll_triggers(&queue);
            // The exact delay the step scheduler applies to odd swing buckets.
            let swing = swing_delay_samples_from_quarter(
                ROLL_TEST_SPQ,
                75.0,
                SwingResolution::Sixteenth,
            )
            .round() as u64;
            assert_eq!(swing, 3_000);
            assert_eq!(
                triggers.iter().map(|(sample, ..)| *sample).collect::<Vec<_>>(),
                vec![0, 6_000 + swing, 12_000, 18_000 + swing],
                "off-beat roll hits are delayed exactly like sequenced steps",
            );
        });
    }

    #[test]
    fn roll_records_the_straight_grid_even_while_playing_swung() {
        run_with_scheduler_stack(|| {
            let (state, mut scheduler) = roll_test_state(&[(0, 3.0)]);
            state.pattern.track_params[0].set_swing(75.0);
            state.pattern.track_params[0].set_swing_resolution(SwingResolution::Sixteenth);
            let queue = ScheduledEventQueue::<64>::new();
            drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
            // Record straight (eseq-767.10): no swing-derived micro-timing in
            // the feedback — the swing re-applies at playback, so nothing is
            // printed and later swing changes re-swing the recorded hits.
            let hits = state.drain_roll_recorded_hits();
            assert_eq!(
                hits.iter()
                    .map(|hit| (hit.step, hit.delay, hit.beat))
                    .collect::<Vec<_>>(),
                vec![
                    (0, 0.0, 0.0),
                    (1, 0.0, 0.25),
                    (2, 0.0, 0.5),
                    (3, 0.0, 0.75),
                ],
            );
        });
    }

    #[test]
    fn roll_swing_knob_mid_hold_moves_subsequent_hits() {
        run_with_scheduler_stack(|| {
            let (state, mut scheduler) = roll_test_state(&[(0, 3.0)]);
            let queue = ScheduledEventQueue::<64>::new();
            let scheduled_until = drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
            assert_eq!(
                drain_roll_triggers(&queue)
                    .iter()
                    .map(|(sample, ..)| *sample)
                    .collect::<Vec<_>>(),
                vec![0, 6_000, 12_000, 18_000],
                "default swing (50) leaves the grid straight",
            );

            // The snapshot is re-read every chunk, so a mid-hold swing change
            // swings every not-yet-scheduled hit.
            state.pattern.track_params[0].set_swing(75.0);
            state.pattern.track_params[0].set_swing_resolution(SwingResolution::Sixteenth);
            drive_roll_chunks(&state, &mut scheduler, &queue, 24_000, scheduled_until);
            assert_eq!(
                drain_roll_triggers(&queue)
                    .iter()
                    .map(|(sample, ..)| *sample)
                    .collect::<Vec<_>>(),
                vec![24_000, 33_000, 36_000, 45_000],
            );
        });
    }

    #[test]
    fn production_lookahead_replays_the_captured_sequence_window() {
        run_with_scheduler_stack(|| {
            for roll_mode in [false, true] {
                let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
                state.pattern.track_params[0].set_num_steps(4);
                for step in 0..4 {
                    state.pattern.patterns[0].set_step_active(step, true);
                }
                state.toggle_play();
                state.transport.roll_mode.store(roll_mode, Ordering::Release);
                let snapshot = state.publish_scheduler_snapshot();
                let mut scheduler = SchedulerLookaheadState::new(48_000);
                state.set_sequence_roll_held(crate::sequencer::SequenceRollSource::MidiNote {
                    port: 0, channel: 0, note: 27,
                }, true);
                scheduler.roll.apply_commands_with_clock(
                    &state.drain_roll_commands(),
                    &mut scheduler.clock,
                    &snapshot,
                );
                let queue = ScheduledEventQueue::<64>::new();
                drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);

                let mut steps = Vec::new();
                while let Some(event) = queue.pop_owned() {
                    if let ScheduledEventKind::ResolvedTrigger { step, .. } = event.kind {
                        steps.push(step);
                    }
                }
                assert!(steps.len() >= 4, "the captured step must retrigger each roll window");
                assert!(steps.iter().all(|step| *step == 0), "rolled steps: {steps:?}");
            }
        });
    }

    #[test]
    fn sequence_roll_remaps_live_phase_across_an_odd_cycle() {
        let cycle = 1.25;
        let grid = 0.5;
        let start = Some(0.75);
        let reads = [1.0, 1.24, 1.25, 1.49, 1.5]
            .map(|live| SnapshotSequencerClock::roll_read_position(live, start, grid, cycle));
        let expected = [0.75, 0.99, 1.0, 1.24, 0.75];
        for (actual, expected) in reads.into_iter().zip(expected) {
            assert!((actual - expected).abs() < 1.0e-9, "{actual} != {expected}");
        }
    }

    #[test]
    fn sequence_roll_capture_and_rate_switch_reanchor_per_track() {
        let state = Arc::new(SequencerState::new(
            2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()],
        ));
        state.pattern.track_params[0].set_num_steps(5); // 1.25-beat cycle
        state.pattern.track_params[1].set_num_steps(3); // 0.75-beat cycle
        state.toggle_play();
        let snapshot = state.publish_scheduler_snapshot();
        let mut clock = SnapshotSequencerClock::new(48_000);
        clock.seek_beats(0.9);
        clock.was_playing = true;
        let mut roll = RollState::new();

        roll.apply_commands_with_clock(
            &[
                RollCommand::SetRate { rate: Timebase::EighthTriplet },
                RollCommand::SequenceRoll { on: true },
            ],
            &mut clock,
            &snapshot,
        );
        assert_eq!(roll.window_start[0], Some(0.75));
        assert_eq!(roll.window_start[1], Some(0.0));
        roll.publish_windows(&state, Timebase::EighthTriplet.step_beats(16));
        assert_eq!(
            f64::from_bits(state.transport.roll_window_starts[0].load(Ordering::Relaxed)),
            0.75,
        );
        assert!((f64::from_bits(
            state.transport.roll_window_lengths[0].load(Ordering::Relaxed),
        ) - 1.0 / 3.0)
            .abs()
            < 1.0e-9);

        clock.seek_beats(1.1);
        roll.apply_commands_with_clock(
            &[RollCommand::SetRate { rate: Timebase::Eighth }],
            &mut clock,
            &snapshot,
        );
        assert_eq!(roll.window_start[0], Some(1.0));
        assert_eq!(roll.window_start[1], Some(0.0));

        // A same-rate slow straight re-press is a no-op.
        clock.seek_beats(0.2);
        roll.apply_commands_with_clock(
            &[RollCommand::SetRate { rate: Timebase::Eighth }],
            &mut clock,
            &snapshot,
        );
        assert_eq!(roll.window_start[0], Some(1.0));

        // Fast same-rate re-presses are the deliberate stutter gesture.
        roll.apply_commands_with_clock(
            &[RollCommand::SetRate { rate: Timebase::ThirtySecond }],
            &mut clock,
            &snapshot,
        );
        clock.seek_beats(0.7);
        roll.apply_commands_with_clock(
            &[RollCommand::SetRate { rate: Timebase::ThirtySecond }],
            &mut clock,
            &snapshot,
        );
        assert_eq!(roll.window_start[0], Some(0.75));
    }

    #[test]
    fn sequence_roll_capture_anchors_on_the_audible_position_not_the_frontier() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.track_params[0].set_num_steps(16);
        state.toggle_play();
        let snapshot = state.publish_scheduler_snapshot();
        let capture = |frontier: f64, lag: f64| {
            let mut clock = SnapshotSequencerClock::new(48_000);
            clock.seek_beats(frontier);
            clock.was_playing = true;
            let mut roll = RollState::new();
            roll.apply_commands_with_clock_lagged(
                &[
                    RollCommand::SetRate { rate: Timebase::Sixteenth },
                    RollCommand::SequenceRoll { on: true },
                ],
                &mut clock,
                &snapshot,
                lag,
            );
            roll.window_start[0]
        };
        // The render head plays step 4 (beat 1.05) while the frontier (target
        // plus an early-groove lead) is already in step 6 (beat 1.55).
        let heard = capture(1.05, 0.0);
        assert_eq!(capture(1.55, 0.5), heard, "the window opens where the head is");
        assert_ne!(capture(1.55, 0.0), heard, "the bare frontier is steps late");
    }

    #[test]
    fn sequence_roll_release_resumes_the_true_transport_position() {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.pattern.track_params[0].set_num_steps(5);
        for step in 0..5 {
            state.pattern.patterns[0].set_step_active(step, true);
        }
        state.toggle_play();
        let snapshot = state.publish_scheduler_snapshot();
        let mut clock = SnapshotSequencerClock::new(48_000);
        clock.seek_beats(0.6);
        clock.was_playing = true;
        let mut roll = RollState::new();
        roll.apply_commands_with_clock(
            &[RollCommand::SequenceRoll { on: true }],
            &mut clock,
            &snapshot,
        );

        let rolled = clock.process_chunk_with_roll(
            30_000,
            &snapshot,
            &state,
            Some(&mut roll.window_start),
            Timebase::Sixteenth.step_beats(16),
        );
        assert_eq!(rolled.first().map(|trigger| trigger.step), Some(2));
        assert!(rolled.len() >= 5, "one-step windows must retrigger on every wrap");
        assert!(rolled.iter().all(|trigger| trigger.step == 2));

        roll.apply_commands_with_clock(
            &[RollCommand::SequenceRoll { on: false }],
            &mut clock,
            &snapshot,
        );
        let resumed = clock.process_chunk_with_roll(
            10_000,
            &snapshot,
            &state,
            Some(&mut roll.window_start),
            Timebase::Sixteenth.step_beats(16),
        );
        assert_eq!(resumed.first().map(|trigger| trigger.step), Some(3));
        assert!(resumed.iter().any(|trigger| trigger.step == 4));
    }

/// The bug this pins: a song row schedules from a snapshot prebuilt at
/// preflight. A slot overridden after that preflight lives only in live state,
/// so scheduling the row's frozen `scene_slots` pushed an EMPTY store at the
/// generator runtime every chunk and every shipped tick fell back to its
/// declaration default — the override looked inert with no error anywhere.
#[test]
fn a_prebuilt_chunk_reads_live_scene_slots_not_its_preflight_copy() {
    use crate::sequencer::{SceneSlotStore, SequencerSnapshot};
    use std::sync::Arc;

    let overridden = {
        let mut slots = crate::sequencer::SceneSlotStore::default();
        slots
            .write_literal("ds-vel", crate::process::ProcessLiteral::Number(0.1))
            .expect("portable value");
        slots
    };
    let mut base = SequencerSnapshot::empty();
    base.transport.current_pattern = 0;
    base.scene_slot_table = Arc::new(vec![
        Arc::new(SceneSlotStore::default()),
        Arc::new(overridden.clone()),
    ]);

    // The row was preflighted before the write: it plays scene 1 and carries
    // an empty slot store.
    let mut row = SequencerSnapshot::empty();
    row.transport.current_pattern = 1;
    assert_eq!(row.scene_slots.get("ds-vel"), None);

    assert_eq!(
        super::lookahead::scene_slots_for_chunk(&base, &row).get("ds-vel"),
        Some(&crate::process::ProcessLiteral::Number(0.1)),
        "a prebuilt chunk must resolve its scene against live state"
    );

    // The chunk still chooses WHICH scene plays: scene 0 has no override.
    let mut other_row = SequencerSnapshot::empty();
    other_row.transport.current_pattern = 0;
    assert_eq!(
        super::lookahead::scene_slots_for_chunk(&base, &other_row).get("ds-vel"),
        None
    );

    // A scene index the live table no longer has falls back to the frozen copy
    // rather than silently dropping every override.
    let mut deleted_scene = SequencerSnapshot::empty();
    deleted_scene.transport.current_pattern = 9;
    deleted_scene.scene_slots = overridden;
    assert_eq!(
        super::lookahead::scene_slots_for_chunk(&base, &deleted_scene).get("ds-vel"),
        Some(&crate::process::ProcessLiteral::Number(0.1))
    );
}


/// A scene switch mid-playback must be audible to a scratch generator without
/// stopping the transport: the chunk selects the scene, and the shipped tick
/// resolves its `defscene` slots against that scene's live overrides.
#[test]
fn scratch_generator_follows_a_mid_playback_scene_switch() {
    use crate::sequencer::{SceneSlotStore, SequencerSnapshot};
    use std::sync::Arc;
    run_with_scheduler_stack(|| {
        let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
        state.toggle_play();
        let source = r#"
(defscene ds-pattern '(1 0 0 0 1 0 0 0 1 0 0 0 1 0 0 0))
(defscene ds-vel 0.9)
(def-sequencer "defscene-probe"
  :resolution :16
  :tick
  (if (= 1 (nth ds-pattern (mod (gen-tick) 16)))
    (seq-emit :track 0 :vel ds-vel)
    nil))
"#;
        let scratch_runtime =
            super::lookahead::build_scheduler_scratch_runtime(Arc::clone(&state), source, false)
                .0.expect("scratch runtime for the generator source");
        let generator_defs = scratch_runtime.sequencer_defs();
        let mut scratch_runtime = Some(scratch_runtime);

        let published = state.publish_scheduler_snapshot();
        let overridden = {
            let mut slots = crate::sequencer::SceneSlotStore::default();
            slots
                .write_literal("ds-vel", crate::process::ProcessLiteral::Number(0.1))
                .expect("portable value");
            slots
        };
        // Scene 0 overrides the velocity; scene 1 falls back to the declaration.
        let table = Arc::new(vec![Arc::new(overridden), Arc::new(SceneSlotStore::default())]);

        // One scheduler state across both chunks: the transport never stops.
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        scheduler
            .generator_runtime
            .sync_definitions(&generator_defs, 0.0);
        let mut scheduled_until_sample = 0u64;
        let mut rendered = 0u64;

        let mut velocities_for_scene = |scene: usize| -> Vec<f32> {
            let mut snapshot: SequencerSnapshot = (*published).clone();
            snapshot.transport.current_pattern = scene;
            snapshot.scene_slot_table = Arc::clone(&table);
            let snapshot = Arc::new(snapshot);
            let queue = ScheduledEventQueue::<64>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let samples_per_quarter = 48_000.0 * 60.0 / snapshot.transport.bpm as f64;
            let result = schedule_playing_lookahead(
                &mut scheduler,
                &state,
                &snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                rendered,
                48_000,
                24_000,
                12_000,
                samples_per_quarter,
                scheduled_until_sample,
                false,
                false,
            );
            scheduled_until_sample = result.scheduled_until_sample;
            rendered += 48_000;
            let mut velocities = Vec::new();
            while let Some(event) = queue.pop_owned() {
                if let ScheduledEventKind::NetworkTrigger { resolved, .. } = &event.kind {
                    velocities.push(resolved.velocity);
                }
            }
            velocities
        };

        let scene_0 = velocities_for_scene(0);
        assert!(
            !scene_0.is_empty() && scene_0.iter().all(|velocity| (velocity - 0.1).abs() < 1e-6),
            "scene 0 must play its override: {scene_0:?}"
        );
        let scene_1 = velocities_for_scene(1);
        assert!(
            !scene_1.is_empty() && scene_1.iter().all(|velocity| (velocity - 0.9).abs() < 1e-6),
            "the switch must be audible without restarting the transport: {scene_1:?}"
        );
    });
}

#[test]
fn scheduler_process_param_lookup_aliases_pre_namespacing_names(
) {
    let dgen_param = |name: &str, display_name: &str, group: &str, cell_id: usize| {
        crate::lisp_host::DGenParam {
            name: name.to_string(),
            display_name: display_name.to_string(),
            cell_id,
            cell_span: 1,
            default: 0.0,
            min: 0.0,
            max: 1.0,
            unit: None,
            hidden: false,
            group: Some(group.to_string()),
            env: None,
            role: Some("attack".to_string()),
            options: None,
        }
    };
    let descriptor = EffectDescriptor::from_lisp_manifest(
        "namespaced",
        &[
            dgen_param("filter.cutoff", "cutoff", "filter", 0),
            dgen_param("op1.index", "index", "op1", 1),
            dgen_param("op2.index", "index", "op2", 2),
        ],
        0,
        1,
        None,
    );
    let lookup = |name: &str| {
        crate::scheduler::process::process_param_index_by_tag_or_name(&descriptor, name)
    };

    // Canonical id.
    assert_eq!(lookup("filter.cutoff"), Some(0));
    // Pre-namespacing declared name, unique across groups.
    assert_eq!(lookup("cutoff"), Some(0));
    // Ambiguous across groups: resolves to nothing rather than an arbitrary group.
    assert_eq!(lookup("index"), None);
    // Legacy `:tag`/`@role` references keep their first-match behavior.
    assert_eq!(lookup(":attack"), Some(0));
}

#[test]
fn scene_transpose_follows_live_scene_values_without_a_scratch_runtime() {
    run_with_scheduler_stack(|| {
        use crate::sequencer::{SceneSlotStore, SCENE_TRANSPOSE_SLOT};
        let state = Arc::new(SequencerState::new(2,
            vec![default_empty_effect_chain(), default_empty_effect_chain()]));
        state.pattern.track_params[1].set_global_transpose(false);
        for track in 0..2 {
            for step in 0..16 {
                state.toggle_step_and_clear_plocks(track, step);
                state.set_step_param(track, step, StepParam::Transpose, 7.0);
            }
        }
        state.toggle_play();
        let published = state.publish_scheduler_snapshot();
        let mut scheduler = SchedulerLookaheadState::new(48_000);
        let mut scheduled_until = 0;
        // Two scenes, then a live write to scene 1, then reset. Keep the same
        // scheduler running; deliberately leave the snapshot's frozen slots empty.
        for (scene, semitones) in [(0, -9.0), (1, 12.0), (1, -5.0), (0, 0.0)] {
            let mut slots = crate::sequencer::SceneSlotStore::default();
            slots.write_literal(SCENE_TRANSPOSE_SLOT,
                crate::process::ProcessLiteral::Number(semitones)).unwrap();
            let mut snapshot = (*published).clone();
            snapshot.transport.current_pattern = scene;
            let mut table = vec![Arc::new(SceneSlotStore::default()); 2];
            table[scene] = Arc::new(slots);
            snapshot.scene_slot_table = Arc::new(table);
            let snapshot = Arc::new(snapshot);
            let queue = ScheduledEventQueue::<128>::new();
            let live = std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let result = schedule_playing_lookahead(
                &mut scheduler, &state, &snapshot, &queue, &mut None, &live,
                snapshot.transport.pattern_epoch, scheduled_until, 24_000, 24_000,
                6_000, 24_000.0, scheduled_until, false, false);
            scheduled_until = result.scheduled_until_sample;
            let events = observed_triggers(&queue);
            for track in 0..2 {
                let notes: Vec<_> = events.iter().filter(|event| event.track == track).collect();
                assert!(!notes.is_empty());
                let expected = 7.0 + if track == 0 { semitones as f32 } else { 0.0 };
                assert!(notes.iter().all(|event| event.transpose == expected), "{notes:?}");
            }
            assert_eq!(state.pattern.step_data[0].get(0, StepParam::Transpose), 7.0);
        }
    });
}

    #[test]
    fn scheduler_driver_matches_song_trace_without_wall_clock_pacing() {
        run_with_scheduler_stack(|| {
            let run = |live: bool, horizon_size: u64| {
                let (state, override_id) = song_mode_fixture();
                song_mode_commit(&state, vec![
                    song_mode_row(0, 0.0, 0, Vec::new()),
                    song_mode_row(1, 0.50037, 1, vec![(0, override_id.0)]),
                    song_mode_row(2, 1.00314, 2, Vec::new()),
                ], 2.00271, false);
                state.transport.playing.store(true, Ordering::Relaxed);
                let song = state.preflight_runtime_song().unwrap();
                state.publish_scheduler_snapshot();
                state.song_playback().send_command(crate::sequencer::SongPlaybackCommand::Start {
                    song, start_beat: 0.0, open_ended: false,
                }).unwrap();
                let queue = Arc::new(ScheduledEventQueue::<4096>::new());
                let mut driver = super::worker::SchedulerDriver::new(
                    state.clone(), 48_000, 512, queue.clone(),
                );
                let (_tx, rx) = std::sync::mpsc::channel();
                let mut trace = Vec::new();
                let end = (2.00271_f64 * 24_000.0).ceil() as u64;
                let mut rendered = 0;
                while rendered < end {
                    let horizon = (rendered + horizon_size).min(end);
                    let input = if live {
                        super::worker::SchedulerInput::Live { keyboard: &rx, clock: &Instant::now }
                    } else { super::worker::SchedulerInput::Offline };
                    let advanced = driver.advance(rendered, horizon, input);
                    assert_eq!(advanced.scheduled_until_sample, horizon);
                    assert_eq!(advanced.queue_rejections, 0);
                    trace.extend(observed_triggers(&queue));
                    rendered = horizon;
                }
                assert!(trace.iter().all(|event| event.sample_time < end));
                (trace, song_row_applied(&state.drain_song_playback_notices()))
            };
            let (expected, expected_rows) = run(true, 2048);
            assert!(!expected.is_empty());
            assert_eq!(expected_rows.len(), 3);
            for horizon in [127, 512, 16_000] {
                let (events, rows) = run(false, horizon);
                assert_eq!(events, expected, "horizon={horizon}");
                assert_eq!(rows, expected_rows, "horizon={horizon}");
            }
        });
    }

    #[test]
    fn scheduler_driver_horizon_excludes_event_at_range_end() {
        run_with_scheduler_stack(|| {
            let (state, _) = song_mode_fixture();
            song_mode_commit(&state, vec![song_mode_row(0, 0.0, 0, Vec::new())], 4.0, false);
            state.transport.playing.store(true, Ordering::Relaxed);
            let song = state.preflight_runtime_song().unwrap();
            state.publish_scheduler_snapshot();
            state.song_playback().send_command(crate::sequencer::SongPlaybackCommand::Start {
                song, start_beat: 0.0, open_ended: false,
            }).unwrap();
            let queue = Arc::new(ScheduledEventQueue::<4096>::new());
            let mut driver = super::worker::SchedulerDriver::new(state, 48_000, 512, queue.clone());
            let advanced = driver.advance(0, 6000, super::worker::SchedulerInput::Offline);
            assert_eq!(advanced.scheduled_until_sample, 6000);
            let events = observed_triggers(&queue);
            assert!(events.iter().any(|event| event.sample_time == 0));
            assert!(events.iter().all(|event| event.sample_time < 6000));
            // The next sample admits the boundary step exactly once.
            let advanced = driver.advance(6000, 6001, super::worker::SchedulerInput::Offline);
            assert_eq!(advanced.scheduled_until_sample, 6001);
            let boundary = observed_triggers(&queue);
            assert_eq!(boundary.len(), 2);
            assert!(boundary.iter().all(|event| event.sample_time == 6000));
        });
    }

    #[test]
    fn scheduler_driver_process_only_republish_keeps_the_runtime() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(4);
            for step in 0..4 {
                state.pattern.patterns[0].set_step_active(step, true);
            }
            // A panel re-declaring a track's chain on every slider tick: the
            // UI VM republishes process authoring, nothing else.
            let mut ui = lisp_host::scratch_runtime_with_fallbacks(Arc::clone(&state), 0, 0);
            ui.eval(
                r#"
                (def-process shift-test
                  :target (step-param :transpose)
                  :in ((by :float -24 24 :default 0))
                  :run (target-add! (in :by)))
                "#,
            )
            .expect("define process");
            let declare = |ui: &mut lisp_host::ScratchControlRuntime, by: i32| {
                ui.eval(&format!("(processes :track 0 (shift-test :by {by}))"))
                    .expect("declare chain");
                state.publish_process_authoring(
                    ui.process_authoring_snapshot().to_published().expect("publishable"),
                );
                state.publish_scheduler_snapshot();
            };
            state.transport.playing.store(true, Ordering::Relaxed);
            declare(&mut ui, 3);

            let queue = Arc::new(ScheduledEventQueue::<4096>::new());
            let mut driver =
                super::worker::SchedulerDriver::new(state.clone(), 48_000, 512, queue.clone());
            let input = super::worker::SchedulerInput::Offline;
            driver.advance(0, 24_000, input);
            let first = observed_triggers(&queue);
            assert!(!first.is_empty());
            assert!(first.iter().all(|event| event.transpose == 3.0), "{first:?}");
            assert_eq!(driver.scratch_runtime_builds, 1);

            for (pass, by) in [5, -2, 7].into_iter().enumerate() {
                declare(&mut ui, by);
                let start = 24_000 * (pass as u64 + 1);
                driver.advance(start, start + 24_000, input);
                let events = observed_triggers(&queue);
                assert!(!events.is_empty());
                assert!(
                    events.iter().all(|event| event.transpose == by as f32),
                    "by={by}: {events:?}"
                );
            }
            assert_eq!(
                driver.scratch_runtime_builds, 1,
                "a process-only republish must not rebuild the scheduler VM"
            );

            // An identical republish is not a change at all.
            let version = state.published_process_authoring_version();
            state.publish_process_authoring(
                ui.process_authoring_snapshot().to_published().expect("publishable"),
            );
            assert_eq!(state.published_process_authoring_version(), version);
        });
    }

    #[test]
    fn track_step_process_state_survives_between_steps() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(4);
            for step in 0..4 {
                state.pattern.patterns[0].set_step_active(step, true);
            }
            // `(processes :track …)` gives the slot the authored instance's
            // runtime id; the run's `:state` must still reach the next step.
            let mut ui = lisp_host::scratch_runtime_with_fallbacks(Arc::clone(&state), 0, 0);
            ui.eval(
                r#"
                (def-process count-up
                  :target (step-param :transpose)
                  :state ((n 0))
                  :run (do (set! n (+ n 1)) (target-set! n)))
                (processes :track 0 (count-up))
                "#,
            )
            .expect("declare counting process");
            state.publish_process_authoring(
                ui.process_authoring_snapshot().to_published().expect("publishable"),
            );
            state.transport.playing.store(true, Ordering::Relaxed);
            state.publish_scheduler_snapshot();
            let queue = Arc::new(ScheduledEventQueue::<4096>::new());
            let mut driver =
                super::worker::SchedulerDriver::new(state.clone(), 48_000, 512, queue.clone());
            // Four 16ths at 120 bpm: one cycle in 24_000 samples.
            driver.advance(0, 24_000, super::worker::SchedulerInput::Offline);
            let transposes: Vec<f32> =
                observed_triggers(&queue).iter().map(|event| event.transpose).collect();
            assert_eq!(transposes, vec![1.0, 2.0, 3.0, 4.0]);
        });
    }

    #[test]
    fn scheduler_driver_preserves_live_roll_start_hold_with_an_injected_clock() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.toggle_step_and_clear_plocks(0, 0);
            state.transport.roll_mode.store(true, Ordering::Relaxed);
            state.toggle_play();
            state.publish_scheduler_snapshot();
            let queue = Arc::new(ScheduledEventQueue::<4096>::new());
            let mut driver = super::worker::SchedulerDriver::new(state, 48_000, 512, queue.clone());
            let (_tx, rx) = std::sync::mpsc::channel();
            let start = Instant::now();
            for elapsed in [0, 49, 50] {
                let clock = || start + Duration::from_millis(elapsed);
                let advanced = driver.advance(0, 512, super::worker::SchedulerInput::Live {
                    keyboard: &rx, clock: &clock,
                });
                assert_eq!(advanced.scheduled_until_sample, if elapsed < 50 { 0 } else { 512 });
                assert_eq!(advanced.queue_rejections, 0);
            }
            let events = observed_triggers(&queue);
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].sample_time, 0);
        });
    }

    #[test]
    fn scheduler_driver_preserves_only_roll_holds_pressed_after_stop() {
        run_with_scheduler_stack(|| {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.pattern.track_params[0].set_num_steps(4);
            for step in 0..4 {
                state.pattern.patterns[0].set_step_active(step, true);
                state.pattern.step_data[0].set(step, StepParam::Transpose, step as f32);
            }
            state.start_playback();
            state.publish_scheduler_snapshot();
            let queue = Arc::new(ScheduledEventQueue::<4096>::new());
            let mut driver = super::worker::SchedulerDriver::new(state.clone(), 48_000, 512, queue.clone());
            let input = super::worker::SchedulerInput::Offline;
            driver.advance(0, 24_000, input);
            observed_triggers(&queue);

            state.stop_playback();
            state.set_sequence_roll_held(crate::sequencer::SequenceRollSource::MidiNote {
                port: 0, channel: 0, note: 27,
            }, true);
            // Stop and the fresh MIDI press arrive in the same scheduler
            // batch. The stopped transition must not discard the new hold.
            driver.advance(24_000, 24_512, input);
            observed_triggers(&queue);
            state.start_playback();
            driver.advance(24_512, 48_512, input);
            let rolled = observed_triggers(&queue);
            assert!(rolled.len() >= 4, "rolled hits: {rolled:?}");
            assert!(rolled.iter().all(|event| event.transpose == rolled[0].transpose));

            // Another Stop cancels that hold. Even an immediate restart must
            // restore the normal sequence through the ordered ClearAll.
            state.stop_playback();
            state.start_playback();
            driver.advance(48_512, 72_512, input);
            let normal = observed_triggers(&queue);
            assert!(normal.iter().any(|event| event.transpose != normal[0].transpose),
                "a cleared roll must return to different authored notes: {normal:?}");
            assert!(!state.transport.sequence_rolling.load(Ordering::Acquire));
        });
    }

    #[test]
    fn snapshot_clock_bar_and_playhead_boundaries_are_chunk_invariant() {
        for chunk in [1, 127, 512, 5760, 92160] {
            let state = SequencerState::new(0, vec![]);
            state.transport.bpm.store(125, Ordering::Relaxed);
            state.toggle_play();
            let snapshot = state.latest_scheduler_snapshot();
            let mut clock = SnapshotSequencerClock::new(48_000);
            // At this tempo every bar is exactly 180 production-size chunks.
            for bar in 0..3 {
                state.transport.pending_mod_resync.store(true, Ordering::Relaxed);
                let end = (bar + 1) * 92160;
                let mut frame = bar * 92160 + usize::from(bar > 0);
                while frame < end {
                    let frames = chunk.min(end - frame);
                    clock.process_chunk(frames, &snapshot, &state);
                    frame += frames;
                }
                assert_eq!(state.transport.mod_reset_counter.load(Ordering::Relaxed), bar as u32);
                clock.process_chunk(1, &snapshot, &state);
                assert_eq!(state.transport.mod_reset_counter.load(Ordering::Relaxed), bar as u32 + 1,
                    "bar boundary lost for chunk size {chunk}");
                assert_eq!(state.transport.playhead.load(Ordering::Relaxed), (bar as u32 + 1) * 16);
            }
        }
    }

    #[test]
    fn snapshot_clock_seek_does_not_resync_but_next_bar_does() {
        let state = SequencerState::new(0, vec![]);
        state.transport.bpm.store(125, Ordering::Relaxed);
        state.toggle_play();
        let snapshot = state.latest_scheduler_snapshot();
        let mut clock = SnapshotSequencerClock::new(48_000);
        clock.process_chunk(1, &snapshot, &state);
        state.transport.pending_mod_resync.store(true, Ordering::Relaxed);
        clock.seek_beats(8.0);
        clock.process_chunk(92160, &snapshot, &state);
        assert_eq!(state.transport.mod_reset_counter.load(Ordering::Relaxed), 0);
        clock.process_chunk(1, &snapshot, &state);
        assert_eq!(state.transport.mod_reset_counter.load(Ordering::Relaxed), 1);
        assert_eq!(state.transport.playhead.load(Ordering::Relaxed), 48);
    }

    /// Rack grooves applied at every trig site (docs/rack-groove-spec.md
    /// §Application, bead eseq-groove.2).
    mod rack_groove {
        use super::*;
        use crate::groove::{
            groove_offset_samples, mpc_swing_groove, GrooveRow, GrooveSlot, TrackGrooveSnapshot,
        };
        use crate::scheduler::{
            enqueue_due_process_emissions, grooved_or_swung_network_sample_time, grooved_velocity,
            step_trigger_sample_time,
        };

        const SAMPLE_RATE: u32 = 48_000;

        /// A graph's state at `beat`, without its events stamps (identities
        /// two runs never share, not state).
        fn graph_state_at(
            graph: &crate::graph::GraphRuntime,
            beat: f64,
        ) -> crate::graph::GraphVisualizationSnapshot {
            crate::graph::GraphVisualizationSnapshot {
                history_stamp: 0,
                node_events_stamp: 0,
                ..graph.visualization_snapshot_at(beat)
            }
        }

        fn groove(period: f64, resolution: f64, offsets: &[f32]) -> TrackGrooveSnapshot {
            TrackGrooveSnapshot {
                period_beats: period,
                resolution_beats: resolution,
                row: Arc::new(GrooveRow {
                    slots: offsets
                        .iter()
                        .map(|&offset| GrooveSlot { offset, ..GrooveSlot::default() })
                        .collect(),
                }),
                timing_amount: 1.0,
                velocity_amount: 0.0,
                random_amount: 0.0,
                pad_note: 0,
            }
        }

        /// An MPC swing (the factory library's `mpc-swing-<pct>-<16th|8th>`).
        fn mpc(percent: u32, resolution_beats: f64) -> TrackGrooveSnapshot {
            let groove = mpc_swing_groove(percent, resolution_beats);
            TrackGrooveSnapshot {
                period_beats: groove.period_beats,
                resolution_beats: groove.resolution_beats,
                row: Arc::new(groove.shared_row.clone()),
                timing_amount: 1.0,
                velocity_amount: 0.0,
                random_amount: 0.0,
                pad_note: 0,
            }
        }

        /// A one-bar hat pocket at 16ths: every slot late by a different
        /// amount (all > 0 so every hit visibly moves, all < 0.5 slot).
        const HAT_POCKET: [f32; 16] = [
            0.05, 0.30, 0.10, 0.25, 0.08, 0.35, 0.15, 0.20, 0.06, 0.32, 0.12, 0.28, 0.09, 0.40,
            0.18, 0.22,
        ];

        fn samples_per_quarter(snapshot: &crate::sequencer::SequencerSnapshot) -> f64 {
            SAMPLE_RATE as f64 * 60.0 / snapshot.transport.bpm as f64
        }

        /// Drives the production lookahead from sample 0 over `samples`,
        /// with any published graph sequencers reconciled, and returns every
        /// trigger it enqueued.
        fn run_lookahead(
            state: &Arc<SequencerState>,
            snapshot: &crate::sequencer::SequencerSnapshot,
            samples: u64,
        ) -> Vec<ObservedTrigger> {
            observed_triggers(&lookahead_queue(state, snapshot, samples, 6_000))
        }

        /// The production lookahead from sample 0 over `samples` with a
        /// FRESH scheduler state (as an offline render/bounce starts), in
        /// scheduler blocks of `block_size`; returns the filled queue.
        fn lookahead_queue(
            state: &Arc<SequencerState>,
            snapshot: &crate::sequencer::SequencerSnapshot,
            samples: u64,
            block_size: usize,
        ) -> ScheduledEventQueue<512> {
            let (mut scheduler, mut scratch_runtime) = fresh_scheduler(state, snapshot);
            let queue = ScheduledEventQueue::<512>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            schedule_playing_lookahead(
                &mut scheduler,
                state,
                snapshot,
                &queue,
                &mut scratch_runtime,
                &live_midi_fx_tracks,
                snapshot.transport.pattern_epoch,
                0,
                samples,
                SAMPLE_RATE,
                block_size,
                samples_per_quarter(snapshot),
                0,
                false,
                false,
            );
            queue
        }

        /// A FRESH scheduler state (as an offline render/bounce starts) with
        /// any published graph sequencers reconciled, plus a scheduler-side
        /// scratch runtime with the MIDI FX library loaded.
        fn fresh_scheduler(
            state: &Arc<SequencerState>,
            snapshot: &crate::sequencer::SequencerSnapshot,
        ) -> (SchedulerLookaheadState, Option<lisp_host::ScratchControlRuntime>) {
            let mut scheduler = SchedulerLookaheadState::new(SAMPLE_RATE);
            let manifests = state
                .published_sequencers()
                .into_iter()
                .filter_map(|seq| seq.graph)
                .collect::<Vec<_>>();
            reconcile_graph_runtimes(
                manifests,
                &snapshot.graph_overrides,
                &[],
                &mut scheduler.graph_runtimes,
                &mut scheduler.graph_manifests,
                scheduler.clock.total_beats,
            );
            let mut scratch = lisp_host::scratch_runtime_with_fallbacks(Arc::clone(state), 0, 0);
            scratch
                .eval(&lisp_host::load_midi_fx_library_source())
                .expect("load MIDI FX library");
            (scheduler, Some(scratch))
        }

        /// Every enqueued trigger as `(track, sample, velocity bits)`, in
        /// queue order: what an offline render of these trigs would play.
        fn trig_velocities<const CAP: usize>(
            queue: &ScheduledEventQueue<CAP>,
        ) -> Vec<(usize, u64, u32)> {
            let mut out = Vec::new();
            while let Some(event) = queue.pop_owned() {
                match &event.kind {
                    ScheduledEventKind::ResolvedTrigger { track, resolved, .. }
                    | ScheduledEventKind::NetworkTrigger { track, resolved, .. } => {
                        out.push((*track, event.sample_time, resolved.velocity.to_bits()))
                    }
                    _ => {}
                }
            }
            out
        }

        fn step_times(events: &[ObservedTrigger], track: usize) -> Vec<u64> {
            events
                .iter()
                .filter(|e| e.kind == ScheduledTriggerKind::Step && e.track == track)
                .map(|e| e.sample_time)
                .collect()
        }

        /// No groove anywhere (an empty table, or explicit `None` for every
        /// track as a rack with no active groove publishes) schedules exactly
        /// what the scheduler scheduled before grooves: swing, per-step swing
        /// overrides and step Delay all unchanged.
        #[test]
        fn no_groove_schedules_bit_identically() {
            run_with_scheduler_stack(|| {
                let state = Arc::new(SequencerState::new(2, vec![
                    default_empty_effect_chain(),
                    default_empty_effect_chain(),
                ]));
                state.toggle_play();
                for step in 0..16 {
                    state.toggle_step_and_clear_plocks(0, step);
                }
                state.set_step_param(0, 5, StepParam::Delay, 0.5);
                state.pattern.track_params[0].set_swing(66.0);
                state.pattern.track_params[0].set_swing_resolution(SwingResolution::Sixteenth);
                let base = state.publish_scheduler_snapshot();
                let mut snapshot = (*base).clone();
                Arc::make_mut(&mut snapshot.tracks[0]).steps[2].swing_override = Some(75.0);
                assert!(snapshot.track_grooves.is_empty());
                let spq = samples_per_quarter(&snapshot);
                let before = run_lookahead(&state, &snapshot, (spq * 4.0) as u64);

                state.set_track_grooves(vec![None, None]);
                let mut with_empty_table = (*state.latest_scheduler_snapshot()).clone();
                assert_eq!(with_empty_table.track_grooves.len(), 2);
                Arc::make_mut(&mut with_empty_table.tracks[0]).steps[2].swing_override = Some(75.0);
                let after = run_lookahead(&state, &with_empty_table, (spq * 4.0) as u64);

                assert_eq!(before, after);
                // Sanity: the swing and Delay really are in there.
                let step = spq / 4.0;
                let times = step_times(&before, 0);
                assert_eq!(times.len(), 16);
                let swing = |pct: f64| (((pct / 100.0) - 0.5) * 2.0 * step).round() as u64;
                assert_eq!(times[1], step as u64 + swing(66.0));
                assert_eq!(times[2], 2 * step as u64, "step 2 is an even bucket");
                assert_eq!(times[5], 5 * step as u64 + (step * 0.5).round() as u64 + swing(66.0));
            });
        }

        /// The state mirror republishes the scheduler snapshot only when the
        /// table changes (the topology funnel calls it on every group edit).
        #[test]
        fn set_track_grooves_publishes_only_on_change() {
            let state = SequencerState::new(2, vec![
                default_empty_effect_chain(),
                default_empty_effect_chain(),
            ]);
            let table = vec![None, Some(mpc(58, 0.5))];
            state.set_track_grooves(table.clone());
            let published = state.latest_scheduler_snapshot();
            assert_eq!(*published.track_grooves, table);
            assert!(published.track_groove(0).is_none());
            assert!(published.track_groove(1).is_some());
            assert!(published.track_groove(7).is_none(), "past the table: no groove");
            state.set_track_grooves(table.clone());
            assert!(
                Arc::ptr_eq(&published, &state.latest_scheduler_snapshot()),
                "an unchanged table does not republish"
            );
            state.set_track_grooves(vec![None, None]);
            assert!(state.latest_scheduler_snapshot().track_groove(1).is_none());
        }

        /// Site 1: a grooved member's step trigs take the groove offset of
        /// their transport slot INSTEAD of track swing and per-step swing
        /// overrides; step Delay still adds on top.
        #[test]
        fn grooved_step_trigs_replace_swing_and_keep_step_delay() {
            run_with_scheduler_stack(|| {
                let state = Arc::new(SequencerState::new(2, vec![
                    default_empty_effect_chain(),
                    default_empty_effect_chain(),
                ]));
                state.toggle_play();
                for step in 0..16 {
                    state.toggle_step_and_clear_plocks(0, step);
                    state.toggle_step_and_clear_plocks(1, step);
                }
                state.set_step_param(0, 5, StepParam::Delay, 0.5);
                for track in 0..2 {
                    state.pattern.track_params[track].set_swing(75.0);
                }
                state.set_track_grooves(vec![Some(groove(4.0, 0.25, &HAT_POCKET)), None]);
                let mut snapshot = (*state.latest_scheduler_snapshot()).clone();
                Arc::make_mut(&mut snapshot.tracks[0]).steps[3].swing_override = Some(60.0);
                let spq = samples_per_quarter(&snapshot);
                let step = spq / 4.0;
                let events = run_lookahead(&state, &snapshot, (spq * 4.0) as u64);

                let grooved = step_times(&events, 0);
                assert_eq!(grooved.len(), 16);
                for (index, time) in grooved.iter().enumerate() {
                    let pocket = (HAT_POCKET[index] as f64 * 0.25 * spq).round() as u64;
                    let delay = if index == 5 { (step * 0.5).round() as u64 } else { 0 };
                    assert_eq!(
                        *time,
                        (index as f64 * step) as u64 + delay + pocket,
                        "step {index}: groove replaces swing, Delay adds"
                    );
                }
                // The un-grooved track in the same run still swings.
                let swung = step_times(&events, 1);
                assert_eq!(swung[1], step as u64 + (0.5 * step).round() as u64);
                assert_eq!(swung[2], 2 * step as u64);
            });
        }

        /// Three tracks: track 0 (kick) on the beats seeds a variable-reset
        /// graph whose fires route to track 1 (hat), which also plays every
        /// 16th from its own steps. `grooves` (when given) is the published
        /// per-track groove table.
        fn variable_reset_rack_fixture(
            grooves: Option<Vec<Option<TrackGrooveSnapshot>>>,
        ) -> (
            Arc<SequencerState>,
            Arc<crate::sequencer::SequencerSnapshot>,
        ) {
            let state = Arc::new(SequencerState::new(
                3,
                (0..3).map(|_| default_empty_effect_chain()).collect(),
            ));
            state.toggle_play();
            // Track 0 (kick) seeds the graph on the beats; track 1 (hat)
            // plays every 16th from its own steps.
            for step in [0usize, 4, 8, 12] {
                state.toggle_step_and_clear_plocks(0, step);
            }
            for step in 0..16 {
                state.toggle_step_and_clear_plocks(1, step);
            }
            publish_test_graph_sequencer(Arc::clone(&state), VARIABLE_RESET_SOURCE);
            let published = state
                .published_sequencers()
                .into_iter()
                .find(|seq| seq.name == "variable-reset")
                .expect("published graph");
            let manifest = published.graph.as_ref().expect("graph manifest");
            let edge_group = crate::graph::edge_set_group_id(&manifest.edge_sets[0]);
            let intrinsic = |instance: usize, seed: Option<ProjectGraphSeedFrom>| {
                ProjectGraphNodeIntrinsicOverride {
                    group: "nrn".to_string(),
                    instance,
                    resolution: None,
                    delay_steps: None,
                    quantize: None,
                    route: Some(ProjectGraphRouteOverride::Track(1)),
                    route_variant: None,
                    seed_from: seed,
                    seed_on_reset: None,
                    duration: None,
                    swing: None,
                    neural_group: None,
                    process_chain: None,
                }
            };
            state
                .edit_current_graph_overrides(|graphs| {
                    graphs.push(ProjectGraphOverrides {
                        sequencer_id: published.id,
                        sequencer_name: published.name.clone(),
                        owner_rack: None,
                        node_intrinsics: vec![
                            intrinsic(0, Some(ProjectGraphSeedFrom::Tracks(vec![0]))),
                            intrinsic(1, None),
                        ],
                        node_params: Vec::new(),
                        edge_params: vec![ProjectGraphEdgeParamOverride {
                            group: edge_group,
                            from: 0,
                            to: 1,
                            param: "weight".to_string(),
                            value: 1.0,
                        }],
                        reset_every_beats: None,
                        max_poly: None,
                        max_poly_selection: None,
                        node_count: None,
                        group_gain: None,
                        group_coupling: None,
                        group_trace_decay: None,
                        group_coupling_scale: None,
                        group_excite_floor: None,
                    });
                    Ok(())
                })
                .expect("install graph overrides");
            if let Some(grooves) = grooves {
                state.set_track_grooves(grooves);
            }
            let snapshot = state.publish_scheduler_snapshot();
            (state, snapshot)
        }

        /// Acceptance: a grooved rack moves step trigs and variable-reset
        /// emissions by the same number of samples for the same pad and
        /// position, and the groove is what moved them (without it, the
        /// graph's hits sit on the grid).
        #[test]
        fn grooved_rack_delays_step_trigs_and_variable_reset_emissions_identically() {
            fn run(grooved: bool) -> (f64, Vec<ObservedTrigger>) {
                // One rack: kick plays the shared (straight) row, the hat its
                // own pocket.
                let (state, snapshot) = variable_reset_rack_fixture(grooved.then(|| {
                    vec![
                        Some(groove(4.0, 0.25, &[0.0; 16])),
                        Some(groove(4.0, 0.25, &HAT_POCKET)),
                        None,
                    ]
                }));
                let spq = samples_per_quarter(&snapshot);
                (spq, run_lookahead(&state, &snapshot, (spq * 8.0) as u64))
            }

            run_with_scheduler_stack(|| {
                let (spq, straight) = run(false);
                let step = (spq / 4.0) as u64;
                let straight_network: Vec<u64> = straight
                    .iter()
                    .filter(|e| e.kind == ScheduledTriggerKind::Network && e.track == 1)
                    .map(|e| e.sample_time)
                    .collect();
                assert!(
                    straight_network.len() >= 4,
                    "the variable-reset graph fires on the hat: {straight_network:?}"
                );
                assert!(
                    straight_network.iter().all(|t| t % step == 0),
                    "ungrooved graph hits sit on the 16th grid: {straight_network:?}"
                );

                let (_, grooved) = run(true);
                let mut step_delay_at = std::collections::BTreeMap::new();
                for event in grooved
                    .iter()
                    .filter(|e| e.kind == ScheduledTriggerKind::Step && e.track == 1)
                {
                    let slot = event.sample_time / step;
                    step_delay_at.insert(slot, event.sample_time - slot * step);
                }
                let network: Vec<u64> = grooved
                    .iter()
                    .filter(|e| e.kind == ScheduledTriggerKind::Network && e.track == 1)
                    .map(|e| e.sample_time)
                    .collect();
                assert_eq!(network.len(), straight_network.len(), "the groove moves, never decides");
                for (grooved_time, straight_time) in network.iter().zip(&straight_network) {
                    let slot = straight_time / step;
                    let expected =
                        (HAT_POCKET[(slot % 16) as usize] as f64 * 0.25 * spq).round() as u64;
                    assert!(expected > 0);
                    assert_eq!(
                        grooved_time - straight_time,
                        expected,
                        "graph hit at 16th {slot} moves by the hat pocket"
                    );
                    assert_eq!(
                        step_delay_at.get(&slot),
                        Some(&expected),
                        "the hat's own step trig at 16th {slot} moves identically"
                    );
                }
                // The kick (straight shared row) seeds are unmoved.
                assert_eq!(
                    step_times(&grooved, 0),
                    step_times(&straight, 0),
                    "a zero row plays the grid"
                );
            });
        }

        /// Site 3: a legacy neural output aimed at a grooved member takes the
        /// groove instead of the target's track swing; an ungrooved target
        /// keeps today's swing.
        #[test]
        fn legacy_neural_outputs_take_the_groove_instead_of_track_swing() {
            let state = SequencerState::new(2, vec![
                default_empty_effect_chain(),
                default_empty_effect_chain(),
            ]);
            for track in 0..2 {
                state.pattern.track_params[track].set_swing(75.0);
                state.pattern.track_params[track].set_swing_resolution(SwingResolution::Sixteenth);
            }
            state.set_track_grooves(vec![None, Some(groove(1.0, 0.25, &[0.2, 0.0, 0.1, 0.0]))]);
            let snapshot = state.latest_scheduler_snapshot();
            let event = |track: usize| StepEvent {
                track,
                samples_per_step: 12_000.0,
                resolved: test_resolved_step(),
                chord: ScheduledChordData {
                    live_origins: [None; crate::audio::MAX_VOICES],
                    count: 0,
                    notes: [0.0; crate::audio::MAX_VOICES],
                    durations: [0.0; crate::audio::MAX_VOICES],
                    delays: [0.0; crate::audio::MAX_VOICES],
                    step_transpose: 0.0,
                },
                effect_params: Vec::new(),
                instrument_params: ScheduledInstrumentParams::new(),
                instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
                sampler_params: ScheduledSamplerParams::default(),
                rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
                rack_slot_params: Default::default(),
                source: EventSource::Network {
                    seed: Some((0, 0)),
                    neuron: 0,
                    instrument_fingerprint: 0,
                },
            };
            let at = |track: usize, sample: u64, beats: f64| {
                grooved_or_swung_network_sample_time(
                    &snapshot,
                    &event(track),
                    sample,
                    beats,
                    48_000.0,
                    crate::groove::GrooveFloor::at(0),
                )
                .expect("no resync: never dropped")
            };
            // Ungrooved: the target's swing, unchanged.
            assert_eq!(at(0, 12_000, 0.25), 18_000);
            assert_eq!(at(0, 24_000, 0.5), 24_000);
            assert_eq!(
                at(0, 12_000, 0.25),
                swung_network_sample_time(&snapshot, &event(0), 12_000, 0.25, 48_000.0)
            );
            // Grooved: slot 0 late by 0.2 of a 16th, the swung slot straight.
            assert_eq!(at(1, 0, 0.0), 2_400);
            assert_eq!(at(1, 12_000, 0.25), 12_000, "the groove replaces the 75% swing");
            assert_eq!(at(1, 24_000, 0.5), 25_200);
            // A beat derived from a rounded sample still reads its slot.
            assert_eq!(at(1, 24_000, 0.5 + 0.4 / 48_000.0), 25_200);
        }

        /// Site 4: process-scheduled steps aimed at a grooved member play
        /// through its groove, keyed on their straight beat; other tracks are
        /// untouched.
        #[test]
        fn process_emissions_to_a_rack_member_take_the_groove() {
            let state = Arc::new(SequencerState::new(2, vec![
                default_empty_effect_chain(),
                default_empty_effect_chain(),
            ]));
            state.set_track_grooves(vec![None, Some(groove(1.0, 0.25, &[0.0, 0.3, 0.0, 0.1]))]);
            let snapshot = state.latest_scheduler_snapshot();
            let spq = 24_000.0;
            let mut process_runtime = crate::process::ProcessRuntime::default();
            let step_event = |track: usize| crate::process::ProcessScheduledStepEvent {
                event: StepEvent {
                    track,
                    samples_per_step: 6_000.0,
                    resolved: test_resolved_step(),
                    chord: ScheduledChordData {
                        live_origins: [None; crate::audio::MAX_VOICES],
                        count: 0,
                        notes: [0.0; crate::audio::MAX_VOICES],
                        durations: [0.0; crate::audio::MAX_VOICES],
                        delays: [0.0; crate::audio::MAX_VOICES],
                        step_transpose: 0.0,
                    },
                    effect_params: Vec::new(),
                    instrument_params: ScheduledInstrumentParams::new(),
                    instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
                    sampler_params: ScheduledSamplerParams::default(),
                    rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
                    rack_slot_params: Default::default(),
                    source: EventSource::Step { track, step: 0, instrument_fingerprint: 0 },
                },
                midi_fx_params: Vec::new(),
            };
            for (beat, track) in [(0.25, 1usize), (0.75, 1), (0.25, 0), (1.5, 1)] {
                process_runtime.schedule_step_event_at(1, beat, step_event(track));
            }
            let queue = ScheduledEventQueue::<16>::new();
            let mut track_output_events = Vec::new();
            let mut scratch_runtime = None;
            let mut quantizer = MidiFxQuantizerState::default();
            assert!(enqueue_due_process_emissions(
                &queue,
                &snapshot,
                &mut track_output_events,
                &mut scratch_runtime,
                &mut quantizer,
                &mut process_runtime,
                0,
                0.0,
                0,
                2.0,
                spq,
                crate::groove::GrooveFloor::at(0),
                None,
                false,
            ));
            let mut times: Vec<(usize, u64)> = observed_triggers(&queue)
                .into_iter()
                .map(|e| (e.track, e.sample_time))
                .collect();
            times.sort();
            assert_eq!(
                times,
                vec![
                    (0, 6_000),
                    (1, 6_000 + 1_800),
                    (1, 18_000 + 600),
                    (1, 36_000),
                ],
                "slot 1 late 0.3, slot 3 late 0.1, slot 2 straight; track 0 ungrooved"
            );
        }

        /// Beat frame: the groove keys a step on its STRAIGHT transport beat,
        /// resolved through the same anchored projection that picks the step.
        /// With a bar-aligned song-row anchor (and a clip start offset that
        /// keeps the swing bucket parity), the MPC 16th built-in lands every
        /// step exactly where track swing at the same percentage does. With
        /// a mid-bar anchor the groove follows the transport bar, not the
        /// clip's own cycle (spec: "a groove is a pocket relative to the
        /// bar").
        #[test]
        fn anchored_song_steps_key_the_groove_on_the_transport_boundary() {
            let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
            state.toggle_play();
            for step in 0..16 {
                state.toggle_step_and_clear_plocks(0, step);
            }
            state.pattern.track_params[0].set_swing(62.0);
            state.pattern.track_params[0].set_swing_resolution(SwingResolution::Sixteenth);
            let swung = state.publish_scheduler_snapshot();
            let mut grooved = (*swung).clone();
            let mpc = mpc(62, 0.25);
            grooved.track_grooves = Arc::new(vec![Some(mpc.clone())]);
            let spq = samples_per_quarter(&swung);

            // (step, straight boundary sample, swing time, groove time, boundary beats)
            let run = |anchor_beat: f64, offset_steps: f64| {
                let mut clock = SnapshotSequencerClock::new(SAMPLE_RATE);
                clock.set_song_row_anchors(anchor_beat, &[offset_steps]);
                let mut rendered = 0_u64;
                let mut out = Vec::new();
                while clock.total_beats < anchor_beat + 8.0 {
                    let triggers = clock.process_chunk(512, &swung, &state);
                    for trigger in triggers {
                        let boundary = rendered + trigger.offset as u64;
                        out.push((
                            trigger.step,
                            boundary,
                            step_trigger_sample_time(
                                &swung, &trigger, boundary, SAMPLE_RATE, spq,
                                crate::groove::GrooveFloor::at(0),
                            )
                            .expect("never dropped"),
                            step_trigger_sample_time(
                                &grooved, &trigger, boundary, SAMPLE_RATE, spq,
                                crate::groove::GrooveFloor::at(0),
                            )
                            .expect("never dropped"),
                            trigger.boundary_beats,
                            trigger.absolute_beats,
                        ));
                    }
                    rendered += 512;
                }
                out
            };

            for (anchor, offset) in [(0.0, 0.0), (8.0, 0.0), (8.0, 4.0), (12.0, 2.0)] {
                let triggers = run(anchor, offset);
                assert!(triggers.len() >= 32, "two bars of 16ths");
                for (step, boundary, swing, groove, beats, absolute) in &triggers {
                    assert_eq!(
                        swing, groove,
                        "anchor {anchor} offset {offset}: step {step} at beat {beats}"
                    );
                    // The boundary beat is the exact grid beat, not the
                    // sample-quantized clock beat.
                    assert!((beats - (beats * 4.0).round() / 4.0).abs() < 1e-9, "{beats}");
                    assert!(absolute >= beats && absolute - beats < 1.0 / spq, "{absolute} {beats}");
                    let _ = boundary;
                }
                assert!(
                    triggers.iter().any(|(_, boundary, _, groove, _, _)| groove > boundary),
                    "the swing groove moved something"
                );
            }

            // Mid-bar anchor: the clip's step 0 starts on transport 16th 1
            // (an off-slot). Swing keys the bucket on the clip cycle, so step
            // 0 stays straight; the groove keys it on the transport bar, so
            // step 0 is the late one.
            let triggers = run(8.25, 0.0);
            let delay = (0.24 * 0.25 * spq).round() as u64;
            for (step, boundary, swing, groove, beats, _) in &triggers {
                let transport_slot = (beats / 0.25).round() as u64;
                let expected = if transport_slot % 2 == 1 { delay } else { 0 };
                assert_eq!(groove - boundary, expected, "step {step} at transport beat {beats}");
                let clip_bucket = *step as u64;
                let swing_expected = if clip_bucket % 2 == 1 { delay } else { 0 };
                assert_eq!(swing - boundary, swing_expected);
            }
            assert_eq!(groove_offset_samples(&mpc, 8.25, spq), delay as i64);
        }

        /// A groove row with per-slot accents and spreads (eseq-groove.5).
        fn accented(offsets: &[f32], velocity_scales: &[f32], spread: f32) -> TrackGrooveSnapshot {
            let mut g = groove(offsets.len() as f64 * 0.25, 0.25, offsets);
            for (index, slot) in Arc::make_mut(&mut g.row).slots.iter_mut().enumerate() {
                slot.velocity_scale = velocity_scales[index];
                slot.spread = spread;
            }
            g
        }

        /// Two tracks, every 16th active on both, every step at velocity
        /// 0.5; track 0 plays through `groove`, track 1 does not.
        fn render_two_tracks(
            groove: Option<TrackGrooveSnapshot>,
            bars: u64,
            block_size: usize,
        ) -> Vec<(usize, u64, u32)> {
            run_with_scheduler_stack(move || {
                let state = Arc::new(SequencerState::new(2, vec![
                    default_empty_effect_chain(),
                    default_empty_effect_chain(),
                ]));
                state.toggle_play();
                for track in 0..2 {
                    for step in 0..16 {
                        state.toggle_step_and_clear_plocks(track, step);
                        state.set_step_param(track, step, StepParam::Velocity, 0.5);
                    }
                }
                state.set_track_grooves(vec![groove, None]);
                let snapshot = state.latest_scheduler_snapshot();
                let spq = samples_per_quarter(&snapshot);
                let queue = lookahead_queue(
                    &state,
                    &snapshot,
                    (spq * 4.0 * bars as f64) as u64,
                    block_size,
                );
                trig_velocities(&queue)
            })
        }

        /// Acceptance (eseq-groove.5): with Random > 0 an offline render is
        /// reproducible run to run (fresh scheduler, and a different block
        /// size) yet the same slot lands differently from bar to bar; with
        /// velocity amount 0 every velocity is unchanged, even on a heavily
        /// accented row.
        #[test]
        fn random_groove_render_is_reproducible_and_varies_bar_to_bar() {
            let accents: Vec<f32> = (0..16).map(|i| if i % 4 == 0 { 1.8 } else { 0.4 }).collect();
            let mut random = accented(&HAT_POCKET, &accents, 0.2);
            random.random_amount = 1.0;
            random.pad_note = 42;
            assert_eq!(random.velocity_amount, 0.0);
            const BARS: u64 = 4;

            let first = render_two_tracks(Some(random.clone()), BARS, 6_000);
            let second = render_two_tracks(Some(random.clone()), BARS, 6_000);
            let small_blocks = render_two_tracks(Some(random.clone()), BARS, 512);
            // Jitter can push a slot early (eseq-groove.3), so the render
            // also discovers the next bar's downbeats through its lead.
            assert!(random.max_early_beats() > 0.0);
            assert_eq!(first.len(), (2 * 16 * BARS + 2) as usize);
            assert_eq!(first, second, "run to run: identical render");
            let sorted = |mut v: Vec<(usize, u64, u32)>| {
                v.sort();
                v
            };
            assert_eq!(
                sorted(first.clone()),
                sorted(small_blocks),
                "the scheduler block size does not change the jitter"
            );

            // Per-slot offset from the straight grid, bar by bar.
            let spq = 24_000.0;
            let step = spq / 4.0;
            let mut times: Vec<u64> =
                first.iter().filter(|e| e.0 == 0).map(|e| e.1).collect();
            times.sort();
            times.truncate((16 * BARS) as usize);
            let offset = |index: usize| times[index] as i64 - (index as f64 * step) as i64;
            let mut varying_slots = 0;
            for slot in 0..16 {
                let per_bar: std::collections::BTreeSet<i64> =
                    (0..BARS as usize).map(|bar| offset(bar * 16 + slot)).collect();
                if per_bar.len() > 1 {
                    varying_slots += 1;
                }
                // Jitter stays within random * spread of the pocket, early
                // included; only the transport-start downbeat is floored at
                // sample 0.
                let pocket = HAT_POCKET[slot] as f64 * 0.25 * spq;
                let bound = 0.2 * 0.25 * spq + 1.0;
                for bar in 0..BARS as usize {
                    let got = offset(bar * 16 + slot) as f64;
                    assert!(got >= 0.0 || bar > 0 || slot > 0);
                    assert!(
                        (got - pocket).abs() <= bound || got == 0.0,
                        "slot {slot} bar {bar}: {got} vs pocket {pocket}"
                    );
                }
            }
            assert!(
                varying_slots >= 12,
                "most slots land differently bar to bar ({varying_slots}/16)"
            );

            // Without Random the same pocket repeats exactly every bar.
            let mut steady = random.clone();
            steady.random_amount = 0.0;
            let steady = render_two_tracks(Some(steady), BARS, 6_000);
            let mut steady_times: Vec<u64> =
                steady.iter().filter(|e| e.0 == 0).map(|e| e.1).collect();
            steady_times.sort();
            for index in 16..steady_times.len() {
                assert_eq!(
                    steady_times[index] - steady_times[index - 16],
                    (spq * 4.0) as u64,
                    "no random: bar {} repeats bar 0",
                    index / 16
                );
            }

            // Velocity amount 0: every velocity is the source's, bit for bit,
            // and the ungrooved track is untouched by the groove entirely.
            let ungrooved = render_two_tracks(None, BARS, 6_000);
            assert!(first.iter().all(|e| e.2 == 0.5_f32.to_bits()));
            let end = (spq * 4.0) as u64 * BARS;
            let track1 = |v: &[(usize, u64, u32)]| {
                sorted(v.iter().copied().filter(|e| e.0 == 1 && e.1 < end).collect())
            };
            assert_eq!(track1(&first), track1(&ungrooved));
        }

        /// Velocity amount: step trigs on a grooved member take the slot
        /// accent (lerped by the amount, clamped to 0..1) at their straight
        /// transport boundary; the ungrooved track keeps its velocity.
        #[test]
        fn groove_velocity_amount_scales_step_trig_velocity() {
            let scales = [1.5_f32, 0.5, 1.0, 0.25];
            let mut g = accented(&[0.0, 0.1, 0.0, 0.1], &scales, 0.0);
            g.velocity_amount = 1.0;
            let events = render_two_tracks(Some(g.clone()), 2, 6_000);
            let velocities = |track: usize| -> Vec<f32> {
                let mut v: Vec<(u64, u32)> = events
                    .iter()
                    .filter(|e| e.0 == track)
                    .map(|e| (e.1, e.2))
                    .collect();
                v.sort();
                v.into_iter().map(|(_, bits)| f32::from_bits(bits)).collect()
            };
            let grooved = velocities(0);
            assert_eq!(grooved.len(), 32);
            for (index, velocity) in grooved.iter().enumerate() {
                let expected = (0.5 * scales[index % 4]).clamp(0.0, 1.0);
                assert!(
                    (velocity - expected).abs() < 1e-6,
                    "step {index}: {velocity} vs {expected}"
                );
            }
            assert!(velocities(1).iter().all(|v| *v == 0.5));

            // Half amount: halfway to the accent.
            g.velocity_amount = 0.5;
            let events = render_two_tracks(Some(g), 1, 6_000);
            let mut v: Vec<(u64, f32)> = events
                .iter()
                .filter(|e| e.0 == 0)
                .map(|e| (e.1, f32::from_bits(e.2)))
                .collect();
            v.sort_by_key(|e| e.0);
            assert!((v[0].1 - 0.625).abs() < 1e-6, "{}", v[0].1);
            assert!((v[1].1 - 0.375).abs() < 1e-6, "{}", v[1].1);
        }

        /// A process `(emit …)` without `:track` sounds on track 0, so it
        /// plays through track 0's groove (timing and accent), exactly like
        /// an explicit `:track 0`.
        #[test]
        fn process_emission_without_track_takes_track0_groove() {
            let mut g = accented(&[0.0, 0.3, 0.0, 0.1], &[1.5, 0.5, 1.0, 1.2], 0.0);
            g.velocity_amount = 1.0;
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.set_track_grooves(vec![Some(g)]);
            let snapshot = state.latest_scheduler_snapshot();
            let emission = |track: Option<usize>| crate::lisp_host::EmittedAccumulatorEvent {
                origin_note: None,
                offset_beats: 0.0,
                track,
                resolved: ResolvedStep { velocity: 0.6, ..test_resolved_step() },
                chord: Vec::new(),
                chord_durations: Vec::new(),
                chord_step_transpose: 0.0,
                effect_params: Vec::new(),
                instrument_params: Vec::new(),
                named_params: Vec::new(),
            };
            let mut got = Vec::new();
            for track in [None, Some(0)] {
                let mut process_runtime = crate::process::ProcessRuntime::default();
                process_runtime.schedule_emission_at(1, 0.25, emission(track));
                let queue = ScheduledEventQueue::<16>::new();
                let mut track_output_events = Vec::new();
                let mut scratch_runtime = None;
                let mut quantizer = MidiFxQuantizerState::default();
                assert!(enqueue_due_process_emissions(
                    &queue,
                    &snapshot,
                    &mut track_output_events,
                    &mut scratch_runtime,
                    &mut quantizer,
                    &mut process_runtime,
                    0,
                    0.0,
                    0,
                    2.0,
                    24_000.0,
                    crate::groove::GrooveFloor::at(0),
                    None,
                    false,
                ));
                got.push(trig_velocities(&queue));
            }
            assert_eq!(got[0], got[1], "track-less emits match an explicit :track 0");
            assert_eq!(got[0].len(), 1);
            let (track, sample, velocity) = got[0][0];
            assert_eq!((track, sample), (0, 6_000 + 1_800));
            assert!((f32::from_bits(velocity) - 0.3).abs() < 1e-6);
        }

        /// A late-recovered step (mid-play resync) spawns its process
        /// ratchets/emits at its own straight beat, before the chunk start.
        /// A grooved target keeps that true straight sample when the groove
        /// still lands it at or after the audio frontier, instead of being
        /// pinned to the chunk start and playing late by the recovery lag.
        #[test]
        fn pre_chunk_process_events_on_a_grooved_member_keep_their_straight_sample() {
            let state = Arc::new(SequencerState::new(2, vec![
                default_empty_effect_chain(),
                default_empty_effect_chain(),
            ]));
            state.set_track_grooves(vec![None, Some(groove(1.0, 0.25, &[0.0, 0.3, 0.0, 0.1]))]);
            let snapshot = state.latest_scheduler_snapshot();
            let spq = 24_000.0;
            let mut process_runtime = crate::process::ProcessRuntime::default();
            let step_event = |track: usize| crate::process::ProcessScheduledStepEvent {
                event: StepEvent {
                    track,
                    samples_per_step: 6_000.0,
                    resolved: test_resolved_step(),
                    chord: ScheduledChordData {
                        live_origins: [None; crate::audio::MAX_VOICES],
                        count: 0,
                        notes: [0.0; crate::audio::MAX_VOICES],
                        durations: [0.0; crate::audio::MAX_VOICES],
                        delays: [0.0; crate::audio::MAX_VOICES],
                        step_transpose: 0.0,
                    },
                    effect_params: Vec::new(),
                    instrument_params: ScheduledInstrumentParams::new(),
                    instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
                    sampler_params: ScheduledSamplerParams::default(),
                    rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
                    rack_slot_params: Default::default(),
                    source: EventSource::Step { track, step: 0, instrument_fingerprint: 0 },
                },
                midi_fx_params: Vec::new(),
            };
            // Chunk (and audio frontier) at beat 0.3 = sample 7_200. Slot 1
            // (straight 6_000, 0.3 late) grooves to 7_800: still ahead. Its
            // ratchet's second hit at beat 0.3125 keeps its spacing. Track 0
            // is ungrooved and keeps the chunk-start clamp.
            for (beat, track) in [(0.25, 1usize), (0.3125, 1), (0.25, 0)] {
                process_runtime.schedule_step_event_at(1, beat, step_event(track));
            }
            let queue = ScheduledEventQueue::<16>::new();
            let mut track_output_events = Vec::new();
            let mut scratch_runtime = None;
            let mut quantizer = MidiFxQuantizerState::default();
            assert!(enqueue_due_process_emissions(
                &queue,
                &snapshot,
                &mut track_output_events,
                &mut scratch_runtime,
                &mut quantizer,
                &mut process_runtime,
                0,
                0.3,
                7_200,
                2.0,
                spq,
                crate::groove::GrooveFloor::at(7_200),
                None,
                false,
            ));
            let mut times: Vec<(usize, u64)> = observed_triggers(&queue)
                .into_iter()
                .map(|e| (e.track, e.sample_time))
                .collect();
            times.sort();
            // The in-chunk second hit takes the ordinary grooved path from
            // its own straight sample (7_500).
            let in_chunk = crate::groove::grooved_sample_time(
                snapshot.track_groove(1).expect("track 1 groove"),
                0.3125,
                7_500,
                spq,
                crate::groove::GrooveFloor::at(7_200),
            )
            .expect("a late move");
            assert_eq!(
                times,
                vec![(0, 7_200), (1, 6_000 + 1_800), (1, in_chunk)],
                "grooved pre-chunk hits keep their straight sample; ungrooved clamp"
            );
        }

        /// Velocity at the emission sites: process-scheduled steps and
        /// emissions aimed at a grooved member take the accent at their
        /// straight beat, and the helper every emission site shares leaves an
        /// ungrooved (or zero-amount) target alone.
        #[test]
        fn groove_velocity_applies_to_process_emissions_and_emission_helper() {
            let mut g = accented(&[0.0, 0.3, 0.0, 0.1], &[1.5, 0.5, 1.0, 1.2], 0.0);
            g.velocity_amount = 1.0;
            let state = Arc::new(SequencerState::new(2, vec![
                default_empty_effect_chain(),
                default_empty_effect_chain(),
            ]));
            state.set_track_grooves(vec![None, Some(g.clone())]);
            let snapshot = state.latest_scheduler_snapshot();
            let spq = 24_000.0;
            let mut process_runtime = crate::process::ProcessRuntime::default();
            let step_event = |track: usize| crate::process::ProcessScheduledStepEvent {
                event: StepEvent {
                    track,
                    samples_per_step: 6_000.0,
                    resolved: ResolvedStep { velocity: 0.6, ..test_resolved_step() },
                    chord: ScheduledChordData {
                        live_origins: [None; crate::audio::MAX_VOICES],
                        count: 0,
                        notes: [0.0; crate::audio::MAX_VOICES],
                        durations: [0.0; crate::audio::MAX_VOICES],
                        delays: [0.0; crate::audio::MAX_VOICES],
                        step_transpose: 0.0,
                    },
                    effect_params: Vec::new(),
                    instrument_params: ScheduledInstrumentParams::new(),
                    instrument_tensor_params: ScheduledInstrumentTensorParams::new(),
                    sampler_params: ScheduledSamplerParams::default(),
                    rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
                    rack_slot_params: Default::default(),
                    source: EventSource::Step { track, step: 0, instrument_fingerprint: 0 },
                },
                midi_fx_params: Vec::new(),
            };
            for (beat, track) in [(0.0, 1usize), (0.25, 1), (0.75, 1), (0.25, 0)] {
                process_runtime.schedule_step_event_at(1, beat, step_event(track));
            }
            let queue = ScheduledEventQueue::<16>::new();
            let mut track_output_events = Vec::new();
            let mut scratch_runtime = None;
            let mut quantizer = MidiFxQuantizerState::default();
            assert!(enqueue_due_process_emissions(
                &queue,
                &snapshot,
                &mut track_output_events,
                &mut scratch_runtime,
                &mut quantizer,
                &mut process_runtime,
                0,
                0.0,
                0,
                2.0,
                spq,
                crate::groove::GrooveFloor::at(0),
                None,
                false,
            ));
            let mut got: Vec<(usize, u64, f32)> = trig_velocities(&queue)
                .into_iter()
                .map(|(track, time, bits)| (track, time, f32::from_bits(bits)))
                .collect();
            got.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
            let expected = [(0, 6_000, 0.6), (1, 0, 0.9), (1, 6_000 + 1_800, 0.3), (1, 18_000 + 600, 0.72)];
            assert_eq!(got.len(), expected.len());
            for (got, want) in got.iter().zip(expected) {
                assert_eq!((got.0, got.1), (want.0, want.1));
                assert!((got.2 - want.2).abs() < 1e-6, "{got:?} vs {want:?}");
            }

            // The shared emission helper (graph, generator, legacy neural).
            let close = |a: f32, b: f32| (a - b).abs() < 1e-6;
            assert!(close(grooved_velocity(&snapshot, Some(1), 0.6, 0.25), 0.3));
            assert!(close(grooved_velocity(&snapshot, Some(1), 0.8, 4.0), 1.0), "clamped");
            assert_eq!(grooved_velocity(&snapshot, Some(0), 0.6, 0.25), 0.6);
            assert_eq!(grooved_velocity(&snapshot, None, 0.6, 0.25), 0.6);
            assert_eq!(grooved_velocity(&snapshot, Some(9), 0.6, 0.25), 0.6);
            let mut off = g;
            off.velocity_amount = 0.0;
            state.set_track_grooves(vec![None, Some(off)]);
            let snapshot = state.latest_scheduler_snapshot();
            assert_eq!(
                grooved_velocity(&snapshot, Some(1), 0.6, 0.25).to_bits(),
                0.6_f32.to_bits()
            );
        }

        /// One track, step 0 active at velocity 0.8, a groove whose every
        /// slot accents by 0.5 at full velocity amount, and `lisp` evaluated
        /// into the scheduling scratch runtime (process definitions and
        /// attachments). Drives the production lookahead from sample 0 over
        /// one beat and returns every enqueued `(sample, velocity)`, sorted.
        fn render_grooved_process_fixture(lisp: &'static str) -> Vec<(u64, f32)> {
            run_with_scheduler_stack(move || {
                let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
                state.pattern.track_params[0].set_num_steps(16);
                state.pattern.patterns[0].set_step_active(0, true);
                state.pattern.step_data[0].set(0, StepParam::Velocity, 0.8);
                let mut g = accented(&[0.0; 4], &[0.5; 4], 0.0);
                g.velocity_amount = 1.0;
                state.set_track_grooves(vec![Some(g)]);
                let mut scratch = lisp_host::ScratchControlRuntime::new(
                    Arc::clone(&state),
                    vec![Vec::new()],
                    vec![EffectDescriptor::builtin_sampler()],
                    0,
                    0,
                );
                scratch.eval(lisp).expect("define grooved process fixture");
                state.transport.playing.store(true, Ordering::Relaxed);
                let snapshot = state.publish_scheduler_snapshot();
                assert!(snapshot.track_groove(0).is_some());
                let mut scheduler = SchedulerLookaheadState::new(SAMPLE_RATE);
                scheduler
                    .process_runtime
                    .sync_authoring(scratch.process_authoring_snapshot(), 0.0);
                let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                    std::array::from_fn(|_| LiveMidiFxTrackState::default());
                let mut scratch_runtime = Some(scratch);
                let queue = ScheduledEventQueue::<64>::new();
                let spq = samples_per_quarter(&snapshot);
                schedule_playing_lookahead(
                    &mut scheduler,
                    &state,
                    &snapshot,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    snapshot.transport.pattern_epoch,
                    0,
                    spq as u64,
                    SAMPLE_RATE,
                    6_000,
                    spq,
                    0,
                    false,
                    false,
                );
                let mut out: Vec<(u64, f32)> = trig_velocities(&queue)
                    .into_iter()
                    .map(|(_, time, bits)| (time, f32::from_bits(bits)))
                    .collect();
                out.sort_by_key(|e| e.0);
                out
            })
        }

        fn assert_velocities(got: &[(u64, f32)], times: &[u64], velocity: f32) {
            assert_eq!(
                got.iter().map(|e| e.0).collect::<Vec<_>>(),
                times,
                "{got:?}"
            );
            for (time, v) in got {
                assert!(
                    (v - velocity).abs() < 1e-6,
                    "sample {time}: velocity {v}, want {velocity} (grooved exactly once): {got:?}"
                );
            }
        }

        /// Regression (eseq-groove.5 review): a step-chain ratchet on a
        /// velocity-grooved member carries the accent ONCE. The ratchet is
        /// materialized from the step's resolved velocity and grooved again
        /// at enqueue, so grooving the step before its process chain scaled
        /// it twice (0.8 -> 0.2 instead of 0.4).
        #[test]
        fn step_process_ratchet_on_velocity_grooved_member_is_grooved_once() {
            let vetoed = render_grooved_process_fixture(
                r#"
                (def-process groove-ratchet
                  :run (do
                    (veto!)
                    (ratchet! :times 2 :mode :subdivide :span 0.25)))
                (processes :track 0 (groove-ratchet))
                "#,
            );
            assert_velocities(&vetoed, &[0, 3_000], 0.4);

            // Base trig kept: it and the ratchets all sound at 0.4.
            let with_base = render_grooved_process_fixture(
                r#"
                (def-process groove-ratchet-keep
                  :run (ratchet! :times 2 :mode :repeat :span 0.125))
                (processes :track 0 (groove-ratchet-keep))
                "#,
            );
            assert_eq!(with_base.len(), 3, "{with_base:?}");
            assert!(
                with_base.iter().all(|e| (e.1 - 0.4).abs() < 1e-6),
                "{with_base:?}"
            );
        }

        /// Regression (eseq-groove.5 review): a process emission that builds
        /// its velocity from the firing step's velocity carries the accent
        /// once, like the base trig it echoes.
        #[test]
        fn step_derived_process_emission_on_velocity_grooved_member_is_grooved_once() {
            let events = render_grooved_process_fixture(
                r#"
                (def-process groove-echo
                  :listen ((event (track-fires 0)))
                  :on-event (lambda (ev)
                    (emit :track 0 :after 0.5 :vel (get ev :velocity))))
                (start (groove-echo))
                "#,
            );
            assert_velocities(&events, &[0, 12_000], 0.4);
        }

        /// End to end through the graph site (eseq-groove.5 review note):
        /// variable-reset fires routed to a velocity-grooved hat take the
        /// accent once at the graph emission site, like the hat's own step
        /// trigs; the ungrooved kick is untouched.
        #[test]
        fn graph_emissions_on_velocity_grooved_member_take_the_accent() {
            fn run(grooved: bool) -> Vec<(bool, usize, u64, f32)> {
                let (state, snapshot) = variable_reset_rack_fixture(grooved.then(|| {
                    let mut hat = accented(&[0.0; 16], &[0.5; 16], 0.0);
                    hat.velocity_amount = 1.0;
                    vec![None, Some(hat), None]
                }));
                let spq = samples_per_quarter(&snapshot);
                let queue = lookahead_queue(&state, &snapshot, (spq * 8.0) as u64, 6_000);
                let mut out = Vec::new();
                while let Some(event) = queue.pop_owned() {
                    match &event.kind {
                        ScheduledEventKind::ResolvedTrigger {
                            track, resolved, ..
                        } => out.push((false, *track, event.sample_time, resolved.velocity)),
                        ScheduledEventKind::NetworkTrigger {
                            track, resolved, ..
                        } => out.push((true, *track, event.sample_time, resolved.velocity)),
                        _ => {}
                    }
                }
                out.sort_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)));
                out
            }

            run_with_scheduler_stack(|| {
                let straight = run(false);
                let grooved = run(true);
                assert!(
                    grooved.iter().filter(|e| e.0 && e.1 == 1).count() >= 4,
                    "the variable-reset graph fires on the hat: {grooved:?}"
                );
                assert_eq!(straight.len(), grooved.len());
                for (before, after) in straight.iter().zip(&grooved) {
                    assert_eq!((before.0, before.1, before.2), (after.0, after.1, after.2));
                    let want = if after.1 == 1 {
                        (before.3 * 0.5).clamp(0.0, 1.0)
                    } else {
                        before.3
                    };
                    assert!(
                        (after.3 - want).abs() < 1e-6,
                        "{after:?}: want velocity {want} (from {before:?})"
                    );
                }
            });
        }

        // -----------------------------------------------------------------
        // Early hits (eseq-groove.3)
        // -----------------------------------------------------------------

        /// A one-bar pocket at 16ths that pushes half its slots EARLY (down
        /// to -0.45 slot) and drags the rest late. The graph fixture fires on
        /// the 16th after each kick (slots 1, 5, 9, 13), three of which are
        /// early; slot 0 is early too, so the transport-start floor is
        /// exercised.
        const EARLY_POCKET: [f32; 16] = [
            -0.20, -0.20, 0.10, 0.25, -0.05, -0.35, 0.30, 0.00, -0.15, 0.20, -0.30, 0.05, 0.15,
            -0.45, -0.10, 0.15,
        ];

        /// The early-pocket hat in the variable-reset rack fixture: the
        /// kick (graph seed) plays straight, the hat (steps + graph fires)
        /// plays `EARLY_POCKET`.
        fn early_rack_fixture(
            grooved: bool,
        ) -> (Arc<SequencerState>, Arc<crate::sequencer::SequencerSnapshot>) {
            variable_reset_rack_fixture(
                grooved.then(|| vec![None, Some(groove(4.0, 0.25, &EARLY_POCKET)), None]),
            )
        }

        /// Offline-style driving of the production lookahead: every call
        /// extends the schedule exactly `block` samples past the audio
        /// (`rendered`), as the offline renderer's `horizon = start + block`
        /// does, so there is no lookahead slack besides the groove's own lead.
        /// Returns the scheduler, the final frontier and every trigger with
        /// the `rendered` sample of the call that enqueued it.
        fn lookahead_in_blocks(
            state: &Arc<SequencerState>,
            snapshot: &crate::sequencer::SequencerSnapshot,
            samples: u64,
            block: usize,
        ) -> (SchedulerLookaheadState, u64, Vec<(u64, ObservedTrigger)>) {
            let (mut scheduler, mut scratch_runtime) = fresh_scheduler(state, snapshot);
            let queue = ScheduledEventQueue::<512>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let mut frontier = 0;
            let mut events = Vec::new();
            let mut rendered = 0;
            while rendered < samples {
                frontier = schedule_playing_lookahead(
                    &mut scheduler,
                    state,
                    snapshot,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    snapshot.transport.pattern_epoch,
                    rendered,
                    block as u64,
                    SAMPLE_RATE,
                    block,
                    samples_per_quarter(snapshot),
                    frontier,
                    false,
                    false,
                )
                .scheduled_until_sample;
                assert!(frontier >= rendered + block as u64, "the call reached its horizon");
                events.extend(observed_triggers(&queue).into_iter().map(|e| (rendered, e)));
                rendered += block as u64;
            }
            (scheduler, frontier, events)
        }

        fn times_of(
            events: &[ObservedTrigger],
            kind: ScheduledTriggerKind,
            track: usize,
        ) -> Vec<u64> {
            let mut times: Vec<u64> = events
                .iter()
                .filter(|e| e.kind == kind && e.track == track)
                .map(|e| e.sample_time)
                .collect();
            times.sort_unstable();
            times
        }

        /// Acceptance: negative offsets sound EARLY for step trigs and for
        /// graph emissions, by the same number of samples for the same pad
        /// and slot (the graph's fires are keyed on their straight grid
        /// beat), and the downbeat at transport start is floored at sample 0
        /// instead of being lost or wrapped.
        #[test]
        fn early_groove_moves_step_trigs_and_graph_emissions_before_the_grid() {
            run_with_scheduler_stack(|| {
                let (state, snapshot) = early_rack_fixture(false);
                let spq = samples_per_quarter(&snapshot);
                let samples = (spq * 8.0) as u64;
                let step = (spq / 4.0) as u64;
                let straight = run_lookahead(&state, &snapshot, samples);
                let (state, grooved_snapshot) = early_rack_fixture(true);
                let lead = grooved_snapshot.groove_early_lead_beats();
                assert!((lead - 0.45 * 0.25).abs() < 1e-7, "E is the earliest slot: {lead}");
                let grooved = run_lookahead(&state, &grooved_snapshot, samples);

                let offset = |straight_time: u64| -> i64 {
                    let slot = (straight_time / step) as usize % 16;
                    (EARLY_POCKET[slot] as f64 * 0.25 * spq).round() as i64
                };
                // Straight trigs well inside the window (the grooved run also
                // discovers the next bar's early hits through its lead).
                let limit = samples - 2 * step;
                for kind in [ScheduledTriggerKind::Step, ScheduledTriggerKind::Network] {
                    let before: Vec<u64> = times_of(&straight, kind, 1)
                        .into_iter()
                        .filter(|t| *t < limit)
                        .collect();
                    assert!(before.len() >= 4, "{kind:?} hits on the hat: {before:?}");
                    let after = times_of(&grooved, kind, 1);
                    assert!(after.len() >= before.len());
                    let mut early = 0;
                    for (straight_time, grooved_time) in before.iter().zip(&after) {
                        let want = straight_time.saturating_add_signed(offset(*straight_time));
                        assert_eq!(
                            *grooved_time, want,
                            "{kind:?} at 16th {}: straight {straight_time}",
                            straight_time / step
                        );
                        if grooved_time < straight_time {
                            early += 1;
                        }
                    }
                    assert!(
                        early >= 3,
                        "{kind:?}: the early slots really sound early: {before:?}"
                    );
                }
                // Steps and graph fires on the same slot move identically.
                let steps = times_of(&grooved, ScheduledTriggerKind::Step, 1);
                for fire in times_of(&grooved, ScheduledTriggerKind::Network, 1) {
                    assert!(steps.contains(&fire), "graph fire {fire} lands on a grooved step");
                }
                // Transport start: the early downbeat cannot sound before 0.
                assert_eq!(times_of(&grooved, ScheduledTriggerKind::Step, 1)[0], 0);
                // The straight kick is untouched.
                assert_eq!(
                    times_of(&grooved, ScheduledTriggerKind::Step, 0)
                        .into_iter()
                        .filter(|t| *t < limit)
                        .collect::<Vec<_>>(),
                    times_of(&straight, ScheduledTriggerKind::Step, 0)
                        .into_iter()
                        .filter(|t| *t < limit)
                        .collect::<Vec<_>>(),
                );
            });
        }

        /// Acceptance, pinned at the smallest buffer: driven like the offline
        /// renderer (each advance schedules exactly one buffer past the audio
        /// and nothing more), no trigger is ever enqueued at a sample the
        /// audio thread has already passed, even though early hits land in
        /// buffers that end BEFORE their straight boundary. The lead is what
        /// makes that possible, and the frontier dedupes: small buffers
        /// schedule exactly the trigs one big call does, none lost or doubled.
        #[test]
        fn early_groove_never_enqueues_a_passed_sample_at_the_smallest_buffer() {
            /// Below any audio host's minimum fixed buffer; the scheduler
            /// contract is per advance, so this is the worst case.
            const SMALLEST_BUFFER: usize = 16;
            run_with_scheduler_stack(|| {
                let (state, snapshot) = early_rack_fixture(true);
                let spq = samples_per_quarter(&snapshot);
                let step = (spq / 4.0) as u64;
                let end = (spq * 4.0) as u64;
                let queue = Arc::new(ScheduledEventQueue::<4096>::new());
                let mut driver = super::super::worker::SchedulerDriver::new(
                    Arc::clone(&state),
                    SAMPLE_RATE,
                    SMALLEST_BUFFER,
                    queue.clone(),
                );
                let mut events: Vec<ObservedTrigger> = Vec::new();
                let mut needed_the_lead = 0;
                let mut rendered = 0;
                while rendered < end {
                    let horizon = rendered + SMALLEST_BUFFER as u64;
                    let advanced = driver.advance(
                        rendered,
                        horizon,
                        super::super::worker::SchedulerInput::Offline,
                    );
                    assert_eq!(advanced.queue_rejections, 0);
                    assert!(advanced.scheduled_until_sample >= horizon);
                    for event in observed_triggers(&queue) {
                        assert!(
                            event.sample_time >= rendered,
                            "{event:?} enqueued at {} after the audio passed {rendered}",
                            event.sample_time
                        );
                        // An early hat hit (the pocket's early slots sit in
                        // the back half of the previous 16th) whose straight
                        // boundary lies past the end of the buffer it sounds
                        // in: discovered at its boundary, it would be late.
                        let buffer = SMALLEST_BUFFER as u64;
                        let buffer_end = (event.sample_time / buffer + 1) * buffer;
                        if event.track == 1 && event.sample_time % step > step / 2 {
                            let straight_boundary = event.sample_time.div_ceil(step) * step;
                            if straight_boundary >= buffer_end {
                                needed_the_lead += 1;
                            }
                        }
                        events.push(event);
                    }
                    rendered = horizon;
                }
                assert!(
                    needed_the_lead >= 4,
                    "early hits were due before their boundary's buffer: {needed_the_lead}"
                );

                // One big call over the same span schedules the same trigs.
                let big = run_lookahead(&state, &snapshot, end);
                let lead = (snapshot.groove_early_lead_beats() * spq).ceil() as u64;
                for kind in [ScheduledTriggerKind::Step, ScheduledTriggerKind::Network] {
                    for track in 0..2 {
                        let small: Vec<u64> = times_of(&events, kind, track)
                            .into_iter()
                            .filter(|t| *t < end - lead)
                            .collect();
                        let big: Vec<u64> = times_of(&big, kind, track)
                            .into_iter()
                            .filter(|t| *t < end - lead)
                            .collect();
                        assert!(!small.is_empty() || kind == ScheduledTriggerKind::Network);
                        assert_eq!(small, big, "{kind:?} track {track}");
                    }
                }
            });
        }

        /// Acceptance: running the graph runtime `E` ahead leaves its state
        /// identical to a run that never looked ahead, for the same
        /// boundaries. The early-grooved rack in small offline buffers (every
        /// call runs the graph cursor `E` past the audio) is compared with
        /// two single-call references that reach the same frontier: the SAME
        /// grooved rack (its target shortened by the lead, so the groove path
        /// runs on both sides and a groove-dependent drift in graph state
        /// shows up), and the ungrooved rack (the groove moves only sound,
        /// never graph state). All three evaluate the same boundaries in the
        /// same order, so energy, event history, gates, deltas and group
        /// traces all match.
        #[test]
        fn graph_runtime_ahead_by_the_lead_matches_a_non_ahead_run() {
            fn one_call(
                state: &Arc<SequencerState>,
                snapshot: &crate::sequencer::SequencerSnapshot,
                target: u64,
            ) -> (SchedulerLookaheadState, u64) {
                let (mut scheduler, mut scratch_runtime) = fresh_scheduler(state, snapshot);
                let queue = ScheduledEventQueue::<512>::new();
                let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                    std::array::from_fn(|_| LiveMidiFxTrackState::default());
                let reached = schedule_playing_lookahead(
                    &mut scheduler,
                    state,
                    snapshot,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    snapshot.transport.pattern_epoch,
                    0,
                    target,
                    SAMPLE_RATE,
                    6_000,
                    samples_per_quarter(snapshot),
                    0,
                    false,
                    false,
                )
                .scheduled_until_sample;
                (scheduler, reached)
            }

            fn assert_same_graph_state(
                ahead: &SchedulerLookaheadState,
                reference: &SchedulerLookaheadState,
                label: &str,
            ) {
                assert_eq!(ahead.graph_runtimes.len(), 1);
                let beat = ahead.clock.total_beats;
                assert!((beat - reference.clock.total_beats).abs() < 1e-9, "{label}");
                let ahead_state = graph_state_at(&ahead.graph_runtimes[0], beat);
                let reference_state = graph_state_at(&reference.graph_runtimes[0], beat);
                assert!(
                    !ahead_state.event_history.is_empty(),
                    "the graph fired during the run"
                );
                assert_eq!(ahead_state, reference_state, "{label}");
                for node in 0..ahead.graph_runtimes[0].num_nodes() {
                    assert_eq!(
                        ahead.graph_runtimes[0].pending_count_for_node(node),
                        reference.graph_runtimes[0].pending_count_for_node(node),
                        "{label}: node {node} propagations in flight"
                    );
                }
            }

            run_with_scheduler_stack(|| {
                let (state, grooved_snapshot) = early_rack_fixture(true);
                let spq = samples_per_quarter(&grooved_snapshot);
                let (ahead, frontier, _) =
                    lookahead_in_blocks(&state, &grooved_snapshot, (spq * 6.0) as u64, 64);
                let lead = (grooved_snapshot.groove_early_lead_beats() * spq).ceil() as u64;
                assert!(lead > 0);
                assert!(
                    frontier >= (spq * 6.0) as u64 + lead,
                    "the frontier runs the lead past the audio"
                );

                let (grooved_reference, reached) =
                    one_call(&state, &grooved_snapshot, frontier - lead);
                assert_eq!(reached, frontier, "one grooved call adds exactly the lead");
                assert_same_graph_state(&ahead, &grooved_reference, "grooved one-call");

                let (state, straight_snapshot) = early_rack_fixture(false);
                assert_eq!(straight_snapshot.groove_early_lead_beats(), 0.0);
                let (straight_reference, reached) = one_call(&state, &straight_snapshot, frontier);
                assert_eq!(reached, frontier, "no lead without an early groove");
                assert_same_graph_state(&ahead, &straight_reference, "ungrooved one-call");
            });
        }

        /// Drives `schedule_playing_lookahead` in `block`-sample calls like
        /// the offline renderer, playing each queued trig once the audio
        /// passes it, and at `resync_at` does the worker's destructive
        /// mid-play resync (the production `reconcile_playing_topology_change`
        /// path: queue cleared, clock rewound to `rendered`, frontier reset;
        /// the pattern-epoch, pattern-switch and live-MIDI-FX branches do the
        /// same). Returns the (track, sample) of every step trig that SOUNDED
        /// before `end`.
        fn played_step_trigs_with_resync(
            state: &Arc<SequencerState>,
            snapshot: &crate::sequencer::SequencerSnapshot,
            end: u64,
            block: usize,
            resync_at: Option<u64>,
        ) -> Vec<(usize, u64)> {
            played_trigs_with_resync(state, snapshot, end, block, block as u64, resync_at)
                .into_iter()
                .filter(|(kind, _, _)| *kind == ScheduledTriggerKind::Step)
                .map(|(_, track, sample)| (track, sample))
                .collect()
        }

        /// [`played_step_trigs_with_resync`] with every trig kind (step and
        /// graph fires), each call scheduling `lookahead` samples past the
        /// audio (a live scheduler's slack, so a resync discards real
        /// lookahead). Sorted by track, sample, then kind.
        fn played_trigs_with_resync(
            state: &Arc<SequencerState>,
            snapshot: &crate::sequencer::SequencerSnapshot,
            end: u64,
            block: usize,
            lookahead: u64,
            resync_at: Option<u64>,
        ) -> Vec<(ScheduledTriggerKind, usize, u64)> {
            run_with_resync(state, snapshot, end, block, lookahead, resync_at).0
        }

        /// [`played_trigs_with_resync`], also returning the scheduler state
        /// the run ended in.
        fn run_with_resync(
            state: &Arc<SequencerState>,
            snapshot: &crate::sequencer::SequencerSnapshot,
            end: u64,
            block: usize,
            lookahead: u64,
            resync_at: Option<u64>,
        ) -> (
            Vec<(ScheduledTriggerKind, usize, u64)>,
            SchedulerLookaheadState,
        ) {
            let (mut scheduler, mut scratch_runtime) = fresh_scheduler(state, snapshot);
            let queue = ScheduledEventQueue::<512>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let epoch = snapshot.transport.pattern_epoch;
            let mut frontier = 0;
            let mut pending: Vec<ObservedTrigger> = Vec::new();
            let mut played = Vec::new();
            let mut rendered = 0;
            while rendered < end {
                // The audio thread consumed everything before `rendered`.
                pending.retain(|event| {
                    if event.sample_time < rendered {
                        played.push((event.kind, event.track, event.sample_time));
                        false
                    } else {
                        true
                    }
                });
                if resync_at == Some(rendered) {
                    // What is still queued is dropped by the clear.
                    pending.clear();
                    super::super::worker::reconcile_playing_topology_change(
                        &mut scheduler,
                        state,
                        snapshot,
                        &queue,
                        rendered,
                        &mut frontier,
                        snapshot.transport.num_tracks,
                        epoch.wrapping_add(1),
                    );
                    assert_eq!(frontier, rendered, "the resync rewound the frontier");
                }
                frontier = schedule_playing_lookahead(
                    &mut scheduler,
                    state,
                    snapshot,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    epoch,
                    rendered,
                    lookahead,
                    SAMPLE_RATE,
                    block,
                    samples_per_quarter(snapshot),
                    frontier,
                    false,
                    false,
                )
                .scheduled_until_sample;
                for event in observed_triggers(&queue) {
                    assert!(
                        event.sample_time >= rendered,
                        "{event:?} enqueued after the audio passed {rendered}"
                    );
                    pending.push(event);
                }
                rendered += block as u64;
            }
            sort_played(&mut played);
            (played, scheduler)
        }

        fn sort_played(played: &mut [(ScheduledTriggerKind, usize, u64)]) {
            played.sort_by_key(|(kind, track, sample)| {
                (*track, *sample, *kind == ScheduledTriggerKind::Network)
            });
        }

        /// `played` is `reference`: the same trigs, kind for kind and track
        /// for track, each within one sample (a resync re-derives the clock's
        /// beat from `rendered` in floating point, so a later boundary may
        /// land one sample off; true of any resync, grooved or not).
        fn assert_same_played(
            played: &[(ScheduledTriggerKind, usize, u64)],
            reference: &[(ScheduledTriggerKind, usize, u64)],
            label: &str,
        ) {
            for kind in [ScheduledTriggerKind::Step, ScheduledTriggerKind::Network] {
                for track in 0..3 {
                    let count = |list: &[(ScheduledTriggerKind, usize, u64)]| {
                        list.iter()
                            .filter(|(k, t, _)| *k == kind && *t == track)
                            .count()
                    };
                    assert_eq!(
                        count(played),
                        count(reference),
                        "{label}: {kind:?} on track {track} lost or doubled\n\
                             played {played:?}\nreference {reference:?}"
                    );
                }
            }
            for kind in [ScheduledTriggerKind::Step, ScheduledTriggerKind::Network] {
                for track in 0..3 {
                    let times = |list: &[(ScheduledTriggerKind, usize, u64)]| {
                        list.iter()
                            .filter(|(k, t, _)| *k == kind && *t == track)
                            .map(|(_, _, sample)| *sample)
                            .collect::<Vec<_>>()
                    };
                    for (got, want) in times(played).iter().zip(times(reference)) {
                        assert!(
                            got.abs_diff(want) <= 1,
                            "{label}: {kind:?} on track {track} at {got} vs {want}\n\
                                 played {played:?}\nreference {reference:?}"
                        );
                    }
                }
            }
            assert_eq!(played.len(), reference.len(), "{label}");
        }

        /// Regression (eseq-groove.3 review): a mid-play resync inside an
        /// early hit's window, after the hit already SOUNDED ahead of its
        /// straight boundary but before that boundary, must not play it a
        /// second time. The rewound clock finds the boundary again; the
        /// frontier floor would clamp the re-found trig to `rendered`, so the
        /// resync window drops it instead. A resync before the early hit
        /// sounds (it was only queued) re-enqueues it at the same sample.
        #[test]
        fn early_groove_hit_is_not_replayed_by_a_mid_play_resync() {
            const BLOCK: usize = 64;
            run_with_scheduler_stack(|| {
                let (state, snapshot) = early_rack_fixture(true);
                let spq = samples_per_quarter(&snapshot);
                let step = (spq / 4.0) as u64;
                let end = (spq * 4.0) as u64;
                let reference = played_step_trigs_with_resync(&state, &snapshot, end, BLOCK, None);
                let hats = |played: &[(usize, u64)]| {
                    played.iter().filter(|(track, _)| *track == 1).count()
                };
                assert!(hats(&reference) >= 16, "a bar of hats: {reference:?}");
                // Slot 1 (straight 6000) sounds at 4800; slot 5 (straight
                // 30000) at 27900. Resync after the early hit sounded and
                // before its straight boundary, at both ends of that window,
                // and once while the early hit is only queued.
                let slot_1_early = 6_000 - (0.20 * step as f64).round() as u64;
                let slot_5_early = 30_000 - (0.35 * step as f64).round() as u64;
                assert_eq!((slot_1_early, slot_5_early), (4_800, 27_900));
                for resync_at in [4_864, 5_504, 5_952, 27_904, 29_952, 4_736] {
                    assert_eq!(resync_at % BLOCK as u64, 0);
                    let played = played_step_trigs_with_resync(
                        &state,
                        &snapshot,
                        end,
                        BLOCK,
                        Some(resync_at),
                    );
                    assert_eq!(
                        hats(&played),
                        hats(&reference),
                        "resync at {resync_at}: an early hat played twice (or was lost)"
                    );
                    // Same trigs at the same samples. The resync re-derives
                    // the clock's beat from `rendered` in floating point, so
                    // a later boundary may land one sample off (true of any
                    // resync, grooved or not); that is not a replay.
                    assert_eq!(played.len(), reference.len(), "resync at {resync_at}");
                    for (got, want) in played.iter().zip(&reference) {
                        assert!(
                            got.0 == want.0 && got.1.abs_diff(want.1) <= 1,
                            "resync at {resync_at}: {got:?} vs {want:?} in {played:?}"
                        );
                    }
                }
            });
        }

        /// The late hat pocket in the variable-reset rack fixture: the kick
        /// (graph seed) plays straight; the hat's steps and its graph fires
        /// (slots 1, 5, 9, 13) all sit late by `HAT_POCKET`.
        fn late_rack_fixture() -> (
            Arc<SequencerState>,
            Arc<crate::sequencer::SequencerSnapshot>,
        ) {
            variable_reset_rack_fixture(Some(vec![None, Some(groove(4.0, 0.25, &HAT_POCKET)), None]))
        }

        /// Regression (eseq-groove.8): a mid-play resync inside a LATE hit's
        /// window (after its straight boundary, before its grooved sample)
        /// cleared the queued hit, and the rewound clock only finds
        /// boundaries from `rendered` on, so the hit was lost (a probe showed
        /// 17 hats becoming 16). The first chunk after the resync now
        /// re-finds grooved steps within the groove's late reach before
        /// `rendered` and keeps those whose grooved sample has not sounded;
        /// the graph fire on the same slot is replayed. Same trigs, same
        /// samples, for steps and graph fires, whether the resync lands just
        /// after the straight boundary, just before the grooved hit, or
        /// before the boundary (nothing to recover).
        #[test]
        fn late_groove_hit_survives_a_mid_play_resync() {
            const BLOCK: usize = 64;
            run_with_scheduler_stack(|| {
                let (state, snapshot) = late_rack_fixture();
                assert_eq!(snapshot.groove_early_lead_beats(), 0.0);
                assert!((snapshot.groove_late_lead_beats() - 0.40 * 0.25).abs() < 1e-7);
                let spq = samples_per_quarter(&snapshot);
                let step = (spq / 4.0) as u64;
                let end = (spq * 4.0) as u64;
                let reference =
                    played_trigs_with_resync(&state, &snapshot, end, BLOCK, BLOCK as u64, None);
                let hats = |played: &[(ScheduledTriggerKind, usize, u64)], kind| {
                    played
                        .iter()
                        .filter(|(k, t, _)| *k == kind && *t == 1)
                        .count()
                };
                assert_eq!(hats(&reference, ScheduledTriggerKind::Step), 16);
                assert!(hats(&reference, ScheduledTriggerKind::Network) >= 3);
                // Slot 1 (straight 6000) sounds at 7800, slot 5 (30000) at
                // 32100, slot 13 (78000) at 80400; graph fires land there too.
                let late = |slot: usize| {
                    slot as u64 * step + (HAT_POCKET[slot] as f64 * step as f64).round() as u64
                };
                assert_eq!((late(1), late(5), late(13)), (7_800, 32_100, 80_400));
                for resync_at in [6_016, 7_744, 30_016, 32_064, 78_016, 80_384, 5_952] {
                    assert_eq!(resync_at % BLOCK as u64, 0);
                    let played = played_trigs_with_resync(
                        &state,
                        &snapshot,
                        end,
                        BLOCK,
                        BLOCK as u64,
                        Some(resync_at),
                    );
                    assert_same_played(&played, &reference, &format!("resync at {resync_at}"));
                }
            });
        }

        /// Regression (eseq-groove.8): graph runtimes are not rewound by a
        /// mid-play resync. They had already evaluated every boundary up to
        /// the old frontier, so what they emitted for the discarded
        /// lookahead `(rendered, old frontier]` was cleared and never
        /// emitted again. The lookahead now replays those emissions (through
        /// the current groove), and a step the clock re-finds below the old
        /// frontier does not seed the graph a second time. With a live-sized
        /// lookahead, resyncs ahead of a graph fire, just before it, and
        /// while the kick that seeds the next fire is already scheduled all
        /// play exactly what an undisturbed run plays, grooved (late) or not.
        #[test]
        fn graph_emissions_in_the_discarded_lookahead_survive_a_mid_play_resync() {
            const BLOCK: usize = 64;
            const LOOKAHEAD: u64 = 4_096;
            run_with_scheduler_stack(|| {
                for grooved in [false, true] {
                    let (state, snapshot) = if grooved {
                        late_rack_fixture()
                    } else {
                        variable_reset_rack_fixture(None)
                    };
                    let end = (samples_per_quarter(&snapshot) * 4.0) as u64;
                    let (reference, reference_scheduler) =
                        run_with_resync(&state, &snapshot, end, BLOCK, LOOKAHEAD, None);
                    let beat = reference_scheduler.clock.total_beats;
                    let fires = reference
                        .iter()
                        .filter(|(kind, _, _)| *kind == ScheduledTriggerKind::Network)
                        .count();
                    assert!(
                        fires >= 3,
                        "the graph fires in the reference: {reference:?}"
                    );
                    // Graph fires sit on 6000, 30000, 54000, 78000 (plus the
                    // pocket when grooved); kicks seed on 0, 24000, 48000.
                    for resync_at in [3_008, 5_952, 20_032, 27_008, 29_952, 51_008, 75_008] {
                        let (played, scheduler) =
                            run_with_resync(&state, &snapshot, end, BLOCK, LOOKAHEAD, Some(resync_at));
                        let label = format!("grooved={grooved} resync at {resync_at}");
                        assert_same_played(&played, &reference, &label);
                        // The graph was neither rewound nor seeded twice: its
                        // state (energy, history, propagations in flight)
                        // is the undisturbed run's.
                        let graph = &scheduler.graph_runtimes[0];
                        let reference_graph = &reference_scheduler.graph_runtimes[0];
                        assert_eq!(
                            graph_state_at(graph, beat),
                            graph_state_at(reference_graph, beat),
                            "{label}"
                        );
                        for node in 0..graph.num_nodes() {
                            assert_eq!(
                                graph.pending_count_for_node(node),
                                reference_graph.pending_count_for_node(node),
                                "{label}: node {node} propagations in flight"
                            );
                        }
                        // Right after the resync call too, while the kick the
                        // clock re-found (below the old frontier) would have
                        // pushed a second propagation had it seeded again.
                        let stop = resync_at + BLOCK as u64;
                        let (_, early) =
                            run_with_resync(&state, &snapshot, stop, BLOCK, LOOKAHEAD, Some(resync_at));
                        let (_, early_reference) =
                            run_with_resync(&state, &snapshot, stop, BLOCK, LOOKAHEAD, None);
                        for node in 0..graph.num_nodes() {
                            assert_eq!(
                                early.graph_runtimes[0].pending_count_for_node(node),
                                early_reference.graph_runtimes[0].pending_count_for_node(node),
                                "{label}: node {node} propagations just after the resync"
                            );
                        }
                    }
                }
            });
        }

        /// [`run_with_resync`], republishing the groove table as `grooves`
        /// when the audio reaches `change_at` (a groove pick, amount edit or
        /// rack membership change: `set_track_grooves` with no resync), so
        /// every later call schedules from the new snapshot.
        fn played_with_groove_change_and_resync(
            state: &Arc<SequencerState>,
            snapshot: &Arc<crate::sequencer::SequencerSnapshot>,
            end: u64,
            block: usize,
            lookahead: u64,
            change: (u64, Vec<Option<TrackGrooveSnapshot>>),
            resync_at: Option<u64>,
        ) -> Vec<(ScheduledTriggerKind, usize, u64)> {
            let (mut scheduler, mut scratch_runtime) = fresh_scheduler(state, snapshot);
            let queue = ScheduledEventQueue::<512>::new();
            let live_midi_fx_tracks: [LiveMidiFxTrackState; MAX_TRACKS] =
                std::array::from_fn(|_| LiveMidiFxTrackState::default());
            let epoch = snapshot.transport.pattern_epoch;
            let mut snapshot = Arc::clone(snapshot);
            let (change_at, grooves) = change;
            let mut grooves = Some(grooves);
            let mut frontier = 0;
            let mut pending: Vec<ObservedTrigger> = Vec::new();
            let mut played = Vec::new();
            let mut rendered = 0;
            while rendered < end {
                pending.retain(|event| {
                    if event.sample_time < rendered {
                        played.push((event.kind, event.track, event.sample_time));
                        false
                    } else {
                        true
                    }
                });
                if rendered == change_at {
                    state.set_track_grooves(grooves.take().expect("one change"));
                    snapshot = state.publish_scheduler_snapshot();
                }
                if resync_at == Some(rendered) {
                    pending.clear();
                    super::super::worker::reconcile_playing_topology_change(
                        &mut scheduler,
                        state,
                        &snapshot,
                        &queue,
                        rendered,
                        &mut frontier,
                        snapshot.transport.num_tracks,
                        epoch.wrapping_add(1),
                    );
                    assert_eq!(frontier, rendered, "the resync rewound the frontier");
                }
                frontier = schedule_playing_lookahead(
                    &mut scheduler,
                    state,
                    &snapshot,
                    &queue,
                    &mut scratch_runtime,
                    &live_midi_fx_tracks,
                    epoch,
                    rendered,
                    lookahead,
                    SAMPLE_RATE,
                    block,
                    samples_per_quarter(&snapshot),
                    frontier,
                    false,
                    false,
                )
                .scheduled_until_sample;
                for event in observed_triggers(&queue) {
                    assert!(
                        event.sample_time >= rendered,
                        "{event:?} enqueued after the audio passed {rendered}"
                    );
                    pending.push(event);
                }
                rendered += block as u64;
            }
            sort_played(&mut played);
            played
        }

        /// Regression (eseq-groove.8 review): a hit that already SOUNDED
        /// straight, whose track then gets a late groove (no resync), must
        /// not play again when a resync lands inside the NEW groove's late
        /// window. The step recovery keeps a re-found trig only if it was
        /// still queued under the groove it was scheduled with, and the graph
        /// replay skips emissions enqueued before `rendered`. The hat's slot
        /// 1 step and its graph fire sound straight at 6000; the pocket
        /// would move them to 7800. A resync right after the change, and at
        /// the far end of the new window, plays what an undisturbed run with
        /// the same groove change plays.
        #[test]
        fn groove_change_after_a_straight_hit_does_not_replay_it_on_resync() {
            const BLOCK: usize = 64;
            const LOOKAHEAD: u64 = 4_096;
            run_with_scheduler_stack(|| {
                let (state, snapshot) = variable_reset_rack_fixture(None);
                let end = (samples_per_quarter(&snapshot) * 2.0) as u64;
                let late = || vec![None, Some(groove(4.0, 0.25, &HAT_POCKET)), None];
                let change_at = 6_016;
                let reference = played_with_groove_change_and_resync(
                    &state,
                    &snapshot,
                    end,
                    BLOCK,
                    LOOKAHEAD,
                    (change_at, late()),
                    None,
                );
                let at_6000 = |played: &[(ScheduledTriggerKind, usize, u64)], kind| {
                    played
                        .iter()
                        .filter(|(k, t, sample)| *k == kind && *t == 1 && *sample == 6_000)
                        .count()
                };
                assert_eq!(at_6000(&reference, ScheduledTriggerKind::Step), 1);
                assert_eq!(
                    at_6000(&reference, ScheduledTriggerKind::Network),
                    1,
                    "the graph fire on slot 1 sounds straight too: {reference:?}"
                );
                for resync_at in [6_016, 6_080, 7_744] {
                    let (state, snapshot) = variable_reset_rack_fixture(None);
                    let played = played_with_groove_change_and_resync(
                        &state,
                        &snapshot,
                        end,
                        BLOCK,
                        LOOKAHEAD,
                        (change_at, late()),
                        Some(resync_at),
                    );
                    assert_same_played(&played, &reference, &format!("resync at {resync_at}"));
                }
            });
        }

        /// The worker's pattern-epoch resync (a destructive edit bumps the
        /// epoch without a pattern switch) did not rewind graph runtimes;
        /// through the real `SchedulerDriver`, a bump inside a late hit's
        /// window and inside a graph fire's lookahead now plays exactly what
        /// an undisturbed run plays (eseq-groove.8).
        #[test]
        fn pattern_epoch_resync_keeps_late_hits_and_graph_fires() {
            const BLOCK: usize = 64;
            const LOOKAHEAD: u64 = 2_048;
            fn run(
                state: &Arc<SequencerState>,
                end: u64,
                bump_at: Option<u64>,
            ) -> Vec<(ScheduledTriggerKind, usize, u64)> {
                let queue = Arc::new(ScheduledEventQueue::<4096>::new());
                let mut driver = super::super::worker::SchedulerDriver::new(
                    Arc::clone(state),
                    SAMPLE_RATE,
                    BLOCK,
                    queue.clone(),
                );
                let mut pending: Vec<ObservedTrigger> = Vec::new();
                let mut played = Vec::new();
                let mut rendered = 0;
                while rendered < end {
                    pending.retain(|event| {
                        if event.sample_time < rendered {
                            played.push((event.kind, event.track, event.sample_time));
                            false
                        } else {
                            true
                        }
                    });
                    if bump_at == Some(rendered) {
                        state
                            .transport
                            .pattern_epoch
                            .fetch_add(1, Ordering::Relaxed);
                        state.publish_scheduler_snapshot();
                        // The driver clears the queue on the resync.
                        pending.clear();
                    }
                    let advanced = driver.advance(
                        rendered,
                        rendered + LOOKAHEAD,
                        super::super::worker::SchedulerInput::Offline,
                    );
                    assert_eq!(advanced.queue_rejections, 0);
                    for event in observed_triggers(&queue) {
                        assert!(event.sample_time >= rendered, "{event:?} at {rendered}");
                        pending.push(event);
                    }
                    rendered += BLOCK as u64;
                }
                sort_played(&mut played);
                played
            }

            run_with_scheduler_stack(|| {
                let end = {
                    let (_, snapshot) = late_rack_fixture();
                    (samples_per_quarter(&snapshot) * 4.0) as u64
                };
                let reference = run(&late_rack_fixture().0, end, None);
                assert!(reference
                    .iter()
                    .any(|(kind, _, _)| *kind == ScheduledTriggerKind::Network));
                // Inside slot 1's late window (and ahead of its graph fire),
                // before the graph fire on slot 5, inside slot 5's window.
                for bump_at in [6_016, 28_032, 30_016] {
                    let played = run(&late_rack_fixture().0, end, Some(bump_at));
                    assert_same_played(&played, &reference, &format!("epoch bump at {bump_at}"));
                }
            });
        }

        /// A late-only groove (and no groove) adds no lead: the frontier
        /// stops exactly at the horizon, as before early hits existed.
        #[test]
        fn late_only_groove_adds_no_discovery_lead() {
            run_with_scheduler_stack(|| {
                let (state, snapshot) = variable_reset_rack_fixture(Some(vec![
                    None,
                    Some(groove(4.0, 0.25, &HAT_POCKET)),
                    None,
                ]));
                assert_eq!(snapshot.groove_early_lead_beats(), 0.0);
                let (_, frontier, _) = lookahead_in_blocks(&state, &snapshot, 24_000, 512);
                assert_eq!(frontier, 24_064, "the last 512 block ends at 24064");
            });
        }

        // ── Record unwind (eseq-groove.6 / eseq-k0v8) ─────────────────────

        /// One bar of 16ths with late AND early slots (every |offset| < 0.5).
        const MIXED_POCKET: [f32; 16] = [
            -0.2, 0.3, 0.1, -0.15, 0.05, 0.35, -0.1, 0.2, -0.05, 0.25, 0.0, -0.3, 0.15, 0.4,
            -0.25, 0.1,
        ];

        fn mixed_groove_feel(state: &SequencerState) {
            state.set_track_grooves(vec![Some(groove(4.0, 0.25, &MIXED_POCKET))]);
        }

        fn swing_75_feel(state: &SequencerState) {
            state.pattern.track_params[0].set_swing(75.0);
            state.pattern.track_params[0].set_swing_resolution(SwingResolution::Sixteenth);
        }

        /// A one-track, 16-step, 16th-timebase state playing through `feel`.
        fn felt_state(feel: fn(&SequencerState)) -> Arc<SequencerState> {
            let state = Arc::new(SequencerState::new(1, vec![default_empty_effect_chain()]));
            state.toggle_play();
            feel(&state);
            state
        }

        /// Plays back ONE recorded hit, stored the way the recorder stores a
        /// position (`step` with a sub-step delay of `phase`), through
        /// `feel`, and returns the sample of the sounding trig nearest
        /// `near` over the first two bars.
        fn replay_recorded_hit(
            feel: fn(&SequencerState),
            step: usize,
            phase: f32,
            near: u64,
        ) -> u64 {
            let state = felt_state(feel);
            state.toggle_step_and_clear_plocks(0, step);
            state.set_step_param(0, step, StepParam::Delay, phase);
            let snapshot = state.publish_scheduler_snapshot();
            let spq = samples_per_quarter(&snapshot);
            let times = step_times(&run_lookahead(&state, &snapshot, (spq * 8.0) as u64), 0);
            *times
                .iter()
                .min_by_key(|time| time.abs_diff(near))
                .expect("the recorded hit plays back")
        }

        /// Live record through a grooved rack member (acceptance of
        /// eseq-groove.6): a hit heard at `straight + phase + pocket` is
        /// stored at its straight phase, and playback through the groove
        /// sounds it at the heard time, for late and early slots alike,
        /// including an early first step heard before the loop point.
        #[test]
        fn live_record_through_a_groove_replays_at_the_heard_time() {
            run_with_scheduler_stack(|| {
                let state = felt_state(mixed_groove_feel);
                let spq = samples_per_quarter(&state.latest_scheduler_snapshot());
                let groove = state.track_grooves()[0].clone().expect("grooved member");
                for step in 0..16 {
                    for phase in [0.0_f64, 0.4] {
                        let straight = 4.0 + step as f64 * 0.25;
                        let heard = straight + phase * 0.25 + groove.pocket_offset_beats(straight);
                        let position = state
                            .record_position_at_beat(0, heard)
                            .unwrap_or_else(|| panic!("step {step} phase {phase}: no position"));
                        if phase == 0.0 {
                            // On the pocket itself the reading is unique.
                            assert_eq!(position.step, step, "step {step}: stored step");
                            assert!(
                                position.phase.abs() < 1.0e-5,
                                "step {step}: stored phase {} is straight 0",
                                position.phase
                            );
                        }
                        let heard_sample = (heard * spq).round() as u64;
                        let played = replay_recorded_hit(
                            mixed_groove_feel,
                            position.step,
                            position.phase,
                            heard_sample,
                        );
                        assert!(
                            played.abs_diff(heard_sample) <= 1,
                            "step {step} phase {phase}: recorded {position:?}, replays at \
                             {played}, heard at {heard_sample}"
                        );
                    }
                }
            });
        }

        /// eseq-k0v8: live record on a swung track stores the straight phase
        /// of the heard step (swing bucket keyed like the step scheduler), so
        /// playback re-applies the swing once and lands on the heard time.
        #[test]
        fn live_record_through_track_swing_replays_at_the_heard_time() {
            run_with_scheduler_stack(|| {
                let state = felt_state(swing_75_feel);
                let spq = samples_per_quarter(&state.latest_scheduler_snapshot());
                for step in 0..16 {
                    for phase in [0.0_f64, 0.3] {
                        let straight = step as f64 * 0.25;
                        let swing = if step % 2 == 1 { 0.125 } else { 0.0 };
                        let heard = straight + phase * 0.25 + swing;
                        let position = state
                            .record_position_at_beat(0, heard)
                            .unwrap_or_else(|| panic!("step {step} phase {phase}: no position"));
                        assert_eq!(position.step, step, "step {step} phase {phase}");
                        assert!(
                            (position.phase as f64 - phase).abs() < 1.0e-5,
                            "step {step}: stored phase {} vs straight {phase}",
                            position.phase
                        );
                        let heard_sample = (heard * spq).round() as u64;
                        let played = replay_recorded_hit(
                            swing_75_feel,
                            position.step,
                            position.phase,
                            heard_sample,
                        );
                        assert!(
                            played.abs_diff(heard_sample) <= 1,
                            "step {step} phase {phase}: replays at {played}, heard at \
                             {heard_sample}"
                        );
                    }
                }
                // Per-step swing p-locks are part of the feel playback
                // applies, so they unwind too.
                state.pattern.swing_plocks[0].set(3, 60.0);
                let heard = 0.75 + 0.2 * 0.25;
                let position = state.record_position_at_beat(0, heard).expect("position");
                assert_eq!(position.step, 3);
                assert!(position.phase.abs() < 1.0e-5, "phase {}", position.phase);
            });
        }

        /// Straight tracks (no groove, swing 50) record exactly as before.
        #[test]
        fn live_record_on_a_straight_track_is_unchanged() {
            let state = SequencerState::new(1, vec![default_empty_effect_chain()]);
            for (beat, step, phase) in [(0.0, 0, 0.0), (0.3, 1, 0.2), (3.99, 15, 0.96)] {
                let position = state.record_position_at_beat(0, beat).expect("position");
                assert_eq!(position.step, step);
                assert!((position.phase - phase).abs() < 1.0e-4);
            }
        }

        /// Roll through a grooved member (and, for eseq-767.10's swing, a
        /// swung track) at a roll grid FINER than the steps: every rolled
        /// hit sounds through the feel keyed on its own straight grid line
        /// (the groove replacing swing), and is recorded at the straight
        /// (step, delay) whose playback reproduces the heard sample.
        #[test]
        fn roll_through_a_feel_records_what_playback_reproduces() {
            run_with_scheduler_stack(|| {
                for (label, feel) in [
                    ("groove", mixed_groove_feel as fn(&SequencerState)),
                    ("swing", swing_75_feel as fn(&SequencerState)),
                ] {
                    let (state, mut scheduler) = roll_test_state(&[(0, 3.0)]);
                    feel(&state);
                    state.set_roll_rate(crate::sequencer::Timebase::ThirtySecond);
                    let queue = ScheduledEventQueue::<64>::new();
                    // Skip the first quarter: an early hit at transport
                    // start is floored at the audio frontier (§Early hits),
                    // so it is not heard at its pocket.
                    let until = drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
                    drain_roll_triggers(&queue);
                    state.drain_roll_recorded_hits();
                    drive_roll_chunks(&state, &mut scheduler, &queue, 24_000, until);
                    let played = drain_roll_triggers(&queue);
                    let hits = state.drain_roll_recorded_hits();
                    assert!(hits.len() >= 8, "{label}: rolled {}", hits.len());
                    assert_eq!(played.len(), hits.len(), "{label}");
                    let mut moved = 0;
                    for ((sample, ..), hit) in played.iter().zip(&hits) {
                        let straight = (hit.beat * ROLL_TEST_SPQ).round() as u64;
                        if *sample != straight {
                            moved += 1;
                        }
                        let replayed = replay_recorded_hit(feel, hit.step, hit.delay, *sample);
                        assert!(
                            replayed.abs_diff(*sample) <= 1,
                            "{label}: hit at beat {} sounded at {sample}, recorded as step {} \
                             delay {}, replays at {replayed}",
                            hit.beat,
                            hit.step,
                            hit.delay
                        );
                    }
                    assert!(moved > 0, "{label}: the feel moved the rolled hits");
                }
            });
        }

        /// Roll hits on a grooved member take the groove INSTEAD of the
        /// track swing, and a hit on a step's grid line records that step's
        /// straight boundary (no printed pocket).
        #[test]
        fn grooved_roll_replaces_swing_and_records_straight_boundaries() {
            run_with_scheduler_stack(|| {
                let (state, mut scheduler) = roll_test_state(&[(0, 3.0)]);
                swing_75_feel(&state);
                let late = [0.0_f32, 0.3, 0.1, 0.2];
                state.set_track_grooves(vec![Some(groove(1.0, 0.25, &late))]);
                let queue = ScheduledEventQueue::<64>::new();
                drive_roll_chunks(&state, &mut scheduler, &queue, 0, 0);
                let played = drain_roll_triggers(&queue)
                    .iter()
                    .map(|(sample, ..)| *sample)
                    .collect::<Vec<_>>();
                let pocket =
                    |slot: usize| (late[slot] as f64 * 0.25 * ROLL_TEST_SPQ).round() as u64;
                assert_eq!(
                    played,
                    vec![0, 6_000 + pocket(1), 12_000 + pocket(2), 18_000 + pocket(3)],
                    "the groove pocket, not the 75% swing"
                );
                let hits = state.drain_roll_recorded_hits();
                assert_eq!(
                    hits.iter().map(|hit| (hit.step, hit.delay)).collect::<Vec<_>>(),
                    vec![(0, 0.0), (1, 0.0), (2, 0.0), (3, 0.0)],
                );
            });
        }
    }


/// A prebuilt chunk (a song row, frozen at Play) plays the LIVE macro layer
/// (eseq-vum0): a scene push published after preflight reaches the row's
/// device defaults — what every note-on stamps — so the push holds across
/// row boundaries and onsets instead of reverting to the row's values. The
/// fold is cached per (row, table) and skipped with no overrides.
#[test]
fn prebuilt_chunks_play_the_live_macro_layer() {
    use std::sync::Arc;
    let state = SequencerState::new(1, vec![vec![]]);
    let desc = crate::effects::EffectDescriptor::builtin_sampler();
    crate::effects::EffectSlotSnapshot::new_default(&desc, 1)
        .restore(&state.pattern.instrument_slots[0]);
    let prebuilt = Arc::new(crate::sequencer::SequencerSnapshot::capture(&state));
    let slot = &prebuilt.tracks[0].instrument_slot;
    assert!(slot.num_params > 0 && !slot.defaults.is_empty(), "a sampler has params");
    let param_id = slot.node_param_idx(0).and_then(|raw| {
        crate::neural::ParamNodeId::from_slot_param(slot.node_id, slot.modulator_node_id, raw)
    });
    let key = crate::macro_engine::MacroParamKey::for_instrument(0, 0, param_id);
    let before = slot.defaults[0];
    let pushed = if before == 0.75 { 0.25 } else { 0.75 };

    let mut cache = None;
    let quiet = crate::sequencer::SequencerSnapshot::capture(&state);
    let same = super::lookahead::with_live_macro_overrides(&mut cache, Arc::clone(&prebuilt), &quiet, 0.0, false);
    assert!(Arc::ptr_eq(&same, &prebuilt), "no overrides: the row as built");

    state.publish_macro_overrides(std::collections::HashMap::from([(key, pushed)]));
    let base = crate::sequencer::SequencerSnapshot::capture(&state);
    let patched = super::lookahead::with_live_macro_overrides(&mut cache, Arc::clone(&prebuilt), &base, 0.0, false);
    assert_eq!(patched.tracks[0].instrument_slot.defaults[0], pushed, "the push reaches the row");
    assert_eq!(prebuilt.tracks[0].instrument_slot.defaults[0], before, "the row itself is untouched");
    let again = super::lookahead::with_live_macro_overrides(&mut cache, Arc::clone(&prebuilt), &base, 0.0, false);
    assert!(Arc::ptr_eq(&again, &patched), "one fold per (row, table)");
}

/// A recorded push replays at the RENDERED position, but note-ons are
/// stamped up to a lookahead earlier, when they are scheduled: the
/// scheduler plays the push from its schedule at each chunk's beat. A chunk
/// past the push's end plays the row's value even while the replay (behind
/// it) still holds the push in the live table, and a chunk inside the push
/// plays it before the replay has begun it (eseq-vum0).
#[test]
fn prebuilt_chunks_play_scheduled_pushes_at_their_own_beat() {
    use std::sync::Arc;
    let state = SequencerState::new(1, vec![vec![]]);
    let desc = crate::effects::EffectDescriptor::builtin_sampler();
    crate::effects::EffectSlotSnapshot::new_default(&desc, 1)
        .restore(&state.pattern.instrument_slots[0]);
    let prebuilt = Arc::new(crate::sequencer::SequencerSnapshot::capture(&state));
    let slot = &prebuilt.tracks[0].instrument_slot;
    let param_id = slot.node_param_idx(0).and_then(|raw| {
        crate::neural::ParamNodeId::from_slot_param(slot.node_id, slot.modulator_node_id, raw)
    });
    let key = crate::macro_engine::MacroParamKey::for_instrument(0, 0, param_id);
    let row_value = slot.defaults[0];
    let (from, to) = (row_value, row_value + 1.0);
    let region = crate::sequencer::ScenePushRegion {
        id: crate::sequencer::ClipId(7),
        start_beat: 4.0,
        end_beat: 8.0,
        target_scene: 1,
        points: vec![crate::sequencer::ScenePushPoint { beat: 0.0, value: 1.0 }],
    };
    state.publish_scene_push_schedule(Some(Arc::new(crate::sequencer::ScenePushSchedule {
        regions: vec![crate::sequencer::ScheduledScenePush {
            region,
            params: vec![crate::macro_engine::ScenePushParam {
                key: key.clone(),
                from,
                to,
                curve: crate::macro_engine::MacroCurve::Linear,
            }],
        }],
        ..Default::default()
    })));
    let value_at = |state: &SequencerState, beat: f64, scene_latched: bool| {
        let base = crate::sequencer::SequencerSnapshot::capture(state);
        let mut cache = None;
        super::lookahead::with_live_macro_overrides(
            &mut cache,
            Arc::clone(&prebuilt),
            &base,
            beat,
            scene_latched,
        )
            .tracks[0]
            .instrument_slot
            .defaults[0]
    };
    assert_eq!(value_at(&state, 3.9, false), row_value, "before the push: the row");
    assert_eq!(value_at(&state, 4.0, false), to, "inside: pushed, though the replay has not begun it");
    assert_eq!(
        value_at(&state, 4.0, true),
        row_value,
        "scene-latched: scheduled arrangement pushes are ignored"
    );
    // The replay, a lookahead behind, still holds the push...
    state.publish_macro_overrides(std::collections::HashMap::from([(key, to)]));
    assert_eq!(value_at(&state, 8.0, false), row_value, "...but past its end the row plays");
    assert_eq!(
        value_at(&state, 8.0, true),
        to,
        "scene-latched: live macro overrides still apply"
    );
}

/// Automation reaches a note at the note's own beat, ahead of the replay,
/// and only as the param's base: a p-lock on the step still wins, and a push
/// on the same param plays over it.
#[test]
fn prebuilt_chunks_play_automation_under_plocks_and_pushes() {
    use std::sync::Arc;
    let point = |beat, value| crate::sequencer::ScenePushPoint { beat, value };
    let state = SequencerState::new(1, vec![vec![]]);
    let desc = crate::effects::EffectDescriptor::builtin_sampler();
    crate::effects::EffectSlotSnapshot::new_default(&desc, 1)
        .restore(&state.pattern.instrument_slots[0]);
    state.pattern.instrument_slots[0].set_plock(2, 0, 9.0);
    let prebuilt = Arc::new(crate::sequencer::SequencerSnapshot::capture(&state));
    let slot = &prebuilt.tracks[0].instrument_slot;
    let param_id = slot.node_param_idx(0).and_then(|raw| {
        crate::neural::ParamNodeId::from_slot_param(slot.node_id, slot.modulator_node_id, raw)
    });
    let key = crate::macro_engine::MacroParamKey::for_instrument(0, 0, param_id);
    let row_value = slot.defaults[0];
    let schedule = |push: bool| crate::sequencer::ScenePushSchedule {
        regions: push
            .then(|| crate::sequencer::ScheduledScenePush {
                region: crate::sequencer::ScenePushRegion {
                    id: crate::sequencer::ClipId(1),
                    start_beat: 6.0,
                    end_beat: 7.0,
                    target_scene: 1,
                    points: vec![point(0.0, 1.0)],
                },
                params: vec![crate::macro_engine::ScenePushParam {
                    key: key.clone(),
                    from: row_value,
                    to: 50.0,
                    curve: crate::macro_engine::MacroCurve::Linear,
                }],
            })
            .into_iter()
            .collect(),
        automation: vec![crate::sequencer::ScheduledAutomation {
            key: key.clone(),
            range: (0.0, 100.0),
            spans: vec![crate::sequencer::AutomationSpan {
                id: crate::sequencer::ClipId(2),
                start_beat: 4.0,
                end_beat: 8.0,
                points: vec![point(0.0, 10.0), point(4.0, 30.0)],
                shape: Default::default(),
            }],
        }],
    };
    let resolved = |beat: f64, step: usize| {
        let base = crate::sequencer::SequencerSnapshot::capture(&state);
        let chunk = super::lookahead::with_live_macro_overrides(
            &mut None,
            Arc::clone(&prebuilt),
            &base,
            beat,
            false,
        );
        let slot = &chunk.tracks[0].instrument_slot;
        super::params::resolved_slot_param_value(slot, step, 0, 0.0)
    };
    state.publish_scene_push_schedule(Some(Arc::new(schedule(false))));
    assert_eq!(resolved(3.9, 0), row_value);
    assert_eq!(resolved(4.0, 0), 10.0, "the span's first note");
    assert_eq!(resolved(6.0, 0), 20.0);
    assert_eq!(resolved(6.0, 2), 9.0, "the step's p-lock wins");
    // The replay, behind the scheduler, still holds the automated value.
    state.publish_macro_overrides(std::collections::HashMap::from([(key.clone(), 30.0)]));
    assert_eq!(resolved(8.0, 0), row_value, "past its end the row plays");
    state.publish_scene_push_schedule(Some(Arc::new(schedule(true))));
    assert_eq!(resolved(6.5, 0), 50.0, "a push plays over it");
    assert_eq!(resolved(7.0, 0), 25.0, "and lets go to it");
}

/// A prebuilt chunk (a quantized launch, a song row) plays the live groove
/// table of ITS scene, so a rack clip with its own groove switches on the
/// launch boundary rather than when the control thread catches up.
#[test]
fn prebuilt_chunks_take_their_scenes_live_groove_table() {
    use std::sync::Arc;
    let groove = |timing: f32| {
        Some(crate::groove::TrackGrooveSnapshot {
            period_beats: 0.5,
            resolution_beats: 0.25,
            row: Arc::new(crate::groove::GrooveRow::default()),
            timing_amount: timing,
            velocity_amount: 0.0,
            random_amount: 0.0,
            pad_note: 36,
        })
    };
    let verse = Arc::new(vec![groove(1.0)]);
    let chorus = Arc::new(vec![groove(0.5)]);
    let mut base = crate::sequencer::SequencerSnapshot::empty();
    base.track_grooves = Arc::clone(&verse);
    base.scene_track_grooves = Arc::new(vec![Arc::clone(&verse), Arc::clone(&chorus)]);
    let mut prebuilt = crate::sequencer::SequencerSnapshot::empty();
    prebuilt.transport.current_pattern = 1;
    let mut cache = None;
    let patched =
        super::lookahead::with_live_rack_config(&mut cache, Arc::new(prebuilt), &base);
    assert!(Arc::ptr_eq(&patched.track_grooves, &chorus), "the chorus scene's table");
    let mut verse_chunk = crate::sequencer::SequencerSnapshot::empty();
    verse_chunk.transport.current_pattern = 0;
    let patched =
        super::lookahead::with_live_rack_config(&mut cache, Arc::new(verse_chunk), &base);
    assert!(Arc::ptr_eq(&patched.track_grooves, &verse));
}

    /// Sixteenths 2 and 10 of every bar, from a generator.
    const DRIVER_ON_TRACK_2: &str = "(if (= (mod (gen-tick) 8) 2) \
                                     (seq-emit :track 2 :at :now :note 0 :vel 1 :dur 0.1) nil)";
    const DRIVER_ON_TRACK_1: &str = "(if (= (mod (gen-tick) 8) 2) \
                                     (seq-emit :track 1 :at :now :note 0 :vel 1 :dur 0.1) nil)";

    #[test]
    fn another_generators_hits_on_the_trigger_track_open_the_gate_on_their_own_boundary() {
        let (_, hits, driven, errors) = generator_triggered_with_driver("2", Some(DRIVER_ON_TRACK_2));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(driven, [12_000, 60_000, 108_000, 156_000], "the driver plays track 2");
        assert_eq!(hits, driven, "each driver hit gates the generator on its own boundary");
    }

    #[test]
    fn a_driver_hit_gates_on_its_own_boundary_whatever_the_buffer_size() {
        // A quarter per lookahead call holds four sixteenth boundaries: the
        // driver's hit still opens the gate on the boundary it plays on.
        let (_, hits, driven, errors) =
            generator_triggered_with_driver_in_chunks("2", Some(DRIVER_ON_TRACK_2), 24_000);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(driven, [12_000, 60_000, 108_000, 156_000], "the driver plays track 2");
        assert_eq!(hits, driven);
    }

    #[test]
    fn a_generators_own_hits_on_its_trigger_track_do_not_gate_it() {
        // The gated generator plays track 1 and listens to track 1: only the
        // driver's hits open it, or it would retrigger itself every sixteenth.
        let (_, hits, _, errors) = generator_triggered_with_driver("1", Some(DRIVER_ON_TRACK_1));
        assert!(errors.is_empty(), "{errors:?}");
        let driver = [12_000, 60_000, 108_000, 156_000];
        let expected: Vec<u64> = driver.iter().flat_map(|&s| [s, s]).collect();
        assert_eq!(hits, expected, "driver hit + one gated hit per driver hit");
    }
