/*!
The CPAL audio callback.

`audio_callback` runs once per output buffer and orchestrates the whole
module: topology resets, snapshot refresh, transport advance, pool and
route sync, live keyboard trigger handling, scheduled/countdown/block event
draining, rendering via `render_chunk`, master-recorder capture, metronome
mix and metering. Device callback timing is published by `stream`.
*/

#[allow(unused_imports)]
use super::*;

/// Flush subnormal floats to zero for all math on the calling thread.
///
/// The intrinsics are deprecated because changing MXCSR behind the compiler is
/// formally outside the default floating-point environment; setting FTZ/DAZ on
/// dedicated DSP threads is nonetheless the standard audio-engine practice this
/// codebase relies on, and nothing on these threads depends on subnormal
/// precision (f32 subnormals sit below roughly -750 dBFS).
#[allow(deprecated)]
pub(super) fn enable_flush_denormals_to_zero() {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use std::arch::x86_64::{_mm_getcsr, _mm_setcsr};
        const MXCSR_FLUSH_TO_ZERO: u32 = 1 << 15;
        const MXCSR_DENORMALS_ARE_ZERO: u32 = 1 << 6;
        _mm_setcsr(_mm_getcsr() | MXCSR_FLUSH_TO_ZERO | MXCSR_DENORMALS_ARE_ZERO);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AudioOutputPurpose {
    Playback,
    /// Offline arrangement export (session clips silenced so arrangement alone renders).
    Export { source_end_sample: u64 },
    /// Offline session clip / group resample (publishes SessionClock so session clips play).
    SessionExport { source_end_sample: u64 },
}

pub(super) fn audio_callback(data: &mut AudioCallbackData, output: &mut [f32]) {
    render_audio_block(data, output, AudioOutputPurpose::Playback);
}

/// Shared musical execution. Export consumes the master before live recording,
/// browser preview and metronome, and does not promote the calling thread to RT.
pub(super) fn render_audio_block(
    data: &mut AudioCallbackData,
    output: &mut [f32],
    purpose: AudioOutputPurpose,
) {
    #[cfg(feature = "audio-heap-audit")]
    let _heap = crate::heap_audit::AudioScope::enter();
    // Also cover the shared rendering path when exercised by offline export.
    #[cfg(feature = "audio-rtsan")]
    let _realtime = super::rt_audit::scope();
    if !data.callback_thread_initialized {
        data.callback_thread_initialized = true;
        // FTZ/DAZ are per-thread MXCSR state and this thread executes graph
        // nodes, so it needs the same subnormal-flush mode the audiograph
        // workers set in worker_main (see flush_denormals_to_zero there for
        // why silence is otherwise more expensive than sound on x86).
        enable_flush_denormals_to_zero();
        // cpal's ALSA backend spawns the callback thread with default
        // scheduling and no spawn hook, so promote it here on first entry.
        // The callback thread actively helps drain the graph; leaving it
        // SCHED_OTHER while the workers run SCHED_FIFO inverts priorities in
        // the audio path.
        #[cfg(target_os = "linux")]
        if purpose == AudioOutputPurpose::Playback {
            unsafe { promote_current_thread_rt() };
            // Direct FIFO promotion is final immediately. An rtkit request is
            // still pending here; its non-RT helper prints the achieved RR (or
            // normal-priority) result after the D-Bus reply instead.
            //
            // Either way the printing happens on the helper thread: formatting
            // the status allocates and `eprintln!` takes the process stderr
            // lock, neither of which belongs on the callback thread. This is a
            // single atomic store.
            let status = unsafe { audiograph::rt_status() };
            if status.callback_reported != 0 {
                super::rtkit::request_status_print();
            }
        }
    }
    let callback_start = Instant::now();
    #[cfg(feature = "audio-experiments")]
    let mut phase_clock = callback_start;
    // Always the graph block size: `FixedOutputBlocks` in stream.rs absorbs the
    // device's actual request, which on ALSA/PipeWire is neither fixed nor
    // hop-compatible (eseq-linux.73).
    let nframes = output.len() / data.num_channels;
    data.current_callback_nframes = nframes;
    data.trace_callback_counter = data.trace_callback_counter.wrapping_add(1);
    // The immutable scheduler snapshot is the commit point for topology.
    // Reading live num_tracks/epochs independently can observe the middle of
    // an add-track publication and clear valid events before the scheduler can
    // possibly have produced replacements.
    //
    // Both halves of this refresh are realtime-safe (bead eseq-sj01): the
    // snapshot arrives through a bounded lock-free ring rather than
    // `latest_scheduler_snapshot()`'s `std::sync::Mutex` (no priority
    // inheritance, so a publish landing here could futex-wait the audio thread
    // behind the UI thread), and the outgoing `Arc` is handed to the reclaimer
    // instead of being dropped here. When this thread held the last reference,
    // that drop freed the whole deep structure — per-step chord `Vec`s,
    // per-step effect p-locks, `String`-bearing effect descriptors, order tens
    // of thousands of frees — inside the block budget.
    let previous_snapshot_version = data.scheduler_snapshot_version;
    data.state.snapshot_handoff().refresh(
        &mut data.scheduler_snapshot,
        &mut data.scheduler_snapshot_version,
    );
    let num_tracks = data.scheduler_snapshot.transport.num_tracks;
    let topology_epoch = data.scheduler_snapshot.transport.topology_epoch;
    if num_tracks != data.last_num_tracks || topology_epoch != data.last_topology_epoch {
        // A non-compacting topology keeps existing track indices stable. Even
        // when one track's instrument changed (and therefore its pattern epoch
        // advanced), callback runtime for every unaffected track remains valid.
        let non_compacting = num_tracks >= data.last_num_tracks;
        if data.trace_audio {
            eprintln!(
                "audio-trace: topology {} tracks {}->{} epoch {}->{} rendered_samples={}",
                if non_compacting { "reconcile" } else { "reset" },
                data.last_num_tracks,
                num_tracks,
                data.last_topology_epoch,
                topology_epoch,
                data.rendered_samples.load(Ordering::Acquire),
            );
            data.trace_render_probe_blocks = data.trace_render_probe_blocks.max(12);
        }
        if non_compacting {
            reconcile_event_compatible_topology(data, num_tracks, topology_epoch);
        } else {
            let deleted_track = (data.last_num_tracks.checked_sub(num_tracks) == Some(1))
                .then(|| data.pending_topology_delete_track.take())
                .flatten();
            reset_audio_runtime_for_track_topology(
                data,
                num_tracks,
                topology_epoch,
                deleted_track,
            );
        }
    }
    if data.state.topology_edit_in_flight() {
        let track = data
            .state
            .transport
            .topology_edit_track
            .load(Ordering::Acquire) as usize;
        if track < MAX_TRACKS {
            data.pending_topology_delete_track = Some(track);
        }
    }
    let block_start_sample = data.rendered_samples.load(Ordering::Acquire);
    if data.scheduler_snapshot_version != previous_snapshot_version {
        release_newly_disabled_rack_slots(data, block_start_sample);
    }
    let block_end_sample = block_start_sample + nframes as u64;
    let transport_playing = data.state.transport.playing.load(Ordering::Relaxed);
    if transport_playing && !data.transport_was_playing {
        data.transport_beats = 0.0;
        data.metronome = MetronomeState::default();
    }
    if transport_playing {
        // Timestamp at callback entry, before graph work, so the UI can
        // interpolate between blocks rather than reading a stale playhead.
        data.state
            .transport
            .record_clock
            .publish(data.transport_beats, callback_start);
    } else {
        data.transport_beats = 0.0;
        data.metronome = MetronomeState::default();
    }
    if !transport_playing && data.transport_was_playing {
        super::sampler_retarget::release_sampler_retargets_on_stop(data, block_end_sample);
    }
    data.transport_was_playing = transport_playing;
    #[cfg(feature = "audio-experiments")]
    let snapshot_refresh_us = super::experiment::phase_elapsed(&mut phase_clock.clone());
    #[cfg(feature = "audio-experiments")]
    let mut sub_clock = Instant::now();
    let host_transport_clock = compute_host_transport_clock(data, block_start_sample);
    sync_instrument_host_clock_params(data, host_transport_clock);
    #[cfg(feature = "audio-experiments")]
    let instrument_clock_us = super::experiment::phase_elapsed(&mut sub_clock);
    sync_effect_modulator_transport_clock_params(data, host_transport_clock);
    #[cfg(feature = "audio-experiments")]
    let effect_clock_us = super::experiment::phase_elapsed(&mut sub_clock);
    sync_dj_mixer_transport_phase(data);

    #[cfg(feature = "audio-experiments")]
    let snapshot_transport_us = super::experiment::phase_elapsed(&mut phase_clock);

    // Sync voice pools against current runtime bindings. Project loads can
    // replace tracks in-place, so growth-only sync leaves dead logical IDs.
    for t in 0..num_tracks {
        sync_sampler_voice_pool(&data.state, t, &mut data.voice_pools[t]);

        if let Some(engine_id) = track_engine_id(&data.state, t) {
            sync_custom_engine_pool(
                &data.state,
                engine_id,
                &mut data.custom_engine_pools[engine_id],
            );
        }
    }
    sync_rack_voice_pools(data, num_tracks);
    sync_free_patch_transport_routes(data, num_tracks);

    super::live_params::apply_live_instrument_params(data);

    #[cfg(feature = "audio-experiments")]
    let pool_sync_us = super::experiment::phase_elapsed(&mut phase_clock);

    // Process keyboard triggers
    let mut processed_keyboard_trigger = false;
    while let Ok(event) = data.keyboard_rx.try_recv() {
        let mut kt = match event {
            crate::sequencer::LiveInputEvent::Note(note) => note,
            crate::sequencer::LiveInputEvent::SourceNote(note) => {
                data.pressure.press_generation(note.track, note.source, note.generation);
                continue;
            }
            crate::sequencer::LiveInputEvent::Pressure { port, channel, note, value } => {
                data.pressure.set(port, channel, note, value);
                super::pressure::dispatch_held_pressure(data,
                    super::pressure::PressureTarget::Source { port, channel, note });
                continue;
            }
            crate::sequencer::LiveInputEvent::PitchBend { port, channel, value } => {
                data.pressure.set_pitch_bend(port, channel, value);
                super::pressure::dispatch_held_pressure(data,
                    super::pressure::PressureTarget::Source { port, channel, note: None });
                continue;
            }
            crate::sequencer::LiveInputEvent::ModWheel { port, channel, value } => {
                data.pressure.set_mod_wheel(port, channel, value);
                super::pressure::dispatch_held_pressure(data,
                    super::pressure::PressureTarget::Source { port, channel, note: None });
                continue;
            }
            crate::sequencer::LiveInputEvent::ResetControllers { port, channel } => {
                data.pressure.reset_channel(port, channel);
                super::pressure::dispatch_held_pressure(data,
                    super::pressure::PressureTarget::Reset { port, channel });
                continue;
            }
            crate::sequencer::LiveInputEvent::Slide { port, channel, value } => {
                data.pressure.set_slide(port, channel, value);
                super::pressure::dispatch_held_pressure(data,
                    super::pressure::PressureTarget::Source { port, channel, note: None });
                continue;
            }
        };
        processed_keyboard_trigger = true;
        if kt.track >= num_tracks {
            continue;
        }
        // Pre-instrument sequencer stage (docs/sequencer-devices-spec.md):
        // live keyboard notes excite active sequencer devices rather than
        // bypassing them (even when transport is stopped). In Transform mode
        // the sequencer consumes the live note and emits the resulting triggers.
        data.sequencer_stage
            .drain_handoff(data.state.sequencer_runtime_handoff());
        if data
            .sequencer_stage
            .track_has_active_sequencer(kt.track, &data.scheduler_snapshot)
        {
            data.sequencer_stage.record_live_keyboard_note(&kt);
            if data
                .sequencer_stage
                .track_intercepts_live_keyboard(kt.track, &data.scheduler_snapshot)
            {
                continue;
            }
        }
        let instrument_type = InstrumentType::from_runtime_flag(
            data.state.runtime.instrument_type_flags[kt.track].load(Ordering::Relaxed),
        );
        if matches!(instrument_type, InstrumentType::Empty | InstrumentType::Audio) {
            continue;
        }
        let is_custom = instrument_type == InstrumentType::Custom;
        let forces_mono = data.scheduler_snapshot.tracks.get(kt.track)
            .is_some_and(|track| track.instrument_slot.instrument_forces_mono(&ScheduledInstrumentParams::new()));
        let track_polyphonic = !forces_mono && data.state.pattern.track_params[kt.track].is_polyphonic();
        let track_max_polyphony = if forces_mono { 1 } else { data.state.pattern.track_params[kt.track].get_max_polyphony() };
        let mono_trigger = data.state.pattern.track_params[kt.track].get_mono_trigger();
        data.voice_pools[kt.track].polyphonic = track_polyphonic;
        let base_note_offset = f32::from_bits(
            data.state.pattern.instrument_base_note_offsets[kt.track].load(Ordering::Relaxed),
        );

        if kt.note_off {
            if !data.pressure.release_generation(kt.track, kt.source, kt.generation) { continue; }
        } else {
            data.pressure.press_generation(kt.track, kt.source, kt.generation);
        }
        // A rack whose slots are all mono Custom instruments holds keys like a
        // mono Custom track; otherwise a released older key would gate off the
        // voice the newest key is sounding and force a retrigger.
        let rack_mono = instrument_type == InstrumentType::Rack
            && data
                .scheduler_snapshot
                .tracks
                .get(kt.track)
                .and_then(|track| track.rack_track.as_ref())
                .is_some_and(rack_live_keys_play_mono);
        let custom_mono = is_custom && (!track_polyphonic || track_max_polyphony == 1)
            && track_custom_run_mode(&data.state, kt.track) != CustomInstrumentRunMode::FreePatch;
        let mono = (custom_mono || rack_mono) && live_key_release_cuts_voice(&data.state, kt.track);
        let mut resumed_hold = false;
        let mut held_transpose = None;
        if mono {
            if kt.note_off {
                match data.mono_held[kt.track].release(&kt) {
                    MonoRelease::Buried => {
                        // The key never owned the sounding voice, but its hold
                        // record must not outlive the physical press.
                        take_active_keyboard_note(
                            &mut data.active_keyboard_notes, kt.track, kt.transpose, kt.source,
                        );
                        continue;
                    }
                    MonoRelease::Resume(previous) => {
                        // Transfer ownership without sending a gate-off. The
                        // allocator and GatePitch apply the chosen trigger policy.
                        let active = take_active_keyboard_note(
                            &mut data.active_keyboard_notes, kt.track, kt.transpose, kt.source,
                        );
                        if active.is_none() {
                            // The live voice was stolen or reset; releasing a
                            // stale key must not resurrect an unrelated note.
                            data.mono_held[kt.track].clear();
                            continue;
                        }
                        kt = previous.trigger;
                        held_transpose = Some(previous.resolved_transpose);
                        resumed_hold = true;
                    }
                    MonoRelease::Unheld | MonoRelease::Last => {}
                }
            }
        } else {
            data.mono_held[kt.track].clear();
        }

        if kt.note_off {
            if let Some(active_note) =
                take_active_keyboard_note(&mut data.active_keyboard_notes, kt.track, kt.transpose, kt.source)
            {
                if live_key_release_cuts_voice(&data.state, kt.track) {
                    // A released key must stop an infinite retrig roll on this
                    // track (docs/step-retrig-spec.md): the burst is owned by
                    // the voice the key is holding open.
                    cancel_retrigs_for_track(
                        &mut data.countdown_events,
                        &mut data.block_events,
                        kt.track,
                    );
                    release_active_keyboard_note(data, active_note, 0, block_end_sample);
                }
            }
        } else {
            if transport_playing && !resumed_hold {
                // Stamp the render-timeline beat this live note-on sounds at
                // (bead eseq-2awi): live recording repositions the pressed
                // note from this instead of its wall-clock press estimate.
                data.state
                    .push_live_trigger_stamp(kt.track, kt.transpose, data.transport_beats);
            }
            // Note-on: allocate voice and trigger
            let mut resolved_transpose = held_transpose.unwrap_or_else(|| resolve_live_keyboard_transpose(
                &data.state,
                &data.scheduler_snapshot,
                data.accumulator_states[kt.track],
                kt.track,
                kt.transpose,
            ));
            if mono && !resumed_hold {
                let Some(selected) = data.mono_held[kt.track].press_with_priority(kt, resolved_transpose,
                    data.state.pattern.track_params[kt.track].get_voice_priority()) else { continue; };
                kt = selected.trigger;
                resolved_transpose = selected.resolved_transpose;
            }
            enforce_mute_group_for_winning_track(data, kt.track, block_start_sample, 0);
            release_rack_choke_group_track_voices(data, kt.track, block_start_sample, 0);
            if let Some(slot) = data.state.transport.trigger_variant.get(kt.track) {
                slot.store(kt.variant, Ordering::Relaxed);
            }
            if instrument_type == InstrumentType::Rack {
                let snapshot = Arc::clone(&data.scheduler_snapshot);
                let rack = snapshot
                    .tracks
                    .get(kt.track)
                    .and_then(|track| track.rack_track.as_ref());
                if let Some(rack) = rack {
                    if !fire_live_keyboard_rack_note(data, kt.track, &kt, resolved_transpose, rack)
                    {
                        continue;
                    }
                } else {
                    continue;
                }
            } else if is_custom {
                let Some(engine_id) = track_engine_id(&data.state, kt.track) else {
                    continue;
                };
                let default_params =
                    resolve_snapshot_instrument_defaults(&data.scheduler_snapshot, kt.track);
                let default_tensor_params =
                    resolve_live_instrument_tensor_defaults(&data.state, kt.track);
                let mut key_locked_params = key_locked_live_instrument_params(
                    &data.state,
                    kt.track,
                    resolved_transpose,
                    base_note_offset,
                    None,
                    &default_params,
                );
                // A live pad hit's variant (rack pad variants spec §4.2).
                let pad_snapshot = Arc::clone(&data.scheduler_snapshot);
                if let Some(overlay) = pad_snapshot.pad_variants.get(kt.track, kt.variant) {
                    apply_live_pad_variant(
                        &data.state,
                        kt.track,
                        &overlay.instrument,
                        None,
                        &mut key_locked_params,
                    );
                }
                let locked_mono = data.scheduler_snapshot.tracks.get(kt.track)
                    .is_some_and(|track| track.instrument_slot.instrument_forces_mono(&key_locked_params));
                let track_polyphonic = track_polyphonic && !locked_mono;
                let track_max_polyphony = if locked_mono { 1 } else { track_max_polyphony };
                let free_patch = track_custom_run_mode(&data.state, kt.track)
                    == CustomInstrumentRunMode::FreePatch;
                let allocation = if free_patch {
                    let Some(allocation) = data.custom_engine_pools[engine_id]
                        .allocate_free_patch_voice(kt.track, kt.track, resolved_transpose)
                    else {
                        continue;
                    };
                    allocation
                } else {
                    let Some(allocation) = data.custom_engine_pools[engine_id].allocate_voice_with_priority(
                        kt.track,
                        kt.track,
                        resolved_transpose,
                        track_polyphonic,
                        track_max_polyphony,
                        if mono { crate::sequencer::VoicePriority::Last } else { data.state.pattern.track_params[kt.track].get_voice_priority() },
                        kt.origin(),
                    ) else { continue; };
                    allocation
                };
                let legato = !free_patch && allocation.continues_mono_note(
                    kt.track, track_polyphonic, track_max_polyphony,
                    mono_trigger,
                );
                let voice_idx = allocation.voice_idx;
                data.custom_engine_pools[engine_id].note_voice_allocated(engine_id, voice_idx);
                let voice_lid = allocation.logical_id;
                let fingerprint = instrument_param_bundle_fingerprint(
                    engine_id,
                    base_note_offset,
                    &key_locked_params,
                    &default_tensor_params,
                );
                let synth_id = data.state.runtime.engine_synth_node_ids[engine_id][voice_idx]
                    .load(Ordering::Relaxed);
                let modulator_id = data.state.runtime.engine_modulator_node_ids[engine_id]
                    [voice_idx]
                    .load(Ordering::Relaxed);
                if voice_lid == 0 || synth_id == 0 || modulator_id == 0 {
                    continue;
                }
                if data.trace_audio {
                    let enabled = data.custom_engine_pools[engine_id].enabled_voice_count;
                    eprintln!(
                        "audio-trace: keyboard custom note-on track={} engine={engine_id} voice={voice_idx} lid={voice_lid} synth={synth_id} mod={modulator_id} enabled_voices={enabled} poly={track_polyphonic} stolen={}",
                        kt.track, allocation.stole_active_voice,
                    );
                    data.trace_render_probe_blocks = data.trace_render_probe_blocks.max(12);
                }
                let pitch_hz = custom_pitch_hz(resolved_transpose, base_note_offset);
                cancel_gate_off_for_lid(
                    &mut data.countdown_events,
                    &mut data.block_events,
                    voice_lid,
                );
                data.legato_holds.clear_lid(voice_lid);
                unsafe {
                    route_custom_voice_to_consumer(
                        data.lg.0,
                        &data.state,
                        engine_id,
                        voice_idx,
                        allocation.previous_route,
                        kt.track,
                    );
                    if data.custom_engine_pools[engine_id].voices[voice_idx].fingerprint
                        != fingerprint
                    {
                        dispatch_instrument_params_to_voice(
                            data.lg.0,
                            synth_id as u64,
                            modulator_id as u64,
                            &key_locked_params,
                        );
                        dispatch_instrument_tensor_params_to_voice(
                            data.lg.0,
                            synth_id as u64,
                            &default_tensor_params,
                        );
                    }
                }
                data.custom_engine_pools[engine_id].voices[voice_idx].fingerprint = fingerprint;
                if !legato && (allocation.stole_active_voice || !track_polyphonic || free_patch) {
                    let off_seq = next_block_event_sequence(data);
                    unsafe {
                        send_custom_note_off(data.lg.0, voice_lid, 0, off_seq);
                    }
                }
                let on_seq = next_block_event_sequence(data);
                unsafe {
                    send_custom_note_on(data.lg.0, voice_lid, 0, on_seq, pitch_hz, kt.velocity, legato);
                }
                if !free_patch && !live_key_release_cuts_voice(&data.state, kt.track) {
                    // Key-up will not cut it: ring out like a sequenced one-shot.
                    data.custom_engine_pools[engine_id].mark_one_shot(voice_idx);
                }
                store_active_keyboard_note(
                    &mut data.active_keyboard_notes,
                    kt.track,
                    kt.transpose,
                    kt.source,
                    midi_note_from_transpose(resolved_transpose, base_note_offset),
                    kt.velocity,
                    &[ActiveKeyboardVoice {
                        logical_id: voice_lid,
                        gatepitch_id: 0,
                        target: ActiveKeyboardVoiceTarget::Custom {
                            engine_id,
                            free_patch,
                        },
                    }],
                );
            } else {
                let tp = &data.state.pattern.track_params[kt.track];
                let Some(kb_inst_slot) = data
                    .scheduler_snapshot
                    .tracks
                    .get(kt.track)
                    .map(|track| &track.instrument_slot)
                else {
                    continue;
                };
                let mut kb_sampler_params = resolve_rack_slot_sampler_defaults(kb_inst_slot);
                let mut kb_instrument_params =
                    resolve_snapshot_instrument_defaults(&data.scheduler_snapshot, kt.track);
                // A live pad hit's variant (rack pad variants spec §4.5).
                if let Some(overlay) = data.scheduler_snapshot.pad_variants.get(kt.track, kt.variant) {
                    apply_pad_variant_to_sampler_params(
                        kb_inst_slot,
                        &overlay.instrument,
                        None,
                        &mut kb_sampler_params,
                    );
                    apply_snapshot_pad_variant(
                        kb_inst_slot,
                        &overlay.instrument,
                        None,
                        &mut kb_instrument_params,
                    );
                }
                let mut trigger_transpose = resolved_transpose;
                if resolve_slice(
                    &data.state,
                    kt.track,
                    &mut kb_sampler_params,
                    &mut trigger_transpose,
                ) == SliceTriggerVerdict::Ignore
                {
                    continue;
                }
                // `resolve_slice` consumes the note to pick the slice and zeroes the
                // transpose, so adding the base-note offset unconditionally leaves
                // classic mode untouched and makes `base` the pitch offset that every
                // slice plays at.
                trigger_transpose += base_note_offset;
                let voice = data.voice_pools[kt.track]
                    .allocate_voice_retriggering_same_note(resolved_transpose);
                let voice_lid = voice.logical_id;
                if voice_lid == 0 {
                    continue;
                }
                let kb = kb_sampler_params;
                let attack_samples = kb.attack_ms * data.sample_rate as f32 / 1000.0;
                let release_samples = kb.release_ms * data.sample_rate as f32 / 1000.0;
                let gate_mode = if tp.is_gate_on() { 1.0 } else { 0.0 };
                let kb_loop_xfade_samples = kb.loop_xfade_ms * data.sample_rate as f32 / 1000.0;
                let (
                    kb_warp_enabled,
                    kb_warp_mode,
                    kb_warp_ratio,
                    kb_warp_sample_bpm,
                    kb_warp_project_bpm,
                    kb_warp_ptr_lo,
                    kb_warp_ptr_hi,
                ) = sampler_warp_runtime(
                    &data.state,
                    kt.track,
                    kb.warp_enabled,
                    kb.warp_mode,
                    kb.sample_bpm,
                );
                if voice.modulator_id > 0 {
                    let gatepitch_seq = next_event_sequence_from(&mut data.event_seq);
                    unsafe {
                        dispatch_sampler_modulator_params_to_voice(
                            data.lg.0,
                            voice.modulator_id as u64,
                            &kb_instrument_params,
                        );
                        send_custom_trigger(
                            data.lg.0,
                            voice.gatepitch_id as u64,
                            0,
                            gatepitch_seq,
                            custom_pitch_hz(trigger_transpose, 0.0),
                            kt.velocity,
                        );
                    }
                }
                let sampler_seq = next_event_sequence_from(&mut data.event_seq);
                unsafe {
                    send_keyboard_trigger(
                        data.lg.0,
                        voice_lid,
                        0,
                        sampler_seq,
                        trigger_transpose,
                        kt.velocity,
                        kb.playback_speed,
                        attack_samples,
                        release_samples,
                        gate_mode,
                        kb.start_point,
                        kb.end_point,
                        kb.instrument_enabled,
                        kb.reverse,
                        kb.loop_mode,
                        kb_loop_xfade_samples,
                        kb.sr_hz,
                        kb_warp_enabled,
                        kb_warp_mode,
                        kb_warp_ratio,
                        kb_warp_sample_bpm,
                        kb_warp_project_bpm,
                        kb_warp_ptr_lo,
                        kb_warp_ptr_hi,
                        kb.warp_preserve,
                        kb.warp_seg_loop_mode,
                        kb.warp_seg_envelope,
                        kb.scrub,
                    );
                    dispatch_sampler_extra_params_to_voice(
                        data.lg.0,
                        voice_lid,
                        &kb_instrument_params,
                    );
                }
                store_active_keyboard_note(
                    &mut data.active_keyboard_notes,
                    kt.track,
                    kt.transpose,
                    kt.source,
                    midi_note_from_transpose(resolved_transpose, base_note_offset),
                    kt.velocity,
                    &[ActiveKeyboardVoice {
                        logical_id: voice_lid,
                        gatepitch_id: voice.gatepitch_id,
                        target: ActiveKeyboardVoiceTarget::Sampler { pool_id: kt.track },
                    }],
                );
            }
            if let Some(note) = midi_note_from_transpose(resolved_transpose, base_note_offset) {
                data.state.mark_live_note_trigger(kt.track, note);
            }
            data.state.transport.trigger_flash[kt.track].store(255, Ordering::Relaxed);
            super::pressure::dispatch_held_pressure(data,
                super::pressure::PressureTarget::Track(kt.track));
        }
    }
    for track in 0..num_tracks {
        data.state.replace_live_notes(
            track,
            data.active_keyboard_notes[track]
                .iter()
                .filter_map(|note| {
                    note.and_then(|note| {
                        note.midi_note.map(|midi_note| (midi_note, note.velocity))
                    })
                }),
        );
    }
    if processed_keyboard_trigger {
        sync_free_patch_transport_routes(data, num_tracks);
    }
    super::sampler_retarget::dispatch_sampler_retargets(data, nframes, num_tracks, transport_playing);

    #[cfg(feature = "audio-experiments")]
    let live_input_us = super::experiment::phase_elapsed(&mut phase_clock);

    // Schedule accumulator reset on play-start or pattern change; consumed at next step 0.
    {
        let playing = data.state.transport.playing.load(Ordering::Relaxed);
        let pattern = data.state.current_scene_index() as u32;
        if (!data.last_playing && playing) || data.last_pattern != pattern {
            // Pattern changes and fresh playback should always reapply custom instrument params
            // even if a voice slot is being reused from an older sound state.
            for pool in &mut data.custom_engine_pools {
                pool.invalidate_sound_cache();
            }
            // The engine sizes its worker pool from what recent blocks cost,
            // and a paused or lighter scene says nothing about this one.
            unsafe { live_expect_load_change(data.lg.0) };
            data.pending_accum_reset = [true; MAX_TRACKS];
            data.mod_triggers.clear_latches();
            data.sequencer_stage.reset_for_transport(&data.scheduler_snapshot);
        }
        if !playing && data.last_playing {
            data.scheduled_events.clear();
            clear_transport_countdown_events(data);
            data.mod_triggers.clear_latches();
            data.mod_triggers.clear_pending();
            data.sequencer_stage.reset_for_transport(&data.scheduler_snapshot);
        }
        data.last_playing = playing;
        data.last_pattern = pattern;
    }

    // Push BPM to per-voice modulators when it changes. Track Filter/Delay
    // inserts are descriptor-managed on the control side.
    let bpm = data.state.transport.bpm.load(Ordering::Relaxed);
    if bpm != data.last_bpm {
        data.last_bpm = bpm;
        let bpm_f = bpm as f32;
        for lid in data.state.runtime.modulator_lids.iter().take(data.scheduler_snapshot.transport.num_tracks) {
            unsafe {
                dispatch_track_modulator_bpm(data.lg.0, lid.load(Ordering::Relaxed), bpm_f);
            }
        }
        for engine in &data.state.runtime.engine_modulator_node_ids {
            for node in engine {
                let logical_id = node.load(Ordering::Relaxed);
                if logical_id != 0 {
                    unsafe {
                        dispatch_voice_modulator_bpm(data.lg.0, logical_id as u64, bpm_f);
                    }
                }
            }
        }
        for pool in &data.voice_pools {
            for voice in pool.voices.iter().take(pool.num_voices) {
                if voice.modulator_id > 0 {
                    unsafe {
                        dispatch_voice_modulator_bpm(data.lg.0, voice.modulator_id as u64, bpm_f);
                    }
                }
                if voice.logical_id != 0 {
                    unsafe {
                        params_push_wrapper(
                            data.lg.0,
                            ParamMsg {
                                idx: PARAM_WARP_PROJECT_BPM,
                                logical_id: voice.logical_id,
                                fvalue: bpm_f,
                            },
                        );
                    }
                }
            }
        }
    }

    let mod_reset_counter = data
        .state
        .transport
        .mod_reset_counter
        .load(Ordering::Relaxed);
    if mod_reset_counter != data.last_mod_reset_counter {
        data.last_mod_reset_counter = mod_reset_counter;
        for lid in data.state.runtime.modulator_lids.iter().take(data.scheduler_snapshot.transport.num_tracks) {
            unsafe {
                dispatch_track_modulator_reset(data.lg.0, lid.load(Ordering::Relaxed), mod_reset_counter as f32);
            }
        }
        for engine in &data.state.runtime.engine_modulator_node_ids {
            for node in engine {
                let logical_id = node.load(Ordering::Relaxed);
                if logical_id != 0 {
                    unsafe {
                        params_push_wrapper(
                            data.lg.0,
                            ParamMsg {
                                idx: crate::instruments::voice_modulator::PARAM_RESET_COUNTER as u64,
                                logical_id: logical_id as u64,
                                fvalue: mod_reset_counter as f32,
                            },
                        );
                    }
                }
            }
        }
    }

    let current_pattern_epoch = data.scheduler_snapshot.transport.pattern_epoch;
    #[cfg(feature = "audio-experiments")]
    let control_params_us = super::experiment::phase_elapsed(&mut phase_clock);
    #[cfg(feature = "audio-experiments")]
    let mut event_clock = phase_clock;
    #[cfg(feature = "audio-experiments")]
    { data.event_profile = super::experiment::EventProfile::default(); }
    begin_mod_trigger_block(data, num_tracks, transport_playing);
    collect_due_countdown_events(data, nframes, current_pattern_epoch);
    #[cfg(feature = "audio-experiments")]
    { data.event_profile.countdown_us = super::experiment::phase_elapsed(&mut event_clock); }
    drain_scheduled_events_for_callback(data, block_start_sample, nframes, current_pattern_epoch);
    #[cfg(feature = "audio-experiments")]
    { data.event_profile.queue_us = super::experiment::phase_elapsed(&mut event_clock); }
    run_sequencer_stage(
        data,
        num_tracks,
        nframes,
        transport_playing,
        host_transport_clock,
    );
    let source_end = match purpose {
        AudioOutputPurpose::Playback => None,
        AudioOutputPurpose::Export { source_end_sample }
        | AudioOutputPurpose::SessionExport { source_end_sample } => Some(source_end_sample),
    };
    dispatch_block_events_until(data, block_start_sample, source_end);
    // The render timeline the audio tracks' session clips launch against
    // (docs/audio-session-clips-spec.md §6): playback and offline session
    // resamples, so arrangement export still renders the arrangement alone.
    {
        let bpm = data.state.transport.bpm.load(Ordering::Relaxed).max(1) as f64;
        let drive_session = matches!(
            purpose,
            AudioOutputPurpose::Playback | AudioOutputPurpose::SessionExport { .. }
        );
        data.state.audio_player_slots().clock.publish(
            block_start_sample,
            data.transport_beats,
            bpm / (data.sample_rate * 60.0),
            transport_playing && drive_session,
        );
    }
    // Slice voices follow the transport whatever the render is for (the
    // session clock above stops for an arrangement export).
    data.state.audio_player_slots().publish_slice_transport(transport_playing);
    // After the scheduled params, so a region lock wins over a stamp.
    unsafe {
        crate::audio_track::apply_region_locks(
            data.lg.0,
            data.state.audio_player_slots(),
            block_start_sample,
        );
    }
    #[cfg(feature = "audio-experiments")]
    { data.event_profile.dispatch_us = super::experiment::phase_elapsed(&mut event_clock); }

    #[cfg(feature = "audio-experiments")]
    let scheduled_events_us = super::experiment::phase_elapsed(&mut phase_clock);

    let custom_release_tail_samples =
        (CUSTOM_ENGINE_RELEASE_TAIL_SECONDS * data.sample_rate).round() as u64;
    for engine_id in data.state.runtime.engine_voice_counts.live_indices() {
        if data.state.runtime.engine_voice_counts.load(engine_id, Ordering::Acquire) == 0 {
            continue;
        }
        let minimum_enabled_voices = usize::from(custom_engine_requires_idle_voice(
            data, engine_id, num_tracks,
        ));
        data.custom_engine_pools[engine_id].shrink_released_voices(
            engine_id,
            block_end_sample,
            custom_release_tail_samples,
            minimum_enabled_voices,
        );
    }

    let probe_render = data.trace_audio && data.trace_render_probe_blocks > 0;
    if probe_render {
        eprintln!(
            "audio-trace: render-start callback={} nframes={nframes} tracks={num_tracks} countdown_len={} rendered_samples={block_start_sample}",
            data.trace_callback_counter,
            data.countdown_events.len(),
        );
    }
    let render_start = probe_render.then(Instant::now);
    #[cfg(feature = "audio-experiments")]
    let voice_retirement_us = super::experiment::phase_elapsed(&mut phase_clock);
    render_chunk(data, output);
    detect_mod_triggers(data, num_tracks, nframes, transport_playing);
    #[cfg(feature = "audio-experiments")]
    let render_us = super::experiment::phase_elapsed(&mut phase_clock);
    if let Some(render_start) = render_start {
        let (chunk_peak_l, chunk_peak_r) = interleaved_peak(output, data.num_channels);
        eprintln!(
            "audio-trace: render-done callback={} nframes={nframes} elapsed_us={} peak_l={chunk_peak_l:.6} peak_r={chunk_peak_r:.6}",
            data.trace_callback_counter,
            render_start.elapsed().as_micros(),
        );
        data.trace_render_probe_blocks -= 1;
    }
    data.rendered_samples
        .store(block_end_sample, Ordering::Release);
    data.state.set_audio_rendered_sample(block_end_sample);
    data.state.stamp_audio_clock(block_start_sample, nframes as u64, data.sample_rate, callback_start);

    if purpose == AudioOutputPurpose::Playback {
        data.master_recorder.capture(output);

        preview::mix_preview(
            &mut data.preview,
            output,
            data.num_channels,
            data.sample_rate,
        );

        if transport_playing
            && data
                .state
                .transport
                .metronome_enabled
                .load(Ordering::Relaxed)
        {
            let bpm = data.state.transport.bpm.load(Ordering::Relaxed) as f64;
            mix_metronome(
                &mut data.metronome,
                output,
                data.num_channels,
                data.sample_rate,
                data.transport_beats,
                bpm,
            );
        }
    }
    if transport_playing {
        let bpm = data.state.transport.bpm.load(Ordering::Relaxed) as f64;
        data.transport_beats += nframes as f64 * bpm / (data.sample_rate * 60.0);
    }

    // Scan interleaved output for peak levels
    let (peak_l, peak_r) = interleaved_peak(output, data.num_channels);
    data.state
        .transport
        .peak_l
        .store(peak_l.to_bits(), Ordering::Relaxed);
    data.state
        .transport
        .peak_r
        .store(peak_r.to_bits(), Ordering::Relaxed);

    if data.trace_audio {
        let active_custom_voices: usize = data
            .custom_engine_pools
            .iter()
            .map(|pool| {
                pool.voices
                    .iter()
                    .take(pool.num_voices)
                    .filter(|v| v.active)
                    .count()
            })
            .sum();
        let active_sampler_voices: usize = data
            .voice_pools
            .iter()
            .map(|pool| {
                pool.voices
                    .iter()
                    .take(pool.num_voices)
                    .filter(|v| v.active)
                    .count()
            })
            .sum();
        let active_voices = active_custom_voices + active_sampler_voices;
        if active_voices > 0 && peak_l <= 0.000001 && peak_r <= 0.000001 {
            data.trace_silent_active_callbacks =
                data.trace_silent_active_callbacks.saturating_add(1);
            if data.trace_silent_active_callbacks == 16
                || data.trace_silent_active_callbacks % 128 == 0
            {
                eprintln!(
                    "audio-trace: silent while voices active callbacks={} streak={} tracks={num_tracks} custom_active={active_custom_voices} sampler_active={active_sampler_voices} rendered_samples={} topology_epoch={} playing={} countdown_len={} late_events={} dropped_events={}",
                    data.trace_callback_counter,
                    data.trace_silent_active_callbacks,
                    data.rendered_samples.load(Ordering::Acquire),
                    topology_epoch,
                    data.state.transport.playing.load(Ordering::Relaxed),
                    data.countdown_events.len(),
                    data.late_scheduled_events,
                    data.dropped_scheduled_events,
                );
            }
        } else {
            data.trace_silent_active_callbacks = 0;
        }

        let sample_rate = data.sample_rate.max(1.0) as u64;
        let callbacks_per_second = (sample_rate / nframes.max(1) as u64).max(1);
        if data.trace_callback_counter % callbacks_per_second == 0 {
            eprintln!(
                "audio-trace: heartbeat callbacks={} rendered_samples={} tracks={num_tracks} active_custom={active_custom_voices} active_sampler={active_sampler_voices} peak_l={peak_l:.6} peak_r={peak_r:.6} topology_epoch={} cpu_load_pct={:.1}",
                data.trace_callback_counter,
                data.rendered_samples.load(Ordering::Acquire),
                topology_epoch,
                f32::from_bits(data.state.transport.cpu_load_pct.load(Ordering::Relaxed)),
            );
            let mod_stats = crate::instruments::voice_modulator::take_process_stats();
            if mod_stats.calls > 0 {
                eprintln!(
                    "audio-trace: modulator-stats calls={} rendered={} disabled_custom={} disabled_sampler={} all_slots_off={} unbound_rendered={} rendered_frames={} disabled_frames={} all_slots_off_frames={}",
                    mod_stats.calls,
                    mod_stats.rendered_calls,
                    mod_stats.disabled_custom_skips,
                    mod_stats.disabled_sampler_skips,
                    mod_stats.all_slots_off_calls,
                    mod_stats.unbound_rendered_calls,
                    mod_stats.rendered_frames,
                    mod_stats.disabled_frames,
                    mod_stats.all_slots_off_frames,
                );
                for stats in mod_stats.engines {
                    eprintln!(
                        "audio-trace: modulator-engine engine={} enabled={} calls={} rendered={} disabled={} rendered_frames={} disabled_frames={}",
                        stats.engine_id,
                        stats.enabled_voices,
                        stats.calls,
                        stats.rendered_calls,
                        stats.disabled_skips,
                        stats.rendered_frames,
                        stats.disabled_frames,
                    );
                }
                for stats in mod_stats.sampler_tracks {
                    eprintln!(
                        "audio-trace: modulator-sampler track={} active_mask=0x{:03x} calls={} rendered={} disabled={} rendered_frames={} disabled_frames={}",
                        stats.track_idx,
                        stats.active_mask,
                        stats.calls,
                        stats.rendered_calls,
                        stats.disabled_skips,
                        stats.rendered_frames,
                        stats.disabled_frames,
                    );
                }
            }
        }
    }

    publish_active_voice_counts(data, num_tracks);

    #[cfg(feature = "audio-experiments")]
    {
        let post_render_us = super::experiment::phase_elapsed(&mut phase_clock);
        super::experiment::record_block(callback_start, super::experiment::CallbackPhases {
            snapshot_transport_us, pool_sync_us, live_input_us, control_params_us,
            scheduled_events_us, voice_retirement_us, render_us, post_render_us,
            snapshot_refresh_us, instrument_clock_us, effect_clock_us,
        }, data, output);
    }
}
