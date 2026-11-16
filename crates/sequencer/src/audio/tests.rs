/*!
Tests for the `audio` module, moved verbatim from the original single-file
`audio.rs`. Flat namespace via `use super::*`; fixtures build sequencer
state/snapshots directly and call the module's internals (no audio device
required).
*/

use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::{
    apply_rack_macros_at_step, apply_rack_macros_live, clear_active_keyboard_note_by_lid,
    off_step_macro_mask, rack_live_keys_play_mono,
    off_step_macro_targets, resolve_rack_slot_instrument_plocks,
    collect_rack_choke_group_track_releases, collect_rack_choke_group_voice_releases,
    for_each_custom_voice_route_update, free_patch_transport_route_cache_is_fresh,
    free_patch_transport_route_target, instrument_sound_fingerprint,
    apply_live_pad_variant, apply_pad_variant_to_sampler_params, key_locked_live_instrument_params,
    live_key_release_cuts_voice, resolve_rack_slot_sampler_defaults, resolve_rack_slot_sampler_params,
    mix_metronome,
    mute_group_winner_for_block_events, remap_route_after_track_delete,
    resolve_live_instrument_defaults, resolve_live_keyboard_transpose, resolve_slice,
    resolve_snapshot_instrument_defaults, resolved_chord_transpose, resolved_slot_param_value,
    coreaudio_client_channels, sampler_warp_runtime, select_output_channels, select_output_config,
    select_output_config_with_preferred_rate, store_active_keyboard_note, swing_delay_samples,
    take_active_keyboard_note, track_accepts_scheduled_trigger, ActiveKeyboardNote,
    ActiveKeyboardVoice, ActiveKeyboardVoiceTarget, BlockEvent, BlockEventKind, CountdownEvent,
    CountdownEventKind, CustomEnginePool, FixedOutputBlocks, FreePatchTransportRouteState,
    FreePatchTransportRouteTarget, GateOffEvent, GateOffTarget, HostTransportClockRuntime,
    MetronomeState, OutputBlockSizeObservation, OutputBlockSizeVerifier, OutputDeviceConfig,
    OutputFormatRange, RackSlotNoteOff, RetrigCustomVoice, RetrigEvent, RetrigTarget,
    SliceTriggerVerdict, FALLBACK_SAMPLE_RATE,
};
use crate::accumulator::{AccumulatorRuntimeState, ResolvedStep};
use crate::analysis::{pack_ptr, OnsetTableShared};
use crate::sequencer::MAX_TRACKS;

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires a default Linux audio output device"]
fn linux_cpal_output_stream_starts_and_renders_callbacks() {
    let engine = super::engine::init_engine().expect("Linux output stream should start");
    std::thread::sleep(std::time::Duration::from_millis(500));
    let super::engine::Engine {
        _stream, lg_ptr, ..
    } = engine;
    drop(_stream);
    unsafe {
        crate::audiograph::clear_os_workgroup();
        crate::audiograph::engine_stop_workers();
        crate::audiograph::destroy_live_graph(lg_ptr.0);
    }
}

#[cfg(target_os = "linux")]
#[test]
fn promote_current_thread_rt_promotes_above_workers_or_degrades_gracefully() {
    super::rtkit::start(false);

    fn current_policy_and_priority() -> (i32, i32) {
        let mut param = libc::sched_param { sched_priority: 0 };
        let mut policy: libc::c_int = 0;
        let rc =
            unsafe { libc::pthread_getschedparam(libc::pthread_self(), &mut policy, &mut param) };
        assert_eq!(rc, 0, "pthread_getschedparam failed");
        (policy, param.sched_priority)
    }

    // A dedicated thread stands in for the cpal callback thread so a
    // successful promotion never leaves the test-runner thread at SCHED_FIFO.
    std::thread::spawn(|| {
        // With rt scheduling disabled the promotion must be a no-op.
        unsafe {
            crate::audiograph::set_rt_priority(20);
            crate::audiograph::enable_rt_scheduling(false);
            crate::audiograph::promote_current_thread_rt();
        }
        assert_eq!(current_policy_and_priority(), (libc::SCHED_OTHER, 0));

        // Enabled, the callback thread requests base + 1. With an rtprio
        // grant it lands on SCHED_FIFO above the workers; without one it logs
        // the one-shot warning and continues at normal priority.
        unsafe {
            crate::audiograph::enable_rt_scheduling(true);
            crate::audiograph::promote_current_thread_rt();
            crate::audiograph::enable_rt_scheduling(false);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while unsafe { crate::audiograph::rt_status() }.callback_reported == 0
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (policy, priority) = current_policy_and_priority();
        if policy == libc::SCHED_FIFO {
            assert_eq!(
                priority, 21,
                "callback thread must sit one step above the workers' base priority"
            );
        } else if policy == libc::SCHED_RR {
            assert!(priority >= 1 && priority <= 21);
        } else {
            assert_eq!((policy, priority), (libc::SCHED_OTHER, 0));
        }
        let status = unsafe { crate::audiograph::rt_status() };
        assert_eq!(status.callback_reported, 1);
        assert_eq!(status.callback_policy, policy);
        assert_eq!(status.callback_priority, priority);
    })
    .join()
    .expect("promotion thread panicked");
}

#[cfg(target_os = "linux")]
#[test]
fn worker_startup_reports_achieved_policy() {
    super::rtkit::start(false);
    crate::audiograph::initialize_engine_for_test(128, 48_000);
    unsafe {
        crate::audiograph::set_rt_priority(20);
        crate::audiograph::enable_rt_scheduling(true);
        crate::audiograph::engine_start_workers(2);
    }

    let status = unsafe { crate::audiograph::rt_status() };
    assert_eq!(status.worker_count, 2);
    assert_eq!(status.workers_reported, 2);
    if status.worker_policy == libc::SCHED_FIFO {
        assert_eq!(status.worker_priority, 20);
    } else if status.worker_policy == libc::SCHED_RR {
        assert!(status.worker_priority >= 1 && status.worker_priority <= 20);
    } else {
        assert_eq!(status.worker_policy, libc::SCHED_OTHER);
        assert_eq!(status.worker_priority, 0);
    }
    assert_eq!(status.callback_reported, 0);
    assert_eq!(
        status.callback_policy,
        crate::audiograph::ENGINE_SCHED_POLICY_UNKNOWN
    );

    unsafe {
        crate::audiograph::engine_stop_workers();
    }
}

#[cfg(target_os = "linux")]
#[test]
fn scheduling_status_format_supports_fifo_and_rtkit_rr() {
    let mut status = crate::audiograph::EngineRtStatus {
        worker_count: 3,
        workers_reported: 3,
        worker_policy: libc::SCHED_FIFO,
        worker_priority: 20,
        callback_reported: 1,
        callback_policy: libc::SCHED_FIFO,
        callback_priority: 21,
    };
    assert_eq!(
        crate::audiograph::format_rt_status(status),
        "workers SCHED_FIFO priority 20, callback SCHED_FIFO priority 21"
    );

    status.worker_policy = libc::SCHED_RR;
    status.worker_priority = 15;
    status.callback_policy = libc::SCHED_RR;
    status.callback_priority = 16;
    assert_eq!(
        crate::audiograph::format_rt_status(status),
        "workers SCHED_RR priority 15, callback SCHED_RR priority 16"
    );
}

#[test]
fn output_block_size_verifier_confirms_match_and_reports_first_later_mismatch() {
    let mut verifier = OutputBlockSizeVerifier::new(512);
    assert_eq!(
        verifier.observe(512),
        Some(OutputBlockSizeObservation::Matched { frames: 512 })
    );
    assert_eq!(verifier.observe(512), None);
    assert_eq!(
        verifier.observe(256),
        Some(OutputBlockSizeObservation::Mismatched {
            requested: 512,
            actual: 256,
        })
    );
    assert_eq!(verifier.observe(1024), None);
}

// eseq-linux.73: CPAL/ALSA hands the callback whatever `avail_update` reports
// (235 frames on the Linux workstation for a 512-frame request), and generated
// DGenLisp spectral code only emits overlap-add output on hop-aligned block
// boundaries — so a 235-frame graph block silences the wet arm of every
// FFT-based effect. The adapter must therefore render exact blocks no matter
// what the device asks for.
#[test]
fn fixed_output_blocks_renders_exact_blocks_for_odd_device_requests() {
    const BLOCK: usize = 512;
    const CHANNELS: usize = 2;
    let mut blocks = FixedOutputBlocks::new(BLOCK, CHANNELS);
    let mut render_sizes = Vec::new();
    let mut next_sample = 0.0f32;

    // The device request pattern PipeWire actually produced, plus a request
    // larger than one block so the multi-block path is covered too.
    let mut served = Vec::new();
    for frames in [235usize, 235, 235, 1024, 7, 512] {
        let mut device = vec![0.0f32; frames * CHANNELS];
        blocks.serve(&mut device, |block| {
            render_sizes.push(block.len());
            for sample in block.iter_mut() {
                *sample = next_sample;
                next_sample += 1.0;
            }
        });
        served.extend_from_slice(&device);
    }

    assert!(
        render_sizes.iter().all(|len| *len == BLOCK * CHANNELS),
        "every render must see one whole graph block, got {render_sizes:?}"
    );
    // Nothing is dropped or repeated: the device sees the rendered stream verbatim.
    let expected: Vec<f32> = (0..served.len()).map(|index| index as f32).collect();
    assert_eq!(
        served, expected,
        "adapter must not drop or duplicate samples"
    );
}

// A host that already delivers exactly the requested block (CoreAudio) must not
// pay any latency for the adapter: one device request renders one block and
// drains it completely.
#[test]
fn fixed_output_blocks_adds_no_latency_when_device_matches_block() {
    const BLOCK: usize = 512;
    const CHANNELS: usize = 2;
    let mut blocks = FixedOutputBlocks::new(BLOCK, CHANNELS);
    for round in 0..4 {
        let mut renders = 0;
        let mut device = vec![0.0f32; BLOCK * CHANNELS];
        blocks.serve(&mut device, |block| {
            renders += 1;
            block.fill(round as f32);
        });
        assert_eq!(renders, 1, "one device block must cost exactly one render");
        assert!(device.iter().all(|sample| *sample == round as f32));
    }
}

#[test]
fn output_block_size_verifier_reports_first_callback_mismatch_once() {
    let mut verifier = OutputBlockSizeVerifier::new(512);
    assert_eq!(
        verifier.observe(1024),
        Some(OutputBlockSizeObservation::Mismatched {
            requested: 512,
            actual: 1024,
        })
    );
    assert_eq!(verifier.observe(512), None);
    assert_eq!(verifier.observe(256), None);
}

#[test]
fn host_transport_clock_anchor_changes_only_on_transport_edges() {
    let mut clock = HostTransportClockRuntime::default();
    let started = clock.sample(true, 4_800, 48_000.0, 120);
    assert_eq!(started.bar_phase, 0.0);

    let before_topology_change = clock.sample(true, 52_800, 48_000.0, 120);
    assert!((before_topology_change.bar_phase - 0.5).abs() < 1.0e-6);

    // Track publication and graph rebuilding happen between these callback
    // samples, but do not represent a transport edge. Keeping `playing=true`
    // must therefore continue from the original sample anchor.
    let after_topology_change = clock.sample(true, 76_800, 48_000.0, 120);
    assert!((after_topology_change.bar_phase - 0.75).abs() < 1.0e-6);

    let stopped = clock.sample(false, 80_000, 48_000.0, 120);
    assert_eq!(stopped.bar_phase, 0.0);
    let restarted = clock.sample(true, 90_000, 48_000.0, 120);
    assert_eq!(restarted.bar_phase, 0.0);
}

#[test]
fn track_delete_remaps_flat_and_rack_custom_routes_without_touching_survivors() {
    assert_eq!(remap_route_after_track_delete(1, 2), Some(1));
    assert_eq!(remap_route_after_track_delete(2, 2), None);
    assert_eq!(remap_route_after_track_delete(3, 2), Some(2));

    let before = crate::sequencer::rack_slot_pool_index(1, 4).unwrap();
    let deleted = crate::sequencer::rack_slot_pool_index(2, 4).unwrap();
    let shifted = crate::sequencer::rack_slot_pool_index(3, 4).unwrap();
    assert_eq!(remap_route_after_track_delete(before, 2), Some(before));
    assert_eq!(remap_route_after_track_delete(deleted, 2), None);
    assert_eq!(
        remap_route_after_track_delete(shifted, 2),
        crate::sequencer::rack_slot_pool_index(2, 4),
    );
}
use super::{preview, VoicePool};
use crate::effects::{
    EffectDescriptor, EffectSlotSnapshot, EffectSlotState, ParamDescriptor, ParamKind,
    ParamScaling, TensorParamDescriptor,
};
use crate::scheduled_event::{
    ScheduledChordData, ScheduledEvent, ScheduledEventKind, ScheduledInstrumentParamTarget,
    ScheduledInstrumentParams, ScheduledInstrumentTensorParams, ScheduledSamplerParams,
};
use crate::sequencer::{
    default_rack_macros, CustomInstrumentRunMode, InstrumentType, RackMacroCurve, RackMacroMapping,
    RackMacroTarget, RackSlotParam, RackSlotParamPlocks, RackSlotSnapshot, RackTrackSnapshot,
    SequencerState, SwingResolution, TrackSoundState,
};

fn active_keyboard_notes_fixture(
) -> [[Option<ActiveKeyboardNote>; crate::audio::MAX_VOICES]; crate::sequencer::MAX_TRACKS] {
    [[None; crate::audio::MAX_VOICES]; crate::sequencer::MAX_TRACKS]
}

#[test]
fn metronome_mix_emits_a_click_at_a_quarter_boundary() {
    let mut output = vec![0.0; 128 * 2];
    let mut metronome = MetronomeState::default();
    mix_metronome(&mut metronome, &mut output, 2, 48_000.0, 0.0, 120.0);
    assert!(
        output.iter().any(|sample| sample.abs() > 1.0e-6),
        "a metronome block starting on a beat should contain a click"
    );
}

#[test]
fn preview_mix_plays_the_clip_then_reports_stopped() {
    let mut voice = preview::PreviewVoice::default();
    // 16 stereo frames at the device rate: shorter than one block, so the
    // clip both sounds and finishes inside a single mix call.
    preview::play(Arc::new(vec![0.5f32; 32]), 48_000);
    assert!(preview::is_playing());
    let mut output = vec![0.0f32; 64 * 2];
    preview::mix_preview(&mut voice, &mut output, 2, 48_000.0);
    assert!(
        output.iter().any(|sample| sample.abs() > 1.0e-6),
        "the preview clip should be mixed into the output"
    );
    assert!(
        !preview::is_playing(),
        "a finished preview should publish stopped state"
    );
}

#[test]
fn rack_effect_plock_resolution_requires_matching_parameter_identity() {
    let descriptor = EffectDescriptor::builtin_filter();
    let mut slot = EffectSlotSnapshot::new_default(&descriptor, 42);
    let default = slot.defaults[1];
    assert!(slot.set_plock(3, 1, 0.75));
    assert_eq!(resolved_slot_param_value(&slot, 3, 1, default), 0.75);

    slot.plock_param_ids.set(3, 1, None);
    assert_eq!(resolved_slot_param_value(&slot, 3, 1, default), default);
}

fn rack_routing_test_slot() -> RackSlotSnapshot {
    RackSlotSnapshot {
        id: 0,
        instrument_type: InstrumentType::Sampler,
        instrument_run_mode: CustomInstrumentRunMode::Instrument,
        instrument_base_note_offset: 0.0,
        choke_group: None,
        gain: 1.0,
        pan: 0.0,
        mute: false,
        solo: false,
        enabled: true,
        max_polyphony: 1,
        param_plocks: RackSlotParamPlocks::new(),
        instrument_slot: EffectSlotSnapshot::new_empty(),
        effect_slots: RackSlotSnapshot::empty_effect_slots(),
        effect_descriptors: EffectDescriptor::default_full_chain(),
        custom_effect_names: RackSlotSnapshot::empty_effect_names(),
        track_sound_state: TrackSoundState::default(),
        sample_id: None,
    }
}

/// One slot whose gain is driven by macro 0 over 0..2.
fn rack_macro_test_rack() -> RackTrackSnapshot {
    let mut rack = RackTrackSnapshot::new(vec![rack_routing_test_slot()], default_rack_macros());
    rack.macros[0].value = 0.75;
    rack.macros[0].mappings.push(RackMacroMapping {
        target: RackMacroTarget::SlotParam {
            slot: 0,
            param: "gain".to_string(),
        },
        range_min: 0.0,
        range_max: 2.0,
        curve: RackMacroCurve::Linear,
    });
    rack
}

#[test]
fn rack_macro_is_effective_default_beneath_target_plock() {
    let mut rack = RackTrackSnapshot::new(vec![rack_routing_test_slot()], default_rack_macros());
    rack.macros[0].value = 0.75;
    rack.macros[0].mappings.push(RackMacroMapping {
        target: RackMacroTarget::SlotParam {
            slot: 0,
            param: "gain".to_string(),
        },
        range_min: 0.0,
        range_max: 2.0,
        curve: RackMacroCurve::Linear,
    });
    apply_rack_macros_at_step(
        &mut rack,
        2,
        [None; crate::sequencer::RACK_MACRO_COUNT],
        [None; crate::sequencer::RACK_MACRO_COUNT],
    );
    assert_eq!(rack.slots[0].gain, 1.5);

    rack.macros[0].plocks[2] = Some(0.25);
    apply_rack_macros_at_step(
        &mut rack,
        2,
        [None; crate::sequencer::RACK_MACRO_COUNT],
        [None; crate::sequencer::RACK_MACRO_COUNT],
    );
    assert_eq!(rack.slots[0].gain, 0.5);

    rack.slots[0].param_plocks.set(2, RackSlotParam::Gain, 0.25);
    apply_rack_macros_at_step(
        &mut rack,
        2,
        [None; crate::sequencer::RACK_MACRO_COUNT],
        [None; crate::sequencer::RACK_MACRO_COUNT],
    );
    assert_eq!(
        rack.slots[0].param_value_at_step(RackSlotParam::Gain, 2),
        0.25
    );
}

#[test]
fn published_rack_snapshot_observes_live_macro_defaults_and_plocks() {
    let state = SequencerState::new(1, vec![Vec::new()]);
    let mut rack = RackTrackSnapshot::new(vec![rack_routing_test_slot()], default_rack_macros());
    rack.macros[0].mappings.push(RackMacroMapping {
        target: RackMacroTarget::SlotParam {
            slot: 0,
            param: "gain".to_string(),
        },
        range_min: 0.0,
        range_max: 2.0,
        curve: RackMacroCurve::Linear,
    });
    state.set_rack_track_for_all_pattern_snapshots(0, rack);
    state.publish_scheduler_snapshot();

    let snapshot = state.latest_scheduler_snapshot();
    let mut published_rack = snapshot.tracks[0]
        .rack_track
        .clone()
        .expect("published rack snapshot");
    let macro_id = crate::sequencer::RackMacroId::from_index(0).expect("macro id");

    state.set_live_rack_macro_default(0, macro_id, 0.75);
    apply_rack_macros_at_step(
        &mut published_rack,
        2,
        [None; crate::sequencer::RACK_MACRO_COUNT],
        [None; crate::sequencer::RACK_MACRO_COUNT],
    );
    assert_eq!(published_rack.slots[0].gain, 1.5);

    assert!(state.set_rack_macro_plocks_in_current_pattern(0, macro_id, &[2], 0.25));
    apply_rack_macros_at_step(
        &mut published_rack,
        2,
        [None; crate::sequencer::RACK_MACRO_COUNT],
        [None; crate::sequencer::RACK_MACRO_COUNT],
    );
    assert_eq!(published_rack.slots[0].gain, 0.5);
}

/// A live (keyboard/MIDI) rack note must sound at the macro knob's CURRENT
/// position: the runtime default the control thread updates on every turn,
/// never the stale snapshot value, and never a step p-lock (there is no
/// step). Before this, a fresh voice was stamped with pre-knob defaults
/// while the voice sounding during the turn had the live push.
#[test]
fn frozen_rack_macro_rows_preserve_automation_and_follow_only_explicit_live_edits() {
    let state = SequencerState::new(1, Vec::new());
    state.set_rack_track_for_all_pattern_snapshots(0, rack_macro_test_rack());
    let capture = |base, locked| {
        let mut data = crate::sequencer::PatternSnapshot::new_default(1, &[])
            .track_pattern_data(0).unwrap();
        let mut rack = rack_macro_test_rack();
        rack.macros[0].value = base;
        rack.macros[0].plocks[3] = Some(locked);
        data.rack_track = Some(rack);
        crate::sequencer::SequencerSnapshot::capture_from_track_pattern_data(
            &state, &[data], Vec::new(), Vec::new(), Vec::new(), Default::default(), Default::default(),
            Default::default(),
        )
    };
    let first = capture(0.2, 0.3);
    let second = capture(0.8, 0.9);
    let gain = |snapshot: &crate::sequencer::SequencerSnapshot, step| {
        let mut rack = snapshot.tracks[0].rack_track.clone().unwrap();
        apply_rack_macros_at_step(&mut rack, step,
            [None; crate::sequencer::RACK_MACRO_COUNT], [None; crate::sequencer::RACK_MACRO_COUNT]);
        rack.slots[0].gain
    };
    assert_eq!(gain(&first, 0), 0.4);
    assert_eq!(gain(&first, 3), 0.6);
    assert_eq!(gain(&second, 0), 1.6);
    assert_eq!(gain(&second, 3), 1.8);
    state.set_live_rack_macro_default(0, crate::sequencer::RackMacroId::from_index(0).unwrap(), 0.7);
    // Publishing/synchronizing another row isn't a controller edit and
    // cannot replace the explicit knob position or either chunk's locks.
    state.publish_scheduler_snapshot();
    assert_eq!(gain(&first, 0), 1.4);
    assert_eq!(gain(&first, 3), 0.6);
    assert_eq!(gain(&second, 3), 1.8);
}

#[test]
fn live_rack_note_applies_macros_at_their_current_knob_position() {
    let state = crate::sequencer::SequencerState::new(1, vec![]);
    let mut rack = rack_macro_test_rack();
    rack.macros[0].plocks[2] = Some(0.1);
    state.set_rack_track_for_all_pattern_snapshots(0, rack);
    state.publish_scheduler_snapshot();
    let macro_id = crate::sequencer::RackMacroId::from_index(0).expect("macro id");
    let published = || {
        state
            .latest_scheduler_snapshot()
            .tracks[0]
            .rack_track
            .clone()
            .expect("published rack snapshot")
    };

    // Knob turned after the snapshot was published: the runtime default moves,
    // the snapshot's stored value (0.75) does not.
    state.set_live_rack_macro_default(0, macro_id, 0.25);
    let mut live = published();
    assert_eq!(live.macros[0].value, 0.75, "snapshot is stale by design");
    apply_rack_macros_live(&mut live, [None; crate::sequencer::RACK_MACRO_COUNT]);
    assert_eq!(live.slots[0].gain, 0.5, "0.25 over the 0..2 range, plock at step 2 ignored");

    // A held print latch beats the knob position.
    let mut printing = [None; crate::sequencer::RACK_MACRO_COUNT];
    printing[0] = Some(1.0);
    let mut live = published();
    apply_rack_macros_live(&mut live, printing);
    assert_eq!(live.slots[0].gain, 2.0);
}

/// A held record-print latch on a rack macro (knob turned while play+record
/// is on) must be heard on the very next trigger, ahead of the step's own
/// p-lock and any process overlay — the printed p-locks land behind the
/// scheduled playhead and are otherwise only audible one loop later.
#[test]
fn rack_macro_print_override_beats_plock_and_process_overlay() {
    let state = crate::sequencer::SequencerState::new(1, vec![]);
    let mut rack = rack_macro_test_rack();
    rack.macros[0].plocks[2] = Some(0.25);
    let mut process_values = [None; crate::sequencer::RACK_MACRO_COUNT];
    process_values[0] = Some(0.5);

    state.rack_macro_print_override.set(0, &[(0, 1.0)]);
    let print_values = state.rack_macro_print_override.values_for_track(0);
    assert_eq!(print_values[0], Some(1.0));
    assert!(print_values[1..].iter().all(Option::is_none));
    apply_rack_macros_at_step(&mut rack, 2, process_values, print_values);
    assert_eq!(rack.slots[0].gain, 2.0, "latched 1.0 maps to the 0..2 range top");

    // Armed for another track: no substitution.
    assert!(state
        .rack_macro_print_override
        .values_for_track(1)
        .iter()
        .all(Option::is_none));

    state.rack_macro_print_override.clear();
    let mut rack = rack_macro_test_rack();
    rack.macros[0].plocks[2] = Some(0.25);
    apply_rack_macros_at_step(
        &mut rack,
        2,
        process_values,
        state.rack_macro_print_override.values_for_track(0),
    );
    assert_eq!(rack.slots[0].gain, 1.0, "cleared: process overlay 0.5 wins over the p-lock");
}

/// Off-step rack p-locks (the rack analog of `InstrumentParams` on an
/// inactive step): only macros locked at the step or held by a print latch
/// are live, and their mapping targets are what gets pushed.
#[test]
fn off_step_macro_mask_selects_locked_or_printing_macros_and_their_targets() {
    let mut rack = rack_macro_test_rack();
    rack.macros[1].plocks[5] = Some(0.3);
    rack.macros[1].mappings.push(RackMacroMapping {
        target: RackMacroTarget::SlotInstrumentParam {
            slot: 0,
            param_index: 2,
            param: String::new(),
        },
        range_min: 0.0,
        range_max: 1.0,
        curve: RackMacroCurve::Linear,
    });
    let mut print_values = [None; crate::sequencer::RACK_MACRO_COUNT];
    print_values[3] = Some(0.9);

    let none = off_step_macro_mask(&rack, 4, &[None; crate::sequencer::RACK_MACRO_COUNT]);
    assert!(none.iter().all(|live| !live), "no lock, no latch: nothing is live");

    let mask = off_step_macro_mask(&rack, 5, &print_values);
    assert!(!mask[0], "macro 0 has a base value but no lock at step 5");
    assert!(mask[1], "macro 1 is p-locked at step 5");
    assert!(mask[3], "macro 3 is print-latched");
    let targets = off_step_macro_targets(&rack, &mask);
    assert_eq!(targets.len(), 1, "only macro 1 has a mapping: {targets:?}");
    assert!(matches!(
        targets[0],
        RackMacroTarget::SlotInstrumentParam { slot: 0, param_index: 2, .. }
    ));

    assert!(rack.step_has_plocks(5));
    assert!(!rack.step_has_plocks(4));
}

#[test]
fn rack_slot_instrument_plocks_resolve_only_locked_or_macro_driven_params() {
    let descriptor = EffectDescriptor::builtin_sampler();
    let mut slot = EffectSlotSnapshot::new_default_with_modulator(&descriptor, 46, 0);
    let step = 2;
    let speed_idx = super::snapshot_slot_param_index_by_node_idx(
        &slot,
        crate::instruments::sampler::PARAM_SPEED as u32,
    )
    .expect("speed param");
    slot.set_plock(step, speed_idx, 2.0);
    // Project/sound loading rebinds the descriptor. That can leave identity
    // metadata on empty cells; identity alone must never count as a lock.
    slot.sync_to_descriptor_with_modulator(&descriptor, 47, 0);

    let locked_only = resolve_rack_slot_instrument_plocks(&slot, step, |_| false);
    assert_eq!(
        locked_only.as_slice(),
        &[crate::scheduled_event::ScheduledInstrumentParam {
            target: ScheduledInstrumentParamTarget::Synth,
            idx: crate::instruments::sampler::PARAM_SPEED,
            span: 1,
            value: 2.0,
        }],
        "an unlocked step contributes nothing but its explicit p-lock"
    );
    assert!(resolve_rack_slot_instrument_plocks(&slot, step + 1, |_| false).is_empty());

    // A macro-driven param is pushed at its (macro-written) default even
    // without a lock of its own.
    let scrub_idx = super::snapshot_slot_param_index_by_node_idx(
        &slot,
        crate::instruments::sampler::PARAM_SCRUB_OFFSET as u32,
    )
    .expect("scrub param");
    slot.defaults[scrub_idx] = 0.4;
    let with_macro = resolve_rack_slot_instrument_plocks(&slot, step + 1, |p| p == scrub_idx);
    assert_eq!(
        with_macro.as_slice(),
        &[crate::scheduled_event::ScheduledInstrumentParam {
            target: ScheduledInstrumentParamTarget::Synth,
            idx: crate::instruments::sampler::PARAM_SCRUB_OFFSET,
            span: 1,
            value: 0.4,
        }]
    );
}

fn audio_test_param(name: &str, default: f32, node_param_idx: u32) -> ParamDescriptor {
    ParamDescriptor {
        name: name.to_string(),
        min: -20_000.0,
        max: 20_000.0,
        default,
        kind: ParamKind::Continuous { unit: None },
        scaling: ParamScaling::Linear,
        node_param_idx,
        node_param_span: 1,
        percent_ratio: false,
        host_control: None,
        ui_metadata: None,
    }
}

fn param_value(params: &ScheduledInstrumentParams, idx: u64) -> Option<f32> {
    params
        .iter()
        .find(|param| param.target == ScheduledInstrumentParamTarget::Synth && param.idx == idx)
        .map(|param| param.value)
}

#[test]
fn custom_pitch_midi_note_uses_c4_zero_and_base_offset() {
    assert_eq!(super::custom_pitch_midi_note(0.0, 0.0), 60);
    assert_eq!(super::custom_pitch_midi_note(2.0, 0.0), 62);
    assert_eq!(super::custom_pitch_midi_note(0.0, 12.0), 72);
}

#[test]
fn key_locked_live_instrument_params_apply_per_note_after_base_offset() {
    let state = SequencerState::new(1, Vec::new());
    let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
        name: "key-lock-test".to_string(),
        input_channels: 0,
        output_channels: 2,
        instrument_modulators: Vec::new(),
        declared_latency_samples: None,
        instrument_modulation_targets: Vec::new(),
        tensor_params: Vec::new(),
        params: vec![
            audio_test_param("cutoff", 100.0, 0),
            audio_test_param("detune", 0.0, 1),
        ],
    });
    let slot = &state.pattern.instrument_slots[0];
    slot.apply_descriptor(&desc, 42);
    slot.defaults.set(0, 100.0);
    slot.defaults.set(1, 0.0);
    slot.set_key_lock(60, 1, -12.0);
    slot.set_key_lock(62, 1, -7.0);
    slot.set_key_lock(72, 1, 7.0);

    let base_params = resolve_live_instrument_defaults(&state, 0);
    let c4_params = key_locked_live_instrument_params(&state, 0, 0.0, 0.0, None, &base_params);
    let d4_params = key_locked_live_instrument_params(&state, 0, 2.0, 0.0, None, &base_params);
    let offset_params = key_locked_live_instrument_params(&state, 0, 0.0, 12.0, None, &base_params);

    assert_eq!(param_value(&c4_params, 1), Some(-12.0));
    assert_eq!(param_value(&d4_params, 1), Some(-7.0));
    assert_eq!(param_value(&offset_params, 1), Some(7.0));
}

/// Live jamming and playback of the recorded jam must agree: an ungated track
/// is a one-shot on both paths, so key-up cuts nothing.
#[test]
fn live_key_release_only_cuts_gated_tracks() {
    let state = SequencerState::new(1, vec![crate::sequencer::default_empty_effect_chain()]);
    assert!(
        state.pattern.track_params[0].is_gate_on(),
        "tracks default to gated"
    );
    assert!(live_key_release_cuts_voice(&state, 0));

    state.pattern.track_params[0].toggle_gate();
    assert!(
        !live_key_release_cuts_voice(&state, 0),
        "an ungated track must ring out past key-up, matching the sequenced path"
    );
}

#[test]
fn live_keyboard_defaults_use_macro_effective_scheduler_snapshot() {
    let desc = EffectDescriptor::builtin_filter();
    let state = SequencerState::new(1, vec![crate::sequencer::default_empty_effect_chain()]);
    state.pattern.instrument_slots[0].apply_descriptor(&desc, 42);
    let param_id = state.pattern.instrument_slots[0].param_node_id(0);
    let mut macros = crate::macro_engine::MacroEngine::default();
    let macro_id = macros
        .create_macro("keyboard", crate::macro_engine::MacroKind::Mapped)
        .expect("macro");
    macros
        .add_mapping(
            macro_id,
            crate::macro_engine::MacroMapping::new_resolved(
                0,
                crate::process::ParamTarget::InstrumentParam {
                    param: desc.params[0].name.clone(),
                    param_id,
                },
                Some(0),
                100.0,
                900.0,
                crate::macro_engine::MacroCurve::Linear,
            )
            .expect("mapping"),
        )
        .expect("mapped");

    let snapshot = state.publish_macro_overrides(macros.override_snapshot());
    let defaults = resolve_snapshot_instrument_defaults(&snapshot, 0);

    assert_eq!(
        param_value(&defaults, desc.params[0].node_param_idx as u64),
        Some(100.0),
        "a macro at zero must initialize a new keyboard voice at its mapped minimum"
    );
}

#[test]
fn key_locked_live_instrument_params_keep_step_plocks_per_param() {
    let state = SequencerState::new(1, Vec::new());
    let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
        name: "key-lock-precedence-test".to_string(),
        input_channels: 0,
        output_channels: 2,
        instrument_modulators: Vec::new(),
        declared_latency_samples: None,
        instrument_modulation_targets: Vec::new(),
        tensor_params: Vec::new(),
        params: vec![
            audio_test_param("cutoff", 100.0, 0),
            audio_test_param("detune", 0.0, 1),
        ],
    });
    let slot = &state.pattern.instrument_slots[0];
    slot.apply_descriptor(&desc, 42);
    slot.defaults.set(0, 100.0);
    slot.defaults.set(1, 0.0);
    slot.set_key_lock(60, 0, 3_000.0);
    slot.set_key_lock(60, 1, -40.0);
    slot.set_plock(5, 0, 2_000.0);

    let mut base_params = resolve_live_instrument_defaults(&state, 0);
    for param in &mut base_params {
        if param.target == ScheduledInstrumentParamTarget::Synth && param.idx == 0 {
            param.value = 2_000.0;
        }
    }

    let merged = key_locked_live_instrument_params(&state, 0, 0.0, 0.0, Some(5), &base_params);

    assert_eq!(
        param_value(&merged, 0),
        Some(2_000.0),
        "valid step p-lock should win for the same param"
    );
    assert_eq!(
        param_value(&merged, 1),
        Some(-40.0),
        "step p-lock on cutoff must not suppress detune's key lock"
    );
}

/// docs/rack-pad-variants-spec.md §2.3/§4.1: patch default → key lock → pad
/// variant → step p-lock, per parameter; the plain pad and an unknown
/// variant id layer nothing; a value naming no param is ignored.
#[test]
fn pad_variant_layers_over_key_locks_under_step_plocks() {
    let state = SequencerState::new(1, Vec::new());
    let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
        name: "pad-variant-test".to_string(),
        input_channels: 0,
        output_channels: 2,
        instrument_modulators: Vec::new(),
        declared_latency_samples: None,
        instrument_modulation_targets: Vec::new(),
        tensor_params: Vec::new(),
        params: vec![
            audio_test_param("cutoff", 100.0, 0),
            audio_test_param("detune", 0.0, 1),
            audio_test_param("decay", 0.5, 2),
        ],
    });
    let slot = &state.pattern.instrument_slots[0];
    slot.apply_descriptor(&desc, 42);
    slot.defaults.set(0, 100.0);
    slot.defaults.set(1, 0.0);
    slot.defaults.set(2, 0.5);
    slot.set_key_lock(60, 1, -40.0);
    slot.set_key_lock(60, 2, 0.9);
    slot.set_plock(5, 0, 2_000.0);
    state.set_scratch_runtime_descriptors(vec![Vec::new()], vec![desc.clone()]);
    state.set_rack_pad_variants(vec![crate::sequencer::pad_variants::RackPadVariantRuntime {
        track: 0,
        variant: 2,
        values: vec![
            ("cutoff".to_string(), 4_000.0),
            ("detune".to_string(), -20.0),
            ("no-such-param".to_string(), 1.0),
        ],
    }]);
    let snapshot = state.publish_scheduler_snapshot();
    assert!(snapshot.pad_variants.get(0, 0).is_none(), "plain pad layers nothing");
    assert!(snapshot.pad_variants.get(0, 9).is_none(), "unknown id plays plain");
    let overlay = snapshot.pad_variants.get(0, 2).expect("variant 2 resolved");
    assert_eq!(overlay.instrument.len(), 2, "unknown names are skipped");

    let mut base_params = resolve_live_instrument_defaults(&state, 0);
    for param in &mut base_params {
        if param.target == ScheduledInstrumentParamTarget::Synth && param.idx == 0 {
            param.value = 2_000.0;
        }
    }
    // A step with a cutoff p-lock: the p-lock wins cutoff, the variant beats
    // detune's key lock, and decay (not in the variant) keeps its key lock.
    let mut on_plocked_step =
        key_locked_live_instrument_params(&state, 0, 0.0, 0.0, Some(5), &base_params);
    apply_live_pad_variant(&state, 0, &overlay.instrument, Some(5), &mut on_plocked_step);
    assert_eq!(param_value(&on_plocked_step, 0), Some(2_000.0));
    assert_eq!(param_value(&on_plocked_step, 1), Some(-20.0));
    assert_eq!(param_value(&on_plocked_step, 2), Some(0.9));

    // A step without p-locks: the variant's cutoff applies.
    let base_params = resolve_live_instrument_defaults(&state, 0);
    let mut plain_step = key_locked_live_instrument_params(&state, 0, 0.0, 0.0, Some(1), &base_params);
    apply_live_pad_variant(&state, 0, &overlay.instrument, Some(1), &mut plain_step);
    assert_eq!(param_value(&plain_step, 0), Some(4_000.0));
}

/// A variant resolved against one instrument must not land on whatever
/// param sits at the same index after the instrument changes.
#[test]
fn pad_variant_skips_values_whose_param_identity_changed() {
    let state = SequencerState::new(1, Vec::new());
    let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
        name: "pad-variant-identity-test".to_string(),
        input_channels: 0,
        output_channels: 2,
        instrument_modulators: Vec::new(),
        declared_latency_samples: None,
        instrument_modulation_targets: Vec::new(),
        tensor_params: Vec::new(),
        params: vec![audio_test_param("cutoff", 100.0, 0)],
    });
    state.pattern.instrument_slots[0].apply_descriptor(&desc, 42);
    state.set_scratch_runtime_descriptors(vec![Vec::new()], vec![desc.clone()]);
    state.set_rack_pad_variants(vec![crate::sequencer::pad_variants::RackPadVariantRuntime {
        track: 0,
        variant: 1,
        values: vec![("cutoff".to_string(), 4_000.0)],
    }]);
    let snapshot = state.publish_scheduler_snapshot();
    let overlay = snapshot.pad_variants.get(0, 1).expect("resolved").clone();
    // The live slot moves to a different node before the snapshot catches up.
    state.pattern.instrument_slots[0].apply_descriptor(&desc, 77);
    let mut params = resolve_live_instrument_defaults(&state, 0);
    apply_live_pad_variant(&state, 0, &overlay.instrument, None, &mut params);
    assert_eq!(param_value(&params, 0), Some(100.0));
}

/// docs/rack-pad-variants-spec.md §4.5: a sampler member's variant lands
/// on the trigger's host params (its `start`/`end` cut), in stored units,
/// under a step p-lock; a cut the variant sets is pinned like a p-locked
/// one so slice mode cannot overwrite it.
#[test]
fn pad_variant_cuts_a_sampler_between_its_start_and_end() {
    let state = SequencerState::new(1, Vec::new());
    let desc = crate::effects::EffectDescriptor::builtin_sampler();
    let slot = &state.pattern.instrument_slots[0];
    slot.apply_descriptor(&desc, 42);
    slot.set_plock(5, crate::instruments::sampler::SLOT_PARAM_START, 0.1);
    state.set_scratch_runtime_descriptors(vec![Vec::new()], vec![desc.clone()]);
    state.set_rack_pad_variants(vec![crate::sequencer::pad_variants::RackPadVariantRuntime {
        track: 0,
        variant: 1,
        // What the panel shows: start and end in percent.
        values: vec![
            ("start".to_string(), 25.0),
            ("end".to_string(), 50.0),
            ("reverse".to_string(), 1.0),
            ("slice base".to_string(), -3.0),
        ],
    }]);
    let snapshot = state.publish_scheduler_snapshot();
    let slot = &snapshot.tracks[0].instrument_slot;
    let overlay = snapshot.pad_variants.get(0, 1).expect("variant resolved");
    assert_eq!(overlay.instrument.len(), 4);

    // The plain pad: the whole sample.
    let plain = resolve_rack_slot_sampler_params(slot, 1);
    assert_eq!((plain.start_point, plain.end_point), (0.0, 1.0));
    assert!(!plain.start_point_locked && !plain.end_point_locked);

    let mut hit = resolve_rack_slot_sampler_params(slot, 1);
    apply_pad_variant_to_sampler_params(slot, &overlay.instrument, Some(1), &mut hit);
    assert_eq!((hit.start_point, hit.end_point), (0.25, 0.5));
    assert!(hit.start_point_locked && hit.end_point_locked);
    assert_eq!(hit.reverse, 1.0);
    assert_eq!(hit.slice_base, -3.0, "a host control with no node identity");

    // A live pad hit has no step.
    let mut live = resolve_rack_slot_sampler_defaults(slot);
    apply_pad_variant_to_sampler_params(slot, &overlay.instrument, None, &mut live);
    assert_eq!((live.start_point, live.end_point), (0.25, 0.5));

    // Step 5 p-locks start: the p-lock keeps it, the variant still sets end.
    let mut locked = resolve_rack_slot_sampler_params(slot, 5);
    apply_pad_variant_to_sampler_params(slot, &overlay.instrument, Some(5), &mut locked);
    assert_eq!((locked.start_point, locked.end_point), (0.1, 0.5));
}

#[test]
fn key_locked_live_instrument_params_drop_stale_key_lock_identity() {
    let state = SequencerState::new(1, Vec::new());
    let desc = crate::effects::EffectDescriptor::new(crate::effects::EffectDescriptorData {
        name: "key-lock-stale-id-test".to_string(),
        input_channels: 0,
        output_channels: 2,
        instrument_modulators: Vec::new(),
        declared_latency_samples: None,
        instrument_modulation_targets: Vec::new(),
        tensor_params: Vec::new(),
        params: vec![audio_test_param("cutoff", 100.0, 0)],
    });
    let slot = &state.pattern.instrument_slots[0];
    slot.apply_descriptor(&desc, 42);
    slot.defaults.set(0, 100.0);
    slot.key_locks.set(60, 0, 3_000.0);

    let base_params = resolve_live_instrument_defaults(&state, 0);
    let merged = key_locked_live_instrument_params(&state, 0, 0.0, 0.0, None, &base_params);

    assert_eq!(param_value(&merged, 0), Some(100.0));
}

#[test]
fn rack_choke_group_releases_matching_sampler_and_custom_slots() {
    let mut released_sampler = rack_routing_test_slot();
    released_sampler.choke_group = Some(2);
    let mut triggering_sampler = rack_routing_test_slot();
    triggering_sampler.choke_group = Some(2);
    let mut unrelated_sampler = rack_routing_test_slot();
    unrelated_sampler.choke_group = Some(3);

    let released_pool_id = crate::sequencer::rack_slot_pool_index(0, 0).unwrap();
    let unrelated_pool_id = crate::sequencer::rack_slot_pool_index(0, 2).unwrap();
    let mut voice_pools: Vec<VoicePool> =
        (0..=unrelated_pool_id).map(|_| VoicePool::new()).collect();
    let mut custom_engine_pools: Vec<CustomEnginePool> =
        (0..=6).map(|_| CustomEnginePool::new()).collect();
    let mut countdown_events = vec![CountdownEvent {
        remaining_samples: 32.0,
        period_samples: 0.0,
        repeats: 0,
        pattern_epoch: 0,
        seq: 0,
        kind: CountdownEventKind::GateOff(GateOffEvent {
            audition_generation: 0,
            track_idx: 0,
            logical_id: 10,
            target: GateOffTarget::Sampler { gatepitch_id: 0 },
        }),
    }];
    let mut block_events = vec![BlockEvent {
        frame_offset: 4,
        seq: 1,
        kind: BlockEventKind::GateOff(GateOffEvent {
            audition_generation: 0,
            track_idx: 0,
            logical_id: 20,
            target: GateOffTarget::Sampler { gatepitch_id: 0 },
        }),
    }];
    voice_pools[released_pool_id].add_voice(10, 100);
    voice_pools[released_pool_id].voices[0].active = true;
    voice_pools[unrelated_pool_id].add_voice(20, 200);
    voice_pools[unrelated_pool_id].voices[0].active = true;

    let sampler_rack = RackTrackSnapshot::new(
        vec![released_sampler, triggering_sampler, unrelated_sampler],
        crate::sequencer::default_rack_macros(),
    );
    let sampler_note_offs = collect_rack_choke_group_voice_releases(
        &mut voice_pools,
        &mut custom_engine_pools,
        &mut countdown_events,
        &mut block_events,
        0,
        &sampler_rack,
        1,
        2,
        1_000,
    );

    assert!(
        !voice_pools[released_pool_id].voices[0].active,
        "matching sampler slot should be released"
    );
    assert!(
        voice_pools[unrelated_pool_id].voices[0].active,
        "unrelated sampler choke group should remain active"
    );
    assert_eq!(
        sampler_note_offs.as_slice(),
        &[RackSlotNoteOff::Sampler { logical_id: 10 }]
    );
    assert!(
        countdown_events.is_empty(),
        "released sampler gate-off countdown should be cancelled"
    );
    assert_eq!(
        block_events.len(),
        1,
        "unrelated sampler gate-off block event should remain"
    );

    let mut released_custom = rack_routing_test_slot();
    released_custom.instrument_type = InstrumentType::Custom;
    released_custom.choke_group = Some(7);
    released_custom.track_sound_state.engine_id = Some(4);
    let mut triggering_custom = rack_routing_test_slot();
    triggering_custom.instrument_type = InstrumentType::Custom;
    triggering_custom.choke_group = Some(7);
    triggering_custom.track_sound_state.engine_id = Some(5);
    let mut unrelated_custom = rack_routing_test_slot();
    unrelated_custom.instrument_type = InstrumentType::Custom;
    unrelated_custom.choke_group = Some(8);
    unrelated_custom.track_sound_state.engine_id = Some(6);

    custom_engine_pools[4].add_voice(30);
    custom_engine_pools[4].voices[0].active = true;
    custom_engine_pools[4].voices[0].assigned_track = Some(0);
    custom_engine_pools[4].voices[0].assigned_route = Some(released_pool_id);
    custom_engine_pools[6].add_voice(40);
    custom_engine_pools[6].voices[0].active = true;
    custom_engine_pools[6].voices[0].assigned_track = Some(0);
    custom_engine_pools[6].voices[0].assigned_route = Some(unrelated_pool_id);
    countdown_events.push(CountdownEvent {
        remaining_samples: 32.0,
        period_samples: 0.0,
        repeats: 0,
        pattern_epoch: 0,
        seq: 2,
        kind: CountdownEventKind::GateOff(GateOffEvent {
            audition_generation: 0,
            track_idx: 0,
            logical_id: 30,
            target: GateOffTarget::Custom {
                engine_id: 4,
                free_patch: false,
            },
        }),
    });
    block_events.push(BlockEvent {
        frame_offset: 12,
        seq: 3,
        kind: BlockEventKind::GateOff(GateOffEvent {
            audition_generation: 0,
            track_idx: 0,
            logical_id: 40,
            target: GateOffTarget::Custom {
                engine_id: 6,
                free_patch: false,
            },
        }),
    });

    let custom_rack = RackTrackSnapshot::new(
        vec![released_custom, triggering_custom, unrelated_custom],
        crate::sequencer::default_rack_macros(),
    );
    let custom_note_offs = collect_rack_choke_group_voice_releases(
        &mut voice_pools,
        &mut custom_engine_pools,
        &mut countdown_events,
        &mut block_events,
        0,
        &custom_rack,
        1,
        7,
        1_016,
    );

    assert!(
        !custom_engine_pools[4].voices[0].active,
        "matching custom slot should be released"
    );
    assert_eq!(
        custom_engine_pools[4].voices[0].release_started_sample,
        Some(1_016),
        "custom release should use the provided release sample"
    );
    assert!(
        custom_engine_pools[6].voices[0].active,
        "unrelated custom choke group should remain active"
    );
    assert_eq!(
        custom_note_offs.as_slice(),
        &[RackSlotNoteOff::Custom { logical_id: 30 }]
    );
    assert!(
        countdown_events.is_empty(),
        "released custom gate-off countdown should be cancelled"
    );
    assert_eq!(
        block_events.len(),
        2,
        "unrelated sampler and custom gate-off block events should remain"
    );
}

/// Drum rack v2 choke: pads are member tracks, so a hit on one pad releases
/// the sounding voices of the other member tracks in its choke group and
/// nothing else (docs/drum-rack-v2-spec.md, "Trigger routing").
#[test]
fn rack_v2_choke_group_cuts_other_member_tracks_across_instruments() {
    // Track 0 (sampler) and track 1 (custom) share rack 3's choke group 1;
    // track 2 sits in the same rack with no choke; track 3 is another rack's
    // choke group 1 — same group number, different rack.
    let state = SequencerState::new(
        4,
        (0..4)
            .map(|_| crate::sequencer::default_empty_effect_chain())
            .collect(),
    );
    let key = crate::sequencer::rack_choke_key(3, 1);
    state.runtime.rack_choke_keys[0].store(key, Ordering::Release);
    state.runtime.rack_choke_keys[1].store(key, Ordering::Release);
    state.runtime.rack_choke_keys[2].store(0, Ordering::Release);
    state.runtime.rack_choke_keys[3]
        .store(crate::sequencer::rack_choke_key(4, 1), Ordering::Release);
    for track in [0usize, 2, 3] {
        state.runtime.instrument_type_flags[track]
            .store(InstrumentType::Sampler.runtime_flag(), Ordering::Relaxed);
    }
    state.runtime.instrument_type_flags[1]
        .store(InstrumentType::Custom.runtime_flag(), Ordering::Relaxed);
    state.runtime.track_engine_ids[1].store(2, Ordering::Relaxed);

    let mut voice_pools: Vec<VoicePool> = (0..4).map(|_| VoicePool::new()).collect();
    let mut custom_engine_pools: Vec<CustomEnginePool> =
        (0..3).map(|_| CustomEnginePool::new()).collect();
    for (track, lid) in [(0usize, 10u64), (2, 30), (3, 40)] {
        voice_pools[track].add_voice(lid, 100 + track as i32);
        voice_pools[track].voices[0].active = true;
    }
    custom_engine_pools[2].add_voice(20);
    custom_engine_pools[2].voices[0].active = true;
    custom_engine_pools[2].voices[0].assigned_track = Some(1);

    let mut countdown_events = vec![CountdownEvent {
        remaining_samples: 32.0,
        period_samples: 0.0,
        repeats: 0,
        pattern_epoch: 0,
        seq: 0,
        kind: CountdownEventKind::GateOff(GateOffEvent {
            audition_generation: 0,
            track_idx: 0,
            logical_id: 10,
            target: GateOffTarget::Sampler { gatepitch_id: 0 },
        }),
    }];
    let mut block_events = vec![BlockEvent {
        frame_offset: 4,
        seq: 1,
        kind: BlockEventKind::GateOff(GateOffEvent {
            audition_generation: 0,
            track_idx: 3,
            logical_id: 40,
            target: GateOffTarget::Sampler { gatepitch_id: 0 },
        }),
    }];

    // Track 1 triggers: it chokes track 0 and nothing else.
    let mut active_keyboard_notes = active_keyboard_notes_fixture();
    let mut note_offs = Vec::new();
    collect_rack_choke_group_track_releases(
        &state,
        &mut voice_pools,
        &mut custom_engine_pools,
        &mut countdown_events,
        &mut block_events,
        &mut active_keyboard_notes,
        &[u64::MAX; MAX_TRACKS],
        1,
        1_000,
        &mut note_offs,
    );

    assert!(
        !voice_pools[0].voices[0].active,
        "the other member track in the choke group should be released"
    );
    assert!(
        custom_engine_pools[2].voices[0].active,
        "the triggering track's own voice must survive its own choke"
    );
    assert!(
        voice_pools[2].voices[0].active,
        "a member track with no choke group is never choked"
    );
    assert!(
        voice_pools[3].voices[0].active,
        "choke group 1 of another rack is a different group"
    );
    assert_eq!(note_offs, vec![RackSlotNoteOff::Sampler { logical_id: 10 }]);
    assert!(
        countdown_events.is_empty(),
        "the released voice's gate-off countdown should be cancelled"
    );
    assert_eq!(
        block_events.len(),
        1,
        "an unchoked track's gate-off block event should remain"
    );

    // Track 0 triggers back at the sample track 1 fired at: simultaneous pads
    // in one choke group keep each other's brand-new voice.
    let mut last_trigger = [u64::MAX; MAX_TRACKS];
    last_trigger[1] = 2_000;
    note_offs.clear();
    collect_rack_choke_group_track_releases(
        &state,
        &mut voice_pools,
        &mut custom_engine_pools,
        &mut countdown_events,
        &mut block_events,
        &mut active_keyboard_notes,
        &last_trigger,
        0,
        2_000,
        &mut note_offs,
    );
    assert!(
        custom_engine_pools[2].voices[0].active,
        "a track that fired at this very sample is not choked"
    );
    assert!(note_offs.is_empty());

    // One sample later the same hit does cut it.
    note_offs.clear();
    collect_rack_choke_group_track_releases(
        &state,
        &mut voice_pools,
        &mut custom_engine_pools,
        &mut countdown_events,
        &mut block_events,
        &mut active_keyboard_notes,
        &last_trigger,
        0,
        2_001,
        &mut note_offs,
    );
    assert!(!custom_engine_pools[2].voices[0].active);
    assert_eq!(
        custom_engine_pools[2].voices[0].release_started_sample,
        Some(2_001)
    );
    assert_eq!(note_offs, vec![RackSlotNoteOff::Custom { logical_id: 20 }]);
}

/// Drum rack v2 choke must forget the choked track's held-key entries: the
/// pad's voice lids are recycled by the next trigger, so a stale
/// `active_keyboard_notes` slot would make the eventual key release send a
/// note-off on a lid the sequencer has already re-triggered, cutting a live
/// hit mid-sample.
#[test]
fn rack_v2_choke_clears_held_keyboard_notes_on_choked_tracks() {
    let state = SequencerState::new(
        2,
        (0..2)
            .map(|_| crate::sequencer::default_empty_effect_chain())
            .collect(),
    );
    let key = crate::sequencer::rack_choke_key(3, 1);
    state.runtime.rack_choke_keys[0].store(key, Ordering::Release);
    state.runtime.rack_choke_keys[1].store(key, Ordering::Release);
    state.runtime.instrument_type_flags[0]
        .store(InstrumentType::Sampler.runtime_flag(), Ordering::Relaxed);
    state.runtime.instrument_type_flags[1]
        .store(InstrumentType::Sampler.runtime_flag(), Ordering::Relaxed);

    let mut voice_pools: Vec<VoicePool> = (0..2).map(|_| VoicePool::new()).collect();
    let mut custom_engine_pools: Vec<CustomEnginePool> = Vec::new();
    voice_pools[0].add_voice(10, 100);
    voice_pools[0].voices[0].active = true;

    // The user is holding a key on pad 0, which sounds voice lid 10.
    let mut active_keyboard_notes = active_keyboard_notes_fixture();
    store_active_keyboard_note(
        &mut active_keyboard_notes,
        0,
        3.0,
        None,
        Some(63),
        0.8,
        &[ActiveKeyboardVoice {
            logical_id: 10,
            gatepitch_id: 0,
            target: ActiveKeyboardVoiceTarget::Sampler { pool_id: 0 },
        }],
    );

    let mut countdown_events = Vec::new();
    let mut block_events = Vec::new();
    let mut note_offs = Vec::new();

    // Pad 1 hits and chokes pad 0.
    collect_rack_choke_group_track_releases(
        &state,
        &mut voice_pools,
        &mut custom_engine_pools,
        &mut countdown_events,
        &mut block_events,
        &mut active_keyboard_notes,
        &[u64::MAX; MAX_TRACKS],
        1,
        1_000,
        &mut note_offs,
    );

    assert!(
        !voice_pools[0].voices[0].active,
        "the choked pad's voice should be released"
    );
    assert_eq!(note_offs, vec![RackSlotNoteOff::Sampler { logical_id: 10 }]);
    assert!(
        active_keyboard_notes[0].iter().all(|slot| slot.is_none()),
        "the choked track's held-key entries must be cleared"
    );
    assert!(
        take_active_keyboard_note(&mut active_keyboard_notes, 0, 3.0, None).is_none(),
        "releasing the held key after a choke must not emit a note-off on a recycled lid"
    );
}

#[test]
fn effect_transport_phase_counts_from_the_play_edge() {
    use super::render::effect_transport_phase;
    use crate::effects::dj_mixer::TRANSPORT_STOPPED_PHASE;
    // Beats since play, not since the stream opened: the first playing block
    // is the downbeat and must read phase 0, distinct from the stopped value.
    assert_eq!(effect_transport_phase(true, 0.0), 0.0);
    assert_eq!(effect_transport_phase(true, 9.5), 1.5);
    assert_eq!(effect_transport_phase(false, 9.5), TRANSPORT_STOPPED_PHASE);
    assert_ne!(effect_transport_phase(true, 0.0), TRANSPORT_STOPPED_PHASE);
}

#[test]
fn dj_mixer_slots_carry_explicit_transport_phase_param() {
    let dj = EffectDescriptor::builtin_dj_mixer();
    let dj_slot = EffectSlotState::new(&dj, 42);
    assert_eq!(
        dj_slot.transport_phase_param_idx.load(Ordering::Relaxed),
        crate::effects::dj_mixer::DJ_MIXER_PARAM_TRANSPORT_BEAT_PHASE as u32
    );
    assert_eq!(
        EffectSlotSnapshot::capture(&dj_slot).transport_phase_param_idx,
        crate::effects::dj_mixer::DJ_MIXER_PARAM_TRANSPORT_BEAT_PHASE as u32
    );

    let slowdown = EffectDescriptor::builtin_insert("slowdown").unwrap();
    let slowdown_slot = EffectSlotState::new(&slowdown, 44);
    assert_eq!(
        slowdown_slot.transport_phase_param_idx.load(Ordering::Relaxed),
        crate::effects::slowdown::PARAM_TRANSPORT_BEAT_PHASE as u32
    );

    let str8 = EffectDescriptor::builtin_str8_delay();
    let str8_slot = EffectSlotState::new(&str8, 43);
    assert_eq!(
        str8_slot.transport_phase_param_idx.load(Ordering::Relaxed),
        crate::effects::NO_TRANSPORT_PHASE_PARAM
    );
}

#[test]
fn active_keyboard_note_stores_all_rack_slot_voices_for_one_key() {
    let mut notes = active_keyboard_notes_fixture();
    let voices = [
        ActiveKeyboardVoice {
            logical_id: 11,
            gatepitch_id: 21,
            target: ActiveKeyboardVoiceTarget::Sampler { pool_id: 64 },
        },
        ActiveKeyboardVoice {
            logical_id: 12,
            gatepitch_id: 0,
            target: ActiveKeyboardVoiceTarget::Custom {
                engine_id: 7,
                free_patch: false,
            },
        },
    ];

    store_active_keyboard_note(&mut notes, 0, 3.0, None, Some(63), 0.7, &voices);
    let note = take_active_keyboard_note(&mut notes, 0, 3.0, None).unwrap();

    assert_eq!(note.source_transpose, 3.0);
    assert_eq!(note.midi_note, Some(63));
    assert_eq!(note.velocity, 0.7);
    assert_eq!(note.voices(), &voices);
}

#[test]
fn active_keyboard_note_clear_by_lid_preserves_other_slot_voices() {
    let mut notes = active_keyboard_notes_fixture();
    let voices = [
        ActiveKeyboardVoice {
            logical_id: 11,
            gatepitch_id: 21,
            target: ActiveKeyboardVoiceTarget::Sampler { pool_id: 64 },
        },
        ActiveKeyboardVoice {
            logical_id: 12,
            gatepitch_id: 0,
            target: ActiveKeyboardVoiceTarget::Custom {
                engine_id: 7,
                free_patch: false,
            },
        },
        ActiveKeyboardVoice {
            logical_id: 13,
            gatepitch_id: 23,
            target: ActiveKeyboardVoiceTarget::Sampler { pool_id: 65 },
        },
    ];

    store_active_keyboard_note(&mut notes, 0, 3.0, None, Some(63), 0.7, &voices);
    clear_active_keyboard_note_by_lid(&mut notes, 12);
    let note = take_active_keyboard_note(&mut notes, 0, 3.0, None).unwrap();

    assert_eq!(note.voices(), &[voices[0], voices[2]]);
}

#[test]
fn output_config_prefers_supported_graph_rate_hint_over_virtual_device_default() {
    let ranges = [OutputFormatRange {
        channels: 2,
        min_sample_rate: 44_100,
        max_sample_rate: 48_000,
        supports_f32: true,
    }];

    assert_eq!(
        select_output_config_with_preferred_rate(Some(48_000), 44_100, 2, ranges),
        Some(OutputDeviceConfig {
            sample_rate: 48_000,
            channels: 2,
        })
    );
}

#[test]
fn output_config_ignores_unsupported_graph_rate_hint() {
    let ranges = [OutputFormatRange {
        channels: 2,
        min_sample_rate: 44_100,
        max_sample_rate: 48_000,
        supports_f32: true,
    }];

    assert_eq!(
        select_output_config_with_preferred_rate(Some(96_000), 44_100, 2, ranges),
        Some(OutputDeviceConfig {
            sample_rate: 44_100,
            channels: 2,
        })
    );
}

#[test]
fn output_config_without_graph_rate_hint_keeps_device_default() {
    let ranges = [OutputFormatRange {
        channels: 2,
        min_sample_rate: 44_100,
        max_sample_rate: 48_000,
        supports_f32: true,
    }];

    assert_eq!(
        select_output_config_with_preferred_rate(None, 44_100, 2, ranges),
        Some(OutputDeviceConfig {
            sample_rate: 44_100,
            channels: 2,
        })
    );
}

#[test]
fn output_config_prefers_system_default_sample_rate_over_44100() {
    let ranges = [
        OutputFormatRange {
            channels: 2,
            min_sample_rate: 48_000,
            max_sample_rate: 48_000,
            supports_f32: true,
        },
        OutputFormatRange {
            channels: 4,
            min_sample_rate: 44_100,
            max_sample_rate: 96_000,
            supports_f32: true,
        },
        OutputFormatRange {
            channels: 2,
            min_sample_rate: 44_100,
            max_sample_rate: 44_100,
            supports_f32: true,
        },
    ];

    assert_eq!(
        select_output_config(48_000, 2, ranges),
        Some(OutputDeviceConfig {
            sample_rate: 48_000,
            channels: 2,
        })
    );
}

#[test]
fn output_config_keeps_default_channels_at_selected_rate() {
    let ranges = [
        OutputFormatRange {
            channels: 6,
            min_sample_rate: 48_000,
            max_sample_rate: 96_000,
            supports_f32: true,
        },
        OutputFormatRange {
            channels: 2,
            min_sample_rate: 48_000,
            max_sample_rate: 96_000,
            supports_f32: true,
        },
        OutputFormatRange {
            channels: 1,
            min_sample_rate: 44_100,
            max_sample_rate: 44_100,
            supports_f32: true,
        },
    ];

    assert_eq!(select_output_channels(48_000, 6, ranges), Some(6));
}

#[test]
fn coreaudio_opens_multi_stream_devices_as_stereo() {
    // Aggregate BlackHole 2ch + speakers, an Apollo's summed MON/LINE/HP/virtual outputs.
    assert_eq!(coreaudio_client_channels(4), 2);
    assert_eq!(coreaudio_client_channels(14), 2);
    assert_eq!(coreaudio_client_channels(2), 2);
    assert_eq!(coreaudio_client_channels(1), 1);
}

#[test]
fn output_config_prefers_stereo_when_default_channels_do_not_support_selected_rate() {
    let ranges = [
        OutputFormatRange {
            channels: 6,
            min_sample_rate: 44_100,
            max_sample_rate: 44_100,
            supports_f32: true,
        },
        OutputFormatRange {
            channels: 1,
            min_sample_rate: 48_000,
            max_sample_rate: 48_000,
            supports_f32: true,
        },
        OutputFormatRange {
            channels: 2,
            min_sample_rate: 48_000,
            max_sample_rate: 96_000,
            supports_f32: true,
        },
    ];

    assert_eq!(select_output_channels(48_000, 6, ranges), Some(2));
}

#[test]
fn output_config_uses_default_sample_rate_without_44100() {
    let ranges = [
        OutputFormatRange {
            channels: 2,
            min_sample_rate: 48_000,
            max_sample_rate: 48_000,
            supports_f32: true,
        },
        OutputFormatRange {
            channels: 2,
            min_sample_rate: 88_200,
            max_sample_rate: 96_000,
            supports_f32: true,
        },
    ];

    assert_eq!(
        select_output_config(48_000, 2, ranges),
        Some(OutputDeviceConfig {
            sample_rate: 48_000,
            channels: 2,
        })
    );
}

#[test]
fn output_config_uses_default_sample_rate_when_44100_lacks_f32() {
    let ranges = [
        OutputFormatRange {
            channels: 2,
            min_sample_rate: 44_100,
            max_sample_rate: 44_100,
            supports_f32: false,
        },
        OutputFormatRange {
            channels: 2,
            min_sample_rate: 48_000,
            max_sample_rate: 48_000,
            supports_f32: true,
        },
    ];

    assert_eq!(
        select_output_config(48_000, 2, ranges),
        Some(OutputDeviceConfig {
            sample_rate: 48_000,
            channels: 2,
        })
    );
}

#[test]
fn output_config_falls_back_to_44100_when_default_rate_lacks_f32() {
    let ranges = [
        OutputFormatRange {
            channels: 2,
            min_sample_rate: 48_000,
            max_sample_rate: 48_000,
            supports_f32: false,
        },
        OutputFormatRange {
            channels: 2,
            min_sample_rate: FALLBACK_SAMPLE_RATE,
            max_sample_rate: FALLBACK_SAMPLE_RATE,
            supports_f32: true,
        },
    ];

    assert_eq!(
        select_output_config(48_000, 2, ranges),
        Some(OutputDeviceConfig {
            sample_rate: FALLBACK_SAMPLE_RATE,
            channels: 2,
        })
    );
}

#[test]
fn output_config_rejects_when_default_and_fallback_rates_lack_f32_support() {
    let ranges = [
        OutputFormatRange {
            channels: 2,
            min_sample_rate: 44_100,
            max_sample_rate: 44_100,
            supports_f32: false,
        },
        OutputFormatRange {
            channels: 2,
            min_sample_rate: 48_000,
            max_sample_rate: 48_000,
            supports_f32: false,
        },
    ];

    assert_eq!(select_output_config(48_000, 2, ranges), None);
}

fn test_block_trigger(seq: u64, track: usize) -> BlockEvent {
    test_block_trigger_with(seq, track, 0.0, 1.0)
}

pub(super) fn test_block_trigger_with(seq: u64, track: usize, transpose: f32, velocity: f32) -> BlockEvent {
    BlockEvent {
        frame_offset: 128,
        seq,
        kind: BlockEventKind::Scheduled(Arc::new(ScheduledEvent {
            audition_generation: 0,
            pattern_epoch: 1,
            sample_time: 128,
            kind: ScheduledEventKind::ResolvedTrigger {
                    voice_policy: crate::scheduled_event::ScheduledVoicePolicy::default(),
                rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
                rack_slot_params: Default::default(),
                track,
                step: 0,
                samples_per_step: 1024.0,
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
                instrument_fingerprint: 0,
            },
        }).into()),
    }
}

fn test_block_network_trigger(seq: u64, track: usize) -> BlockEvent {
    BlockEvent {
        frame_offset: 128,
        seq,
        kind: BlockEventKind::Scheduled(Arc::new(ScheduledEvent {
            audition_generation: 0,
            pattern_epoch: 1,
            sample_time: 128,
            kind: ScheduledEventKind::NetworkTrigger {
                    voice_policy: crate::scheduled_event::ScheduledVoicePolicy::default(),
                rack_macro_values: [None; crate::sequencer::RACK_MACRO_COUNT],
                rack_slot_params: Default::default(),
                track,
                source_neuron: 0,
                seed: None,
                samples_per_step: 1024.0,
                resolved: ResolvedStep {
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
                },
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
                instrument_fingerprint: 0,
            },
        }).into()),
    }
}

#[test]
fn mute_group_same_sample_uses_highest_track_as_winner() {
    let batch = vec![test_block_trigger(0, 0), test_block_trigger(1, 2)];

    let winner = mute_group_winner_for_block_events(0, 1, &batch, |track| match track {
        0 | 2 => 1,
        _ => 0,
    });

    assert_eq!(winner, 2);
}

#[test]
fn delayed_event_track_remap_keeps_shared_payload_without_heap_work() {
    let BlockEventKind::Scheduled(mut event) = test_block_network_trigger(0, 3).kind else {
        unreachable!();
    };
    // Keep a scheduler owner just as the production handoff does.
    let owner = Arc::clone(&event.event);
    event.seed = Some((3, 7));
    let (_, counts) = crate::test_alloc::measure(|| {
        assert!(super::remap_scheduled_event_after_track_delete(&mut event, 1));
        assert_eq!(super::scheduled_trigger_track(&event), Some(2));
        assert_eq!(event.seed, Some((2, 7)));
        assert!(Arc::ptr_eq(&owner, &event.event));
        // Removing the seed only preserves the target note without its key
        // lock source; deleting the target itself cancels the delayed note.
        event.seed = Some((1, 7));
        assert!(super::remap_scheduled_event_after_track_delete(&mut event, 1));
        assert_eq!(event.seed, None);
        assert!(!super::remap_scheduled_event_after_track_delete(&mut event, 1));
        drop(event);
    });
    assert_eq!(counts, crate::test_alloc::Counts::default());
}

#[test]
fn mute_group_same_sample_considers_neural_and_step_triggers_together() {
    let batch = vec![test_block_network_trigger(0, 0), test_block_trigger(1, 2)];

    let winner = mute_group_winner_for_block_events(0, 1, &batch, |track| match track {
        0 | 2 => 1,
        _ => 0,
    });

    assert_eq!(winner, 2);
}

#[test]
fn mute_group_winner_ignores_off_and_other_groups() {
    let batch = vec![
        test_block_trigger(0, 0),
        test_block_trigger(1, 1),
        test_block_trigger(2, 2),
    ];

    let winner = mute_group_winner_for_block_events(0, 1, &batch, |track| match track {
        0 => 1,
        1 => 0,
        2 => 2,
        _ => 0,
    });

    assert_eq!(winner, 0);
}

#[test]
fn instrument_sound_fingerprint_changes_for_tensor_default_and_plock_values() {
    let state = SequencerState::new(1, Vec::new());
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
    state.pattern.instrument_slots[0].apply_descriptor(&desc, 42);

    let default_fingerprint = instrument_sound_fingerprint(&state, 0, 5, None);
    state.pattern.instrument_slots[0]
        .tensor_params
        .set_default_cell(0, 0, 0.75)
        .expect("default tensor edit");
    let edited_default_fingerprint = instrument_sound_fingerprint(&state, 0, 5, None);
    state.pattern.instrument_slots[0]
        .tensor_params
        .set_plock_cell(3, 0, 1, 0.95)
        .expect("tensor p-lock edit");
    let plocked_fingerprint = instrument_sound_fingerprint(&state, 0, 5, Some(3));

    assert_ne!(default_fingerprint, edited_default_fingerprint);
    assert_ne!(edited_default_fingerprint, plocked_fingerprint);
}

#[test]
fn sampler_warp_ratio_speeds_source_when_project_bpm_is_higher() {
    let state = SequencerState::new(1, Vec::new());
    state.transport.bpm.store(160, Ordering::Relaxed);
    state.runtime.sampler_analysis_status[0].store(2, Ordering::Relaxed);
    let table = OnsetTableShared {
        onsets_frames: vec![0, 22_050],
        onset_rank: Vec::new(),
        sample_len_frames: 44_100,
        sample_rate: 44_100,
        bpm: 120.0,
        downbeat_frame: Some(0),
        manual_edits: None,
    };
    let (lo, hi) = pack_ptr(&table as *const OnsetTableShared);
    state.runtime.sampler_onset_ptr_lo[0].store(lo.to_bits(), Ordering::Relaxed);
    state.runtime.sampler_onset_ptr_hi[0].store(hi.to_bits(), Ordering::Relaxed);

    let (_, _, ratio, sample_bpm, project_bpm, _, _) =
        sampler_warp_runtime(&state, 0, 1.0, 0.0, 120.0);

    assert!((ratio - (160.0 / 120.0)).abs() < 0.0001);
    assert!((sample_bpm - 120.0).abs() < 0.0001);
    assert!((project_bpm - 160.0).abs() < 0.0001);
}

#[test]
fn transient_slice_resolution_selects_bounds_and_preserves_explicit_range_locks() {
    let state = SequencerState::new(1, Vec::new());
    state.runtime.sampler_analysis_status[0].store(2, Ordering::Relaxed);
    let table = OnsetTableShared {
        onsets_frames: vec![0, 4_000, 8_000],
        onset_rank: Vec::new(),
        sample_len_frames: 12_000,
        sample_rate: 8_000,
        bpm: 120.0,
        downbeat_frame: Some(0),
        manual_edits: None,
    };
    let (lo, hi) = pack_ptr(&table as *const OnsetTableShared);
    state.runtime.sampler_onset_ptr_lo[0].store(lo.to_bits(), Ordering::Relaxed);
    state.runtime.sampler_onset_ptr_hi[0].store(hi.to_bits(), Ordering::Relaxed);

    let mut params = ScheduledSamplerParams {
        slice_mode: 1.0,
        slice_sensitivity: 1.0,
        slice_base: -1.0,
        end_point: 0.9,
        end_point_locked: true,
        ..ScheduledSamplerParams::default()
    };
    let mut transpose = 0.0;
    assert_eq!(
        resolve_slice(&state, 0, &mut params, &mut transpose),
        SliceTriggerVerdict::Fire
    );
    assert!((params.start_point - 4_000.0 / 12_000.0).abs() < 1.0e-6);
    assert_eq!(params.end_point, 0.9, "explicit end p-lock must win");
    assert_eq!(transpose, 0.0, "slice playback must not repitch");

    let mut out_of_range = ScheduledSamplerParams {
        slice_mode: 1.0,
        slice_sensitivity: 1.0,
        ..ScheduledSamplerParams::default()
    };
    let mut transpose = 3.0;
    assert_eq!(
        resolve_slice(&state, 0, &mut out_of_range, &mut transpose),
        SliceTriggerVerdict::Ignore
    );
}

#[test]
fn sampler_warp_repitch_mode_needs_no_analysis() {
    let state = SequencerState::new(1, Vec::new());
    state.transport.bpm.store(120, Ordering::Relaxed);
    // No analysis status, no onset table: re-pitch must still engage.
    let (enabled, mode, ratio, _, _, ptr_lo, ptr_hi) = sampler_warp_runtime(
        &state,
        0,
        1.0,
        crate::instruments::sampler::WARP_MODE_REPITCH as f32,
        174.0,
    );
    assert!(enabled > 0.5);
    assert_eq!(
        mode.round() as i32,
        crate::instruments::sampler::WARP_MODE_REPITCH
    );
    // 174 BPM sample in a 120 BPM project: the read head must consume
    // source slower, at 120/174 ≈ 0.69 source frames per host frame.
    assert!((ratio - (120.0 / 174.0)).abs() < 0.0001);
    assert_eq!((ptr_lo, ptr_hi), (0.0, 0.0));

    // Beats mode without analysis: enabled on the pure beat grid, with a
    // null onset table (Preserve=Transients degrades to the plain grid).
    let (enabled, _, ratio, _, _, ptr_lo, ptr_hi) =
        sampler_warp_runtime(&state, 0, 1.0, 0.0, 174.0);
    assert!(enabled > 0.5);
    assert!((ratio - (120.0 / 174.0)).abs() < 0.0001);
    assert_eq!((ptr_lo, ptr_hi), (0.0, 0.0));
}

#[test]
fn custom_voice_priority_preserves_higher_ranked_notes_and_source_identity() {
    use crate::sequencer::{LiveNoteOrigin, LiveNoteSource, VoicePriority};
    let live = |port: usize, note: u8, generation: u64| Some(LiveNoteOrigin {
        source: LiveNoteSource::Midi { port, channel: 0, note }, generation,
    });
    let (a, b) = (live(0, 60, 1), live(1, 60, 2));
    let mut pool = CustomEnginePool::new();
    for lid in 1..=6 { pool.add_voice(lid); }
    let first = pool.allocate_voice_with_priority(0, 0, 60.0, true, 2, VoicePriority::High, a).unwrap();
    let second = pool.allocate_voice_with_priority(0, 0, 60.0, true, 2, VoicePriority::High, b).unwrap();
    assert_ne!(first.logical_id, second.logical_id);
    assert!(pool.allocate_voice_with_priority(0, 0, 55.0, true, 2, VoicePriority::High, live(0, 55, 3)).is_none());
    let higher = pool.allocate_voice_with_priority(0, 0, 67.0, true, 2, VoicePriority::High, live(0, 67, 4)).unwrap();
    assert!(higher.stole_active_voice);
    assert_eq!(pool.voices[..pool.num_voices].iter().filter(|v| v.active).count(), 2);
    let lower = pool.allocate_voice_with_priority(0, 0, 50.0, true, 2, VoicePriority::Low, live(0, 50, 5)).unwrap();
    assert_eq!(lower.logical_id, higher.logical_id);
    assert!(pool.allocate_voice_with_priority(0, 0, 70.0, true, 2, VoicePriority::Low, live(0, 70, 6)).is_none());
    pool.release_voice_by_logical_id(lower.logical_id, 100);
    assert!(pool.allocate_voice_with_priority(0, 0, 70.0, true, 2, VoicePriority::Low, live(0, 70, 7)).is_some());
}

#[test]
fn custom_voice_priority_never_rejects_sequenced_notes() {
    use crate::sequencer::VoicePriority;
    // A gate-off track never releases its voice, so a rejected step would stay
    // silent for the rest of playback. Sequenced notes always steal (Last).
    for (polyphonic, max) in [(false, 1), (true, 1), (true, 2)] {
        let mut pool = CustomEnginePool::new();
        for lid in 1..=4 { pool.add_voice(lid); }
        for note in [60.0, 55.0, 72.0, 48.0] {
            for priority in [VoicePriority::High, VoicePriority::Low] {
                let allocation = pool
                    .allocate_voice_with_priority(0, 0, note, polyphonic, max, priority, None)
                    .expect("sequenced note allocates regardless of priority");
                assert!(allocation.logical_id > 0);
            }
        }
    }
}

#[test]
fn shared_engine_tracks_never_allocate_past_compiled_dgen_voices() {
    // Three tracks share one engine at poly 6 (18 wanted > 16 compiled). The
    // generated code clamps any voice index >= its compiled count onto the
    // last voice, so allocating past it made two live voices fight over one
    // scratch slice. Stealing must stay inside the compiled pool instead.
    let mut pool = CustomEnginePool::new();
    for lid in 1..=crate::lisp_host::DGEN_INSTRUMENT_VOICES as u64 {
        pool.add_voice(lid);
    }
    for note in 0..24 {
        for route in 0..3 {
            let allocation = pool
                .allocate_voice(route, route, 48.0 + note as f32, true, 6);
            assert!(allocation.voice_idx < crate::lisp_host::DGEN_INSTRUMENT_VOICES);
        }
    }
}

#[test]
fn custom_engine_pool_reuses_inactive_same_track_voices_before_expanding() {
    let mut pool = CustomEnginePool::new();
    for lid in 1..=4 {
        pool.add_voice(lid);
    }

    let a = pool.allocate_voice(0, 0, 0.0, true, 6);
    let b = pool.allocate_voice(0, 0, 4.0, true, 6);
    assert_eq!(a.logical_id, 1);
    assert_eq!(b.logical_id, 2);
    assert!(!a.stole_active_voice);
    assert!(!b.stole_active_voice);

    pool.release_voice_by_logical_id(a.logical_id, 0);
    pool.release_voice_by_logical_id(b.logical_id, 0);
    pool.shrink_released_voices(0, 1_000, 1_000, 1);

    let c = pool.allocate_voice(0, 0, 7.0, true, 6);
    let d = pool.allocate_voice(0, 0, 11.0, true, 6);
    assert_eq!(c.logical_id, 1);
    assert_eq!(d.logical_id, 2);
    assert!(!c.stole_active_voice);
    assert!(!d.stole_active_voice);
}

#[test]
fn custom_engine_pool_uses_unassigned_voice_for_new_same_track_overlap() {
    let mut pool = CustomEnginePool::new();
    for lid in 1..=4 {
        pool.add_voice(lid);
    }

    let a = pool.allocate_voice(0, 0, 0.0, true, 6);
    let b = pool.allocate_voice(0, 0, 4.0, true, 6);

    assert_eq!(a.logical_id, 1);
    assert_eq!(b.logical_id, 2);
    assert!(!a.stole_active_voice);
    assert!(!b.stole_active_voice);
}

#[test]
fn custom_engine_pool_enforces_track_polyphony_cap_as_segment() {
    let mut pool = CustomEnginePool::new();
    for lid in 1..=6 {
        pool.add_voice(lid);
    }

    let a0 = pool.allocate_voice(0, 0, 0.0, true, 2);
    let a1 = pool.allocate_voice(0, 0, 4.0, true, 2);
    let b0 = pool.allocate_voice(1, 1, 0.0, true, 2);
    let b1 = pool.allocate_voice(1, 1, 4.0, true, 2);

    assert_eq!(a0.logical_id, 1);
    assert_eq!(a1.logical_id, 2);
    assert_eq!(b0.logical_id, 3);
    assert_eq!(b1.logical_id, 4);

    let capped = pool.allocate_voice(0, 0, 7.0, true, 2);
    assert!(capped.stole_active_voice);
    assert_eq!(capped.previous_track, Some(0));
    assert!(matches!(capped.logical_id, 1 | 2));

    let track_one_count = pool.voices[..pool.num_voices]
        .iter()
        .filter(|voice| voice.assigned_track == Some(1))
        .count();
    assert_eq!(track_one_count, 2);
}

#[test]
fn custom_engine_pool_tracks_polyphony_per_rack_route_consumer() {
    let mut pool = CustomEnginePool::new();
    for lid in 1..=6 {
        pool.add_voice(lid);
    }
    let first_route = crate::sequencer::rack_slot_pool_index(0, 0).expect("first rack route");
    let second_route = crate::sequencer::rack_slot_pool_index(0, 1).expect("second rack route");

    let a0 = pool.allocate_voice(0, first_route, 0.0, true, 2);
    let a1 = pool.allocate_voice(0, first_route, 4.0, true, 2);
    let b0 = pool.allocate_voice(0, second_route, 7.0, true, 2);
    let b1 = pool.allocate_voice(0, second_route, 11.0, true, 2);

    assert_eq!([a0.logical_id, a1.logical_id], [1, 2]);
    assert_eq!([b0.logical_id, b1.logical_id], [3, 4]);
    assert_eq!(
        pool.voices[..pool.num_voices]
            .iter()
            .filter(|voice| voice.assigned_route == Some(first_route))
            .count(),
        2
    );
    assert_eq!(
        pool.voices[..pool.num_voices]
            .iter()
            .filter(|voice| voice.assigned_route == Some(second_route))
            .count(),
        2
    );
}

#[test]
fn mono_rack_slot_overlapping_note_continues_as_legato_per_slot() {
    use crate::sequencer::MonoTrigger;
    let mut pool = CustomEnginePool::new();
    for lid in 1..=4 {
        pool.add_voice(lid);
    }
    let mono_route = crate::sequencer::rack_slot_pool_index(0, 0).expect("mono rack route");
    let poly_route = crate::sequencer::rack_slot_pool_index(0, 1).expect("poly rack route");

    // Mono slot (max_polyphony 1): the second overlapping note reuses the
    // still-gated route voice, which is exactly the legato condition.
    let first = pool.allocate_voice(0, mono_route, 0.0, false, 1);
    assert!(!first.continues_mono_note(mono_route, false, 1, MonoTrigger::Legato));
    let second = pool.allocate_voice(0, mono_route, 4.0, false, 1);
    assert_eq!(second.logical_id, first.logical_id);
    assert!(second.continues_mono_note(mono_route, false, 1, MonoTrigger::Legato));
    assert!(!second.continues_mono_note(mono_route, false, 1, MonoTrigger::Retrig));

    // A sibling slot with polyphony never legatos, even with the flag on.
    let p0 = pool.allocate_voice(0, poly_route, 7.0, true, 2);
    let p1 = pool.allocate_voice(0, poly_route, 11.0, true, 2);
    assert_ne!(p0.logical_id, p1.logical_id);
    assert!(!p1.continues_mono_note(poly_route, true, 2, MonoTrigger::Legato));

    // After the mono voice has been gated off, the next note is a full retrigger.
    let idx = second.voice_idx;
    pool.voices[idx].active = false;
    pool.voices[idx].release_started_sample = Some(0);
    let third = pool.allocate_voice(0, mono_route, 2.0, false, 1);
    assert_eq!(third.logical_id, first.logical_id);
    assert!(!third.continues_mono_note(mono_route, false, 1, MonoTrigger::Legato));
}

#[test]
fn rack_live_keys_play_mono_only_when_every_slot_is_a_mono_custom_instrument() {
    let mono_custom = || {
        let mut slot = rack_routing_test_slot();
        slot.instrument_type = InstrumentType::Custom;
        slot.max_polyphony = 1;
        slot
    };
    let macros = default_rack_macros();

    assert!(!rack_live_keys_play_mono(&RackTrackSnapshot::new(vec![], macros.clone())));
    assert!(rack_live_keys_play_mono(&RackTrackSnapshot::new(
        vec![mono_custom(), mono_custom()],
        macros.clone()
    )));

    let mut poly = mono_custom();
    poly.max_polyphony = 4;
    assert!(!rack_live_keys_play_mono(&RackTrackSnapshot::new(
        vec![mono_custom(), poly],
        macros.clone()
    )));

    let mut free_patch = mono_custom();
    free_patch.instrument_run_mode = CustomInstrumentRunMode::FreePatch;
    assert!(!rack_live_keys_play_mono(&RackTrackSnapshot::new(
        vec![mono_custom(), free_patch],
        macros.clone()
    )));

    // A sampler layer owns one voice per key, which the held stack would strand.
    assert!(!rack_live_keys_play_mono(&RackTrackSnapshot::new(
        vec![mono_custom(), rack_routing_test_slot()],
        macros
    )));
}

#[test]
fn unknown_previous_consumer_closes_stale_rack_route_before_opening_track_route() {
    let state = SequencerState::new(2, Vec::new());
    let engine_id = 4;
    let voice_idx = 3;
    let rack_route = crate::sequencer::rack_slot_pool_index(0, 0).expect("rack route identity");
    state.runtime.engine_route_lids[engine_id][voice_idx][1].store(201, Ordering::Relaxed);
    state.runtime.engine_route_lids_r[engine_id][voice_idx][1].store(202, Ordering::Relaxed);
    state.runtime.rack_engine_route_engine_ids[rack_route]
        .store(engine_id as u32, Ordering::Relaxed);
    state.runtime.rack_engine_route_lids[rack_route][voice_idx].store(101, Ordering::Relaxed);
    state.runtime.rack_engine_route_lids_r[rack_route][voice_idx].store(102, Ordering::Relaxed);

    let mut updates = Vec::new();
    for_each_custom_voice_route_update(
        &state,
        engine_id,
        voice_idx,
        None,
        1,
        |logical_id, value| updates.push((logical_id, value)),
    );

    assert!(updates.contains(&(101, 0.0)));
    assert!(updates.contains(&(102, 0.0)));
    assert!(updates.contains(&(201, 1.0)));
    assert!(updates.contains(&(202, 1.0)));
    assert!(!updates.contains(&(101, 1.0)));
    assert!(!updates.contains(&(102, 1.0)));
}

#[test]
fn custom_engine_pool_reuses_releasing_same_note_before_expanding() {
    let mut pool = CustomEnginePool::new();
    for lid in 1..=6 {
        pool.add_voice(lid);
    }

    let low = pool.allocate_voice(0, 0, 0.0, true, 6);
    let low_lid = low.logical_id;
    pool.release_voice_by_logical_id(low_lid, 1_000);

    let retriggered = pool.allocate_voice(0, 0, 0.0, true, 6);

    assert_eq!(low_lid, 1);
    assert_eq!(retriggered.logical_id, low_lid);
    assert!(!retriggered.stole_active_voice);
    assert_eq!(pool.voices[0].release_started_sample, None);
}

#[test]
fn custom_engine_pool_uses_unassigned_voice_for_different_note_before_cap() {
    let mut pool = CustomEnginePool::new();
    for lid in 1..=6 {
        pool.add_voice(lid);
    }

    let low = pool.allocate_voice(0, 0, -24.0, true, 6);
    let low_lid = low.logical_id;
    pool.release_voice_by_logical_id(low_lid, 1_000);

    let mid = pool.allocate_voice(0, 0, 0.0, true, 6);
    let high = pool.allocate_voice(0, 0, 7.0, true, 6);

    assert_eq!(low_lid, 1);
    assert_eq!(mid.logical_id, 2);
    assert_eq!(high.logical_id, 3);
    assert!(!mid.stole_active_voice);
    assert!(!high.stole_active_voice);
    assert_eq!(pool.voices[0].release_started_sample, Some(1_000));
}

#[test]
fn custom_engine_pool_shrinks_only_after_release_tail_expires() {
    let mut pool = CustomEnginePool::new();
    for lid in 1..=4 {
        pool.add_voice(lid);
    }

    let low = pool.allocate_voice(0, 0, 0.0, true, 6);
    let high = pool.allocate_voice(0, 0, 7.0, true, 6);
    let low_lid = low.logical_id;
    let high_lid = high.logical_id;
    pool.enabled_voice_count = 2;

    pool.release_voice_by_logical_id(high_lid, 1_000);
    pool.shrink_released_voices(0, 1_999, 1_000, 1);
    assert_eq!(pool.enabled_voice_count, 2);

    pool.shrink_released_voices(0, 2_000, 1_000, 1);
    assert_eq!(pool.enabled_voice_count, 1);
    assert!(pool.voices[0].active);
    assert_eq!(pool.voices[0].logical_id, low_lid);
}

#[test]
fn idle_voices_below_a_releasing_high_voice_stop_running() {
    // The enabled count is a high-water mark: one voice releasing in slot 2
    // keeps the count at 3, but idle slots 0 and 1 must not run with it.
    let engine_id = 0;
    let mut pool = CustomEnginePool::new();
    for lid in 1..=4 {
        pool.add_voice(lid);
    }
    for note in 0..3 {
        let allocation = pool.allocate_voice(0, 0, note as f32, true, 6);
        pool.note_voice_allocated(engine_id, allocation.voice_idx);
    }
    let lids: Vec<u64> = pool.voices[..3].iter().map(|voice| voice.logical_id).collect();
    pool.release_free_patch_voice_by_logical_id(lids[0]);
    pool.release_free_patch_voice_by_logical_id(lids[1]);
    pool.release_voice_by_logical_id(lids[2], 1_000);

    pool.shrink_released_voices(engine_id, 1_500, 1_000, 0);
    assert_eq!(crate::lisp_host::get_dgen_engine_enabled_voices(engine_id), 3);
    assert!(!crate::lisp_host::dgen_engine_voice_runs(engine_id, 0));
    assert!(!crate::lisp_host::dgen_engine_voice_runs(engine_id, 1));
    assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, 2));

    // Reallocating an idle slot lets it run again before the next shrink.
    let allocation = pool.allocate_voice(0, 0, 9.0, true, 6);
    pool.note_voice_allocated(engine_id, allocation.voice_idx);
    assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, allocation.voice_idx));

    // The release tail still runs its full length before the slot stops.
    pool.shrink_released_voices(engine_id, 1_999, 1_000, 0);
    assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, 2));
    crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
}

#[test]
fn amp_output_retires_a_released_voice_before_the_release_tail() {
    // eseq-jx37: an instrument with an `@amp` output stops running a voice
    // as soon as a block rendered after its release reports the amp off.
    let engine_id = 1;
    let voice_slot = |voice: usize| engine_id * crate::audio::MAX_VOICES + voice;
    for voice in 0..crate::audio::MAX_VOICES {
        crate::lisp_host::set_dgen_instrument_output_count(voice_slot(voice), 3);
        crate::lisp_host::set_dgen_instrument_amp_channel(voice_slot(voice), Some(2));
    }
    let mut pool = CustomEnginePool::new();
    for lid in 1..=4 {
        pool.add_voice(lid);
    }
    let allocation = pool.allocate_voice(0, 0, 0.0, true, 6);
    pool.note_voice_allocated(engine_id, allocation.voice_idx);
    let voice = allocation.voice_idx;

    // A finished previous note left the voice reading "off"; the new note's
    // release must not be retired on that stale reading.
    crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, 0.0);
    pool.release_voice_by_logical_id(allocation.logical_id, 1_000);
    pool.shrink_released_voices(engine_id, 1_000, 1_000_000, 0);
    assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, voice));

    // Still sounding after the release: keep running.
    crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, 1.0);
    pool.shrink_released_voices(engine_id, 2_000, 1_000_000, 0);
    assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, voice));

    // The envelope finished: retire long before the tail would have.
    crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, 0.0);
    pool.shrink_released_voices(engine_id, 3_000, 1_000_000, 0);
    assert_eq!(pool.voices[voice].release_started_sample, None);
    assert!(!crate::lisp_host::dgen_engine_voice_runs(engine_id, voice));

    for voice in 0..crate::audio::MAX_VOICES {
        crate::lisp_host::set_dgen_instrument_amp_channel(voice_slot(voice), None);
    }
    crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
}

#[test]
fn engine_without_amp_output_holds_the_full_release_tail() {
    let engine_id = 2;
    let mut pool = CustomEnginePool::new();
    for lid in 1..=4 {
        pool.add_voice(lid);
    }
    let allocation = pool.allocate_voice(0, 0, 0.0, true, 6);
    pool.note_voice_allocated(engine_id, allocation.voice_idx);
    pool.release_voice_by_logical_id(allocation.logical_id, 1_000);

    pool.shrink_released_voices(engine_id, 1_999, 1_000, 0);
    assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, allocation.voice_idx));
    pool.shrink_released_voices(engine_id, 2_000, 1_000, 0);
    assert!(!crate::lisp_host::dgen_engine_voice_runs(engine_id, allocation.voice_idx));
    crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
}

/// Give every voice of `engine_id` a three-output instrument whose channel
/// 2 is its `@amp` output (or none).
fn declare_engine_amp_output(engine_id: usize, amp: bool) {
    for voice in 0..crate::audio::MAX_VOICES {
        let slot_id = engine_id * crate::audio::MAX_VOICES + voice;
        crate::lisp_host::set_dgen_instrument_output_count(slot_id, 3);
        crate::lisp_host::set_dgen_instrument_amp_channel(slot_id, amp.then_some(2));
    }
}

/// One ungated (one-shot) voice on route 0, allocated and running.
fn one_shot_test_pool(engine_id: usize) -> (CustomEnginePool, usize, u64) {
    let mut pool = CustomEnginePool::new();
    for lid in 1..=4 {
        pool.add_voice(lid);
    }
    let allocation = pool.allocate_voice(0, 0, 0.0, true, 6);
    pool.note_voice_allocated(engine_id, allocation.voice_idx);
    pool.mark_one_shot(allocation.voice_idx);
    (pool, allocation.voice_idx, allocation.logical_id)
}

#[test]
fn amp_output_retires_a_one_shot_voice_once_it_sounded_and_fell_silent() {
    // eseq-oxij: an ungated track sends no note-off, so only `@amp` can end
    // its voice. A stale "off" from before the trigger and the trigger block's
    // own pre-attack "off" must not; on then off must.
    let engine_id = 3;
    declare_engine_amp_output(engine_id, true);
    let (mut pool, voice, _) = one_shot_test_pool(engine_id);

    crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, 0.0);
    pool.shrink_released_voices(engine_id, 1_000, 1_000_000, 0);
    assert!(pool.voices[voice].active, "stale reading from the previous note");

    crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, 0.0);
    pool.shrink_released_voices(engine_id, 2_000, 1_000_000, 0);
    assert!(pool.voices[voice].active, "not heard yet: attack from zero or a delay stage");
    assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, voice));

    crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, 1.0);
    pool.shrink_released_voices(engine_id, 3_000, 1_000_000, 0);
    assert!(pool.voices[voice].active);

    crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, 0.0);
    pool.shrink_released_voices(engine_id, 4_000, 1_000_000, 0);
    assert!(!pool.voices[voice].active);
    assert_eq!(pool.voices[voice].release_started_sample, None);
    assert!(!crate::lisp_host::dgen_engine_voice_runs(engine_id, voice));

    // The retired voice is idle, not an active voice to steal.
    let next = pool.allocate_voice(0, 0, 7.0, true, 6);
    assert_eq!(next.voice_idx, voice);
    assert!(!next.stole_active_voice);

    declare_engine_amp_output(engine_id, false);
    crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
}

#[test]
fn amp_output_keeps_a_one_shot_voice_that_is_still_sounding() {
    let engine_id = 4;
    declare_engine_amp_output(engine_id, true);
    let (mut pool, voice, _) = one_shot_test_pool(engine_id);

    pool.shrink_released_voices(engine_id, 1_000, 1_000_000, 0);
    for block in 2..10u64 {
        crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, 1.0);
        pool.shrink_released_voices(engine_id, block * 1_000, 1_000_000, 0);
        assert!(pool.voices[voice].active);
        assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, voice));
    }

    declare_engine_amp_output(engine_id, false);
    crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
}

#[test]
fn one_shot_retrigger_is_not_retired_by_the_previous_notes_amp_reading() {
    let engine_id = 5;
    declare_engine_amp_output(engine_id, true);
    let (mut pool, voice, _) = one_shot_test_pool(engine_id);
    pool.shrink_released_voices(engine_id, 1_000, 1_000_000, 0);
    crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, 1.0);
    pool.shrink_released_voices(engine_id, 2_000, 1_000_000, 0);

    // The first note's last block ended silent; the same voice retriggers
    // before the shrink that would have read that.
    crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, 0.0);
    let retrigger = pool.allocate_voice(0, 0, 0.0, true, 6);
    assert_eq!(retrigger.voice_idx, voice);
    pool.mark_one_shot(voice);
    pool.shrink_released_voices(engine_id, 3_000, 1_000_000, 0);
    assert!(pool.voices[voice].active);

    // Its own trigger block ending pre-attack is not "finished" either.
    crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, 0.0);
    pool.shrink_released_voices(engine_id, 4_000, 1_000_000, 0);
    assert!(pool.voices[voice].active);
    assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, voice));

    declare_engine_amp_output(engine_id, false);
    crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
}

#[test]
fn amp_output_never_retires_a_held_gated_voice() {
    // A gated note is held until its note-off: a silent sustain or slow
    // attack reading "off" must not cut it.
    let engine_id = 6;
    declare_engine_amp_output(engine_id, true);
    let mut pool = CustomEnginePool::new();
    for lid in 1..=4 {
        pool.add_voice(lid);
    }
    let allocation = pool.allocate_voice(0, 0, 0.0, true, 6);
    pool.note_voice_allocated(engine_id, allocation.voice_idx);
    let voice = allocation.voice_idx;
    for (block, amp) in [(1u64, 0.0), (2, 1.0), (3, 0.0), (4, 0.0)] {
        crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, amp);
        pool.shrink_released_voices(engine_id, block * 1_000, 1_000_000, 0);
        assert!(pool.voices[voice].active);
        assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, voice));
    }

    declare_engine_amp_output(engine_id, false);
    crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
}

#[test]
fn amp_output_never_retires_a_free_patch_voice() {
    let engine_id = 7;
    declare_engine_amp_output(engine_id, true);
    let mut pool = CustomEnginePool::new();
    pool.add_voice(1);
    let allocation = pool.allocate_free_patch_voice(0, 0, 0.0).expect("free patch voice");
    pool.note_voice_allocated(engine_id, allocation.voice_idx);
    for (block, amp) in [(1u64, 0.0), (2, 1.0), (3, 0.0), (4, 0.0)] {
        crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, 0, amp);
        pool.shrink_released_voices(engine_id, block * 1_000, 1_000_000, 1);
        assert!(pool.voices[0].active);
        assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, 0));
    }

    declare_engine_amp_output(engine_id, false);
    crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
}

#[test]
fn engine_without_amp_output_holds_a_one_shot_voice() {
    let engine_id = 8;
    let (mut pool, voice, _) = one_shot_test_pool(engine_id);
    for block in 1..5u64 {
        crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, (block % 2) as f32);
        pool.shrink_released_voices(engine_id, block * 1_000, 1_000_000, 0);
        assert!(pool.voices[voice].active);
        assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, voice));
    }
    crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
}

#[test]
fn retrig_repeat_reopens_a_retired_one_shot_voice() {
    // A retrig repeat re-excites the hit's voice in place; if `@amp` retired
    // it between repeats it must run again and be re-armed, not left idle.
    let engine_id = 9;
    declare_engine_amp_output(engine_id, true);
    let (mut pool, voice, logical_id) = one_shot_test_pool(engine_id);
    pool.shrink_released_voices(engine_id, 1_000, 1_000_000, 0);
    crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, 1.0);
    pool.shrink_released_voices(engine_id, 2_000, 1_000_000, 0);
    crate::lisp_host::record_dgen_voice_amp_for_test(engine_id, voice, 0.0);
    pool.shrink_released_voices(engine_id, 3_000, 1_000_000, 0);
    assert!(!crate::lisp_host::dgen_engine_voice_runs(engine_id, voice));

    pool.retrigger_voice_in_place(engine_id, logical_id, true);
    assert!(pool.voices[voice].active);
    assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, voice));
    pool.shrink_released_voices(engine_id, 4_000, 1_000_000, 0);
    assert!(pool.voices[voice].active, "the stale off must not retire the repeat");
    assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, voice));

    declare_engine_amp_output(engine_id, false);
    crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
}

#[test]
fn voice_mask_never_silences_a_host_raised_voice_the_pool_has_not_synced() {
    // The host raises an idle engine's count (FreePatch idle voice) before
    // the audio thread's pool has seen it; the shrink must not mask it off.
    let engine_id = 0;
    let mut pool = CustomEnginePool::new();
    for lid in 1..=4 {
        pool.add_voice(lid);
    }
    pool.enabled_voice_count = 0;
    crate::lisp_host::set_dgen_engine_enabled_voices(engine_id, 1);

    pool.shrink_released_voices(engine_id, 0, 1_000, 0);

    assert!(crate::lisp_host::dgen_engine_voice_runs(engine_id, 0));
    crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
}

#[test]
fn idle_instrument_engine_disables_all_voices() {
    let engine_id = 0;
    let mut pool = CustomEnginePool::new();
    for lid in 1..=4 {
        pool.add_voice(lid);
    }
    pool.enabled_voice_count = 1;
    crate::lisp_host::set_dgen_engine_enabled_voices(engine_id, 1);

    pool.shrink_released_voices(engine_id, 0, 1_000, 0);

    assert_eq!(pool.enabled_voice_count, 0);
    assert_eq!(
        crate::lisp_host::get_dgen_engine_enabled_voices(engine_id),
        0
    );
    crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
}

#[test]
fn reenabled_free_patch_engine_regrows_idle_voice() {
    // eseq-bw9v: parking a FreePatch rack slot drops its engine to zero
    // voices; re-enabling it must restore the idle voice on the next block
    // rather than waiting for a note to allocate one.
    let engine_id = 0;
    let mut pool = CustomEnginePool::new();
    for lid in 1..=4 {
        pool.add_voice(lid);
    }
    pool.enabled_voice_count = 1;
    crate::lisp_host::set_dgen_engine_enabled_voices(engine_id, 1);

    pool.shrink_released_voices(engine_id, 0, 1_000, 0);
    assert_eq!(crate::lisp_host::get_dgen_engine_enabled_voices(engine_id), 0);

    pool.shrink_released_voices(engine_id, 0, 1_000, 1);
    assert_eq!(pool.enabled_voice_count, 1);
    assert_eq!(crate::lisp_host::get_dgen_engine_enabled_voices(engine_id), 1);
    crate::lisp_host::reset_dgen_engine_enabled_voices(engine_id);
}

#[test]
fn custom_engine_pool_steals_same_tracks_active_voice_first() {
    let mut pool = CustomEnginePool::new();
    for lid in 1..=2 {
        pool.add_voice(lid);
    }

    let first = pool.allocate_voice(0, 0, 0.0, true, 6);
    let second = pool.allocate_voice(1, 1, 4.0, true, 6);
    assert_eq!(first.logical_id, 1);
    assert_eq!(second.logical_id, 2);

    let stolen = pool.allocate_voice(1, 1, 7.0, true, 6);
    assert!(stolen.stole_active_voice);
    assert_eq!(stolen.previous_track, Some(1));
    assert_eq!(stolen.logical_id, 2);
}

#[test]
fn custom_engine_pool_mono_reuses_same_tracks_voice_and_marks_active_steal() {
    let mut pool = CustomEnginePool::new();
    for lid in 1..=2 {
        pool.add_voice(lid);
    }

    let first = pool.allocate_voice(3, 3, 0.0, false, 6);
    let reused = pool.allocate_voice(3, 3, 12.0, false, 6);

    assert_eq!(reused.logical_id, first.logical_id);
    assert!(reused.stole_active_voice);
    assert_eq!(reused.previous_track, Some(3));
}

#[test]
fn custom_engine_pool_free_patch_always_targets_voice_zero_without_release_tail() {
    let mut pool = CustomEnginePool::new();
    for lid in 10..=12 {
        pool.add_voice(lid);
    }

    let first = pool.allocate_free_patch_voice(2, 2, 0.0).unwrap();
    let second = pool.allocate_free_patch_voice(2, 2, 7.0).unwrap();

    assert_eq!(first.voice_idx, 0);
    assert_eq!(first.logical_id, 10);
    assert_eq!(second.voice_idx, 0);
    assert_eq!(second.logical_id, 10);
    assert!(second.stole_active_voice);

    pool.release_free_patch_voice_by_logical_id(second.logical_id);

    assert!(!pool.voices[0].active);
    assert_eq!(pool.voices[0].assigned_track, Some(2));
    assert_eq!(pool.voices[0].release_started_sample, None);
}

#[test]
fn free_patch_transport_route_target_only_matches_custom_free_patch_tracks() {
    let state = SequencerState::new(3, Vec::new());
    state.runtime.instrument_type_flags[0]
        .store(InstrumentType::Custom.runtime_flag(), Ordering::Relaxed);
    state.runtime.instrument_run_mode_flags[0].store(
        CustomInstrumentRunMode::Instrument.runtime_flag(),
        Ordering::Relaxed,
    );
    state.runtime.track_engine_ids[0].store(10, Ordering::Relaxed);

    state.runtime.instrument_type_flags[1]
        .store(InstrumentType::Custom.runtime_flag(), Ordering::Relaxed);
    state.runtime.instrument_run_mode_flags[1].store(
        CustomInstrumentRunMode::FreePatch.runtime_flag(),
        Ordering::Relaxed,
    );
    state.runtime.track_engine_ids[1].store(11, Ordering::Relaxed);

    state.runtime.instrument_type_flags[2]
        .store(InstrumentType::Sampler.runtime_flag(), Ordering::Relaxed);
    state.runtime.instrument_run_mode_flags[2].store(
        CustomInstrumentRunMode::FreePatch.runtime_flag(),
        Ordering::Relaxed,
    );
    state.runtime.track_engine_ids[2].store(12, Ordering::Relaxed);

    assert_eq!(free_patch_transport_route_target(&state, 0, 3, true), None);
    assert_eq!(free_patch_transport_route_target(&state, 2, 3, true), None);

    let target = free_patch_transport_route_target(&state, 1, 3, true)
        .expect("custom free-patch track should produce a route target");
    assert_eq!(target.engine_id, 11);
    assert!(target.open);

    let stopped_target = free_patch_transport_route_target(&state, 1, 3, false)
        .expect("custom free-patch track should still be tracked while stopped");
    assert_eq!(stopped_target.engine_id, 11);
    assert!(!stopped_target.open);
    assert_eq!(stopped_target.route_hash, target.route_hash);
}

#[test]
fn free_patch_transport_route_target_hash_changes_when_route_nodes_change() {
    let state = SequencerState::new(2, Vec::new());
    state.runtime.instrument_type_flags[0]
        .store(InstrumentType::Custom.runtime_flag(), Ordering::Relaxed);
    state.runtime.instrument_run_mode_flags[0].store(
        CustomInstrumentRunMode::FreePatch.runtime_flag(),
        Ordering::Relaxed,
    );
    state.runtime.track_engine_ids[0].store(4, Ordering::Relaxed);
    state.runtime.engine_route_lids[4][0][0].store(100, Ordering::Relaxed);
    state.runtime.engine_route_lids_r[4][0][0].store(101, Ordering::Relaxed);

    let before = free_patch_transport_route_target(&state, 0, 2, false)
        .expect("route target should exist")
        .route_hash;

    state.runtime.engine_route_lids[4][0][0].store(200, Ordering::Relaxed);
    let after = free_patch_transport_route_target(&state, 0, 2, false)
        .expect("route target should exist after route-node change")
        .route_hash;

    assert_ne!(before, after);
}

#[test]
fn free_patch_transport_route_cache_does_not_suppress_stopped_mute() {
    let cached = FreePatchTransportRouteState {
        valid: true,
        engine_id: 3,
        route_hash: 99,
        open: false,
    };
    let stopped_target = FreePatchTransportRouteTarget {
        engine_id: 3,
        route_hash: 99,
        open: false,
    };
    let playing_target = FreePatchTransportRouteTarget {
        open: true,
        ..stopped_target
    };

    assert!(!free_patch_transport_route_cache_is_fresh(
        cached,
        stopped_target
    ));
    assert!(free_patch_transport_route_cache_is_fresh(
        FreePatchTransportRouteState {
            open: true,
            ..cached
        },
        playing_target
    ));
}

#[test]
fn countdown_gate_off_cancel_removes_matching_pending_lids() {
    let mut events = vec![
        CountdownEvent {
            remaining_samples: 100.0,
            period_samples: 0.0,
            repeats: 1,
            pattern_epoch: 1,
            seq: 0,
            kind: CountdownEventKind::GateOff(GateOffEvent {
                audition_generation: 0,
                track_idx: 0,
                logical_id: 10,
                target: GateOffTarget::Sampler { gatepitch_id: 100 },
            }),
        },
        CountdownEvent {
            remaining_samples: 100.0,
            period_samples: 0.0,
            repeats: 1,
            pattern_epoch: 1,
            seq: 1,
            kind: CountdownEventKind::GateOff(GateOffEvent {
                audition_generation: 0,
                track_idx: 0,
                logical_id: 20,
                target: GateOffTarget::Sampler { gatepitch_id: 200 },
            }),
        },
    ];
    let mut block_events = vec![
        BlockEvent {
            frame_offset: 12,
            seq: 2,
            kind: BlockEventKind::GateOff(GateOffEvent {
                audition_generation: 0,
                track_idx: 0,
                logical_id: 10,
                target: GateOffTarget::Sampler { gatepitch_id: 100 },
            }),
        },
        BlockEvent {
            frame_offset: 16,
            seq: 3,
            kind: BlockEventKind::GateOff(GateOffEvent {
                audition_generation: 0,
                track_idx: 0,
                logical_id: 20,
                target: GateOffTarget::Sampler { gatepitch_id: 200 },
            }),
        },
    ];

    super::cancel_gate_off_for_lid(&mut events, &mut block_events, 10);

    assert_eq!(events.len(), 1);
    assert!(matches!(
        events[0].kind,
        CountdownEventKind::GateOff(GateOffEvent { logical_id: 20, .. })
    ));
    assert_eq!(block_events.len(), 1);
    assert!(matches!(
        block_events[0].kind,
        BlockEventKind::GateOff(GateOffEvent { logical_id: 20, .. })
    ));
}

#[test]
fn retrig_cancel_preserves_scheduled_triggers_for_later_mute_group_winner() {
    let scheduled_countdown = match test_block_trigger(0, 1).kind {
        BlockEventKind::Scheduled(event) => event,
        _ => unreachable!(),
    };
    let mut countdown_events = vec![
        CountdownEvent {
            remaining_samples: 32.0,
            period_samples: 0.0,
            repeats: 1,
            pattern_epoch: 1,
            seq: 0,
            kind: CountdownEventKind::Scheduled(scheduled_countdown),
        },
        CountdownEvent {
            remaining_samples: 48.0,
            period_samples: 16.0,
            repeats: 1,
            pattern_epoch: 1,
            seq: 1,
            kind: CountdownEventKind::Retrig(RetrigEvent {
                audition_generation: 0,
                track_idx: 1,
                step: 0,
                gate: 16.0,
                target: RetrigTarget::Step { transpose: 0.0, velocity: 1.0, speed: 1.0, variant: 0 },
            }),
        },
    ];
    let mut block_events = vec![
        test_block_trigger(2, 1),
        BlockEvent {
            frame_offset: 20,
            seq: 3,
            kind: BlockEventKind::Retrig(RetrigEvent {
                audition_generation: 0,
                track_idx: 1,
                step: 0,
                gate: 16.0,
                target: RetrigTarget::Step { transpose: 0.0, velocity: 1.0, speed: 1.0, variant: 0 },
            }),
        },
    ];

    super::cancel_retrigs_for_track(&mut countdown_events, &mut block_events, 1);

    assert_eq!(countdown_events.len(), 1);
    assert!(matches!(
        countdown_events[0].kind,
        CountdownEventKind::Scheduled(_)
    ));
    assert_eq!(block_events.len(), 1);
    assert!(matches!(block_events[0].kind, BlockEventKind::Scheduled(_)));
}

#[test]
fn swing_delay_uses_full_pair_offset() {
    let delay = swing_delay_samples(48_000.0, 120.0, 75.0, SwingResolution::Sixteenth);
    assert_eq!(delay, 3_000.0);

    let straight = swing_delay_samples(48_000.0, 120.0, 50.0, SwingResolution::Sixteenth);
    assert_eq!(straight, 0.0);
}

#[test]
fn sound_fingerprint_changes_when_step_sound_changes() {
    let state = Arc::new(SequencerState::new(1, Vec::new()));
    state.runtime.track_engine_ids[0].store(2, Ordering::Relaxed);
    state.pattern.instrument_slots[0]
        .num_params
        .store(2, Ordering::Relaxed);
    state.pattern.instrument_slots[0].defaults.set(0, 0.2);
    state.pattern.instrument_slots[0].defaults.set(1, 0.4);

    let base = instrument_sound_fingerprint(&state, 0, 2, Some(3));
    state.pattern.instrument_slots[0].set_plock(3, 1, 0.9);
    let changed = instrument_sound_fingerprint(&state, 0, 2, Some(3));

    assert_ne!(base, changed);
}

#[test]
fn sound_fingerprint_changes_when_base_note_changes() {
    let state = Arc::new(SequencerState::new(1, Vec::new()));
    state.runtime.track_engine_ids[0].store(5, Ordering::Relaxed);
    state.pattern.instrument_slots[0]
        .num_params
        .store(1, Ordering::Relaxed);
    state.pattern.instrument_slots[0].defaults.set(0, 0.5);

    let base = instrument_sound_fingerprint(&state, 0, 5, None);
    state.pattern.instrument_base_note_offsets[0].store(12.0f32.to_bits(), Ordering::Relaxed);
    let changed = instrument_sound_fingerprint(&state, 0, 5, None);

    assert_ne!(base, changed);
}

#[test]
fn invalidating_custom_voice_cache_clears_all_fingerprints() {
    let mut pool = CustomEnginePool::new();
    pool.add_voice(10);
    pool.add_voice(20);
    pool.voices[0].fingerprint = 123;
    pool.voices[1].fingerprint = 456;

    pool.invalidate_sound_cache();

    assert_eq!(pool.voices[0].fingerprint, 0);
    assert_eq!(pool.voices[1].fingerprint, 0);
}

#[test]
fn rebuilt_synth_node_clears_that_voices_fingerprint() {
    // Patch-editor previews hot-reload the engine: each voice keeps its lid
    // but gets a fresh synth node at the DSP's compiled defaults. A voice
    // whose fingerprint survived would skip the next note's param dispatch.
    let state = SequencerState::new(1, Vec::new());
    let engine_id = 1;
    for (v, (lid, synth)) in [(10u64, 100u32), (20, 200)].into_iter().enumerate() {
        state.runtime.engine_voice_lids[engine_id][v].store(lid, Ordering::Relaxed);
        state.runtime.engine_synth_node_ids[engine_id][v].store(synth, Ordering::Relaxed);
    }
    state.runtime.engine_voice_counts.store(engine_id, 2, Ordering::Relaxed);
    let mut pool = CustomEnginePool::new();
    crate::audio::sync_custom_engine_pool(&state, engine_id, &mut pool);
    pool.voices[0].fingerprint = 123;
    pool.voices[1].fingerprint = 456;

    crate::audio::sync_custom_engine_pool(&state, engine_id, &mut pool);
    assert_eq!((pool.voices[0].fingerprint, pool.voices[1].fingerprint), (123, 456));

    state.runtime.engine_synth_node_ids[engine_id][1].store(201, Ordering::Relaxed);
    crate::audio::sync_custom_engine_pool(&state, engine_id, &mut pool);
    assert_eq!((pool.voices[0].fingerprint, pool.voices[1].fingerprint), (123, 0));
}

#[test]
fn resolved_chord_transpose_applies_accumulator_offset() {
    assert_eq!(resolved_chord_transpose(7.0, 0.0, 5.0), 12.0);
    assert_eq!(resolved_chord_transpose(7.0, 2.0, 8.0), 13.0);
}

#[test]
fn live_keyboard_transpose_applies_current_transpose_ramp_state() {
    let state = SequencerState::new(1, Vec::new());
    state.pattern.track_params[0].set_accumulator_idx(1);

    let resolved = resolve_live_keyboard_transpose(
        &state,
        &state.latest_scheduler_snapshot(),
        AccumulatorRuntimeState {
            value: 5.0,
            reversed: false,
        },
        0,
        2.0,
    );

    assert_eq!(resolved, 7.0);
}

#[test]
fn live_keyboard_transpose_quantizes_after_ramp_and_before_scene_transpose() {
    let state = SequencerState::new(1, Vec::new());
    state.pattern.track_params[0].set_accumulator_idx(1);
    state.pattern.track_params[0].set_fts_scale(1);
    state.write_current_scene_slot(crate::sequencer::SCENE_TRANSPOSE_SLOT,
        crate::process::ProcessLiteral::Number(1.0)).unwrap();
    // The scale (and its tuning) is read from the published snapshot.
    state.publish_scheduler_snapshot();

    let resolved = resolve_live_keyboard_transpose(
        &state,
        &state.latest_scheduler_snapshot(),
        AccumulatorRuntimeState {
            value: 1.0,
            reversed: false,
        },
        0,
        2.6,
    );

    assert_eq!(resolved, 5.0);
}

#[test]
fn live_keyboard_transpose_plays_the_tracks_microtonal_tuning() {
    let state = SequencerState::new(1, Vec::new());
    let just_major = crate::scale::SCALES
        .iter()
        .position(|scale| scale.name == "Just Major")
        .unwrap();
    state.pattern.track_params[0].set_fts_scale(just_major);
    let mut tuning = crate::scale::TrackTuning::DEFAULT;
    tuning.root = 2;
    tuning.offsets[4] = 10.0;
    state.pattern.track_params[0].set_tuning(tuning);
    state.publish_scheduler_snapshot();

    let live = |raw: f32| {
        resolve_live_keyboard_transpose(
            &state,
            &state.latest_scheduler_snapshot(),
            AccumulatorRuntimeState::default(),
            0,
            raw,
        )
    };
    // D root: F# is the just major third (386.31 cents above D)...
    assert!((live(6.0) - (2.0 + 3.863137)).abs() < 1e-4, "{}", live(6.0));
    // ...and A, the fifth, carries its +10 cent offset.
    assert!((live(9.0) - (2.0 + 7.119550)).abs() < 1e-4, "{}", live(9.0));
}

#[test]
fn scheduled_triggers_fire_while_track_is_gain_muted() {
    let state = SequencerState::new(2, Vec::new());
    state.pattern.track_params[1].set_mute(true);

    assert!(track_accepts_scheduled_trigger(&state, 0));
    assert!(track_accepts_scheduled_trigger(&state, 1));
    assert!(!track_accepts_scheduled_trigger(&state, 2));
}

#[test]
fn scheduled_triggers_fire_while_track_is_muted_by_solo() {
    let state = SequencerState::new(3, Vec::new());
    state.pattern.track_params[0].set_solo(true);

    assert!(track_accepts_scheduled_trigger(&state, 0));
    assert!(track_accepts_scheduled_trigger(&state, 1));
    assert!(track_accepts_scheduled_trigger(&state, 2));
}

// ── Step retrig (Machinedrum RTRG/RTIM), docs/step-retrig-spec.md ──

fn retrig_test_step(retrig: f32, retrig_rate: f32) -> ResolvedStep {
    ResolvedStep {
        duration: 1.0,
        velocity: 1.0,
        speed: 1.0,
        aux_a: 0.0,
        aux_b: 0.0,
        transpose: 0.0,
        pan: 0.0,
        chop: 1.0,
        retrig,
        retrig_rate,
        variant: 0.0,
    }
}

/// Collect every in-block hit offset a burst produces, walking whole blocks
/// until it runs out (or `max_blocks` is reached, for the infinite case).
fn retrig_hit_offsets(
    first_offset: f64,
    period: f64,
    repeats: u32,
    nframes: usize,
    max_blocks: usize,
) -> (Vec<u64>, Option<u32>) {
    let mut hits = Vec::new();
    let mut offset = first_offset;
    let mut remaining = repeats;
    for block in 0..max_blocks {
        let block_base = (block * nframes) as u64;
        let leftover =
            super::walk_repeating_offsets(offset, period, remaining, nframes, |frame_offset| {
                hits.push(block_base + frame_offset as u64)
            });
        match leftover {
            Some((next_offset, next_repeats)) => {
                offset = next_offset;
                remaining = next_repeats;
            }
            None => return (hits, None),
        }
    }
    (hits, Some(remaining))
}

#[test]
fn retrig_interval_is_tempo_relative_retrigs_per_beat() {
    // 120 BPM at 48k: one beat is 24000 samples, so 8 retrigs/beat is 3000
    // samples apart and 4/beat (the default, 16ths) is 6000.
    let step = retrig_test_step(3.0, 8.0);
    assert_eq!(
        super::retrig_interval_samples(&step, 48_000.0, 120.0),
        3_000.0
    );
    let default_rate = retrig_test_step(3.0, 4.0);
    assert_eq!(
        super::retrig_interval_samples(&default_rate, 48_000.0, 120.0),
        6_000.0
    );
    // Halving the tempo doubles the interval: rolls stay in time.
    assert_eq!(
        super::retrig_interval_samples(&step, 48_000.0, 60.0),
        6_000.0
    );
    // A zero rate cannot schedule anything (the MD's "RTIM 0 disables RTRG").
    assert!(
        !super::retrig_interval_samples(&retrig_test_step(3.0, 0.0), 48_000.0, 120.0).is_finite()
    );
}

#[test]
fn retrig_three_repeats_land_on_exact_sample_offsets() {
    let step = retrig_test_step(3.0, 8.0);
    let repeats = super::retrig_repeats_from_resolved(&step);
    assert_eq!(repeats, 3, "Retrig counts repeats after the initial hit");
    let period = super::retrig_interval_samples(&step, 48_000.0, 120.0);
    // The initial hit is the trigger itself at 0; the burst adds three more,
    // one interval apart, and then finishes.
    let (hits, remaining) = retrig_hit_offsets(period, period, repeats, 512, 64);
    assert_eq!(remaining, None, "a finite burst must terminate");
    assert_eq!(hits, vec![3_000, 6_000, 9_000]);
}

#[test]
fn retrig_infinite_keeps_scheduling_until_the_track_fires_again() {
    let step = retrig_test_step(crate::sequencer::RETRIG_INFINITE, 8.0);
    assert_eq!(super::retrig_repeats_from_resolved(&step), u32::MAX);

    let period = super::retrig_interval_samples(&step, 48_000.0, 120.0);
    let (hits, remaining) = retrig_hit_offsets(period, period, u32::MAX, 512, 64);
    assert!(
        remaining.is_some(),
        "RTRG 127 must still have repeats pending after many blocks"
    );
    assert_eq!(hits.len(), 10, "10 hits fit in 64 blocks of 512 frames");

    // The next trig on the track is what ends it: firing cancels the burst.
    let mut countdown_events = vec![CountdownEvent {
        remaining_samples: 100.0,
        period_samples: period,
        repeats: u32::MAX,
        pattern_epoch: 1,
        seq: 0,
        kind: CountdownEventKind::Retrig(RetrigEvent {
            audition_generation: 0,
            track_idx: 2,
            step: 0,
            gate: 128.0,
            target: RetrigTarget::Step { transpose: 0.0, velocity: 1.0, speed: 1.0, variant: 0 },
        }),
    }];
    let mut block_events = vec![BlockEvent {
        frame_offset: 8,
        seq: 1,
        kind: BlockEventKind::Retrig(RetrigEvent {
            audition_generation: 0,
            track_idx: 2,
            step: 0,
            gate: 128.0,
            target: RetrigTarget::Step { transpose: 0.0, velocity: 1.0, speed: 1.0, variant: 0 },
        }),
    }];
    super::cancel_retrigs_for_track(&mut countdown_events, &mut block_events, 2);
    assert!(countdown_events.is_empty());
    assert!(block_events.is_empty());
}

#[test]
fn retrig_custom_track_refires_the_same_logical_voices() {
    let mut voices = [RetrigCustomVoice::default(); crate::audio::MAX_VOICES];
    voices[0] = RetrigCustomVoice {
        logical_id: 77,
        pitch_hz: 440.0,
        velocity: 0.8,
    };
    voices[1] = RetrigCustomVoice {
        logical_id: 78,
        pitch_hz: 554.0,
        velocity: 0.8,
    };
    let target = RetrigTarget::Custom {
        voices,
        count: 2,
        engine_id: 0,
        free_patch: false,
        gated: true,
    };
    assert_eq!(super::armed_retrig_repeats(3, &target), 3);

    // Every repeat carries the identical voice identities, so a dgen voice is
    // re-excited in place instead of a fresh voice being stolen per hit.
    let event = RetrigEvent {
        audition_generation: 0,
        track_idx: 0,
        step: 0,
        gate: 3_000.0,
        target,
    };
    for _ in 0..3 {
        let RetrigTarget::Custom { voices, count, .. } = event.target else {
            panic!("custom track must keep a custom retrig target");
        };
        assert_eq!(count, 2);
        assert_eq!(voices[0].logical_id, 77);
        assert_eq!(voices[1].logical_id, 78);
    }

    // A custom track that allocated no voice has nothing to re-excite.
    let empty = RetrigTarget::Custom {
        voices: [RetrigCustomVoice::default(); crate::audio::MAX_VOICES],
        count: 0,
        engine_id: 0,
        free_patch: false,
        gated: true,
    };
    assert_eq!(super::armed_retrig_repeats(3, &empty), 0);
    // Sampler / modulator tracks always arm; they re-allocate from the step.
    assert_eq!(super::armed_retrig_repeats(3, &RetrigTarget::Step { transpose: 0.0, velocity: 1.0, speed: 1.0, variant: 0 }), 3);
}

#[test]
fn retrig_hit_gate_butts_hits_together_without_shortening_lone_hits() {
    // No repeats: the hit keeps the whole step gate.
    assert_eq!(super::retrig_hit_gate(12_000.0, 0, 3_000.0), 12_000.0);
    // Repeats due before the step ends: each hit is gated to the interval.
    assert_eq!(super::retrig_hit_gate(12_000.0, 3, 3_000.0), 3_000.0);
    // A slow burst never lengthens the hit past the step's own duration.
    assert_eq!(super::retrig_hit_gate(1_000.0, 3, 3_000.0), 1_000.0);
}

#[test]
fn sixteen_tracks_rolling_at_max_rate_fit_in_one_block_of_scratch() {
    // Worst case from the spec's budget: 16 tracks holding an infinite burst
    // at the top of the rate range (1024 retrigs/beat) through one 512-frame
    // block at 120 BPM / 48k.
    let step = retrig_test_step(crate::sequencer::RETRIG_INFINITE, 1_024.0);
    let period = super::retrig_interval_samples(&step, 48_000.0, 120.0);
    assert!(period > 1.0, "the top rate must still be above one sample");

    let mut pushed = 0usize;
    for _ in 0..16 {
        super::walk_repeating_offsets(period, period, u32::MAX, 512, |_| pushed += 1);
    }
    assert!(
        pushed <= super::SCHEDULED_BLOCK_SCRATCH_CAPACITY,
        "16 rolling tracks pushed {pushed} block events, over the \
         {} slot scratch capacity",
        super::SCHEDULED_BLOCK_SCRATCH_CAPACITY
    );
    // Documented headroom: the burst is a small fraction of the scratch.
    assert!(pushed < super::SCHEDULED_BLOCK_SCRATCH_CAPACITY / 4);
}
