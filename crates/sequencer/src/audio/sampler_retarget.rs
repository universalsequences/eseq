/*!
Audio-thread side of the quantized sampler retarget (spores-spec §5.3; the
mailbox and boundary math live in `instruments::sampler_retarget`).

Once per block, after live keys: drain new requests, arm each at its
boundary on the render timeline (`transport_beats`, the metronome's clock),
and fire the ones whose boundary falls inside this block at that exact
frame. Firing is a `GBE_SAMPLER_RETARGET` (buffer, region, start, anchor)
followed on the same frame by a NOTE_ON built from the track's own sampler
settings, like a held live key: the sampler adopts the region, hands the
outgoing voice to its fade voices and continues in time. Nothing here
allocates: the armed slots are preallocated per track.
*/

#[allow(unused_imports)]
use super::*;
use crate::instruments::sampler::{sampler_retarget_aux, GBE_SAMPLER_RETARGET};
use crate::instruments::sampler_retarget::{arm, deadline_frame, SamplerRetargetRequest};

pub(super) fn dispatch_sampler_retargets(
    data: &mut AudioCallbackData,
    nframes: usize,
    num_tracks: usize,
    playing: bool,
) {
    let state = Arc::clone(&data.state);
    let mailbox = &state.sampler_retargets;
    while let Some(request) = mailbox.pop() {
        let Some(slot) = data.armed_sampler_retargets.get_mut(request.track) else {
            mailbox.mark_dropped(request.track, request.token);
            continue;
        };
        // Made during a Play that has since stopped (its sample was still
        // loading): stopped, it would fire at once and start the music again.
        if !playing && request.issued_beats.is_some() {
            mailbox.mark_dropped(request.track, request.token);
            continue;
        }
        // A newer retarget for the same track replaces a pending one.
        *slot = Some(arm(request, data.transport_beats, playing));
        mailbox.mark_armed(request.track, request.token);
    }
    let bpm = state.transport.bpm.load(Ordering::Relaxed).max(1) as f64;
    let beats_per_frame = bpm / (data.sample_rate * 60.0);
    for track in 0..data.armed_sampler_retargets.len() {
        let Some(armed) = data.armed_sampler_retargets[track] else {
            continue;
        };
        // Stopped after arming: the boundary will never come; fire now.
        let deadline = if playing { armed.deadline_beats } else { data.transport_beats };
        let Some(frame) = deadline_frame(deadline, data.transport_beats, beats_per_frame, nframes)
        else {
            continue;
        };
        data.armed_sampler_retargets[track] = None;
        let beat = if playing {
            data.transport_beats + frame as f64 * beats_per_frame
        } else {
            data.transport_beats
        };
        // Its boundary passed while the buffer loaded: start where it would be.
        let request = if playing {
            armed.request.caught_up(beat - armed.deadline_beats)
        } else {
            armed.request
        };
        if track >= num_tracks || !fire_sampler_retarget(data, &request, frame) {
            mailbox.mark_dropped(track, request.token);
            continue;
        }
        mailbox.mark_applied(track, request.token, beat);
    }
}

/// Transport stop: a retarget's note is held with no note-off of its own
/// (a stem plays on through its song, looping), so stopping releases each
/// one, and drops retargets still waiting for a boundary (stopped, they
/// would fire at once and start the music again).
pub(super) fn release_sampler_retargets_on_stop(data: &mut AudioCallbackData, block_end_sample: u64) {
    for track in 0..data.armed_sampler_retargets.len() {
        if let Some(armed) = data.armed_sampler_retargets[track].take() {
            data.state.sampler_retargets.mark_dropped(track, armed.request.token);
        }
    }
    for track in 0..data.sampler_retarget_voices.len() {
        let Some(voice) = data.sampler_retarget_voices[track].take() else {
            continue;
        };
        // Only while the slot still holds the retarget's note (note 0): a
        // sequenced note or a live key may have taken it since.
        let still_ours = data.voice_pools.get(track).is_some_and(|pool| {
            pool.voices[..pool.num_voices]
                .iter()
                .any(|v| v.logical_id == voice.logical_id && v.active && v.note == 0.0)
        });
        if still_ours {
            release_active_keyboard_voice(data, voice, 0, block_end_sample);
        }
    }
}

/// Push the retarget + note-on pair for `request` at `frame`. False when the
/// track is not a sampler track (nothing to retarget).
fn fire_sampler_retarget(
    data: &mut AudioCallbackData,
    request: &SamplerRetargetRequest,
    frame: u32,
) -> bool {
    let track = request.track;
    let instrument_type = InstrumentType::from_runtime_flag(
        data.state.runtime.instrument_type_flags[track].load(Ordering::Relaxed),
    );
    if instrument_type != InstrumentType::Sampler {
        return false;
    }
    let Some(inst_slot) = data
        .scheduler_snapshot
        .tracks
        .get(track)
        .map(|track| &track.instrument_slot)
    else {
        return false;
    };
    let params = resolve_rack_slot_sampler_defaults(inst_slot);
    let instrument_params = resolve_snapshot_instrument_defaults(&data.scheduler_snapshot, track);
    let (warp_enabled, warp_mode, warp_ratio, sample_bpm, project_bpm, _, _) = sampler_warp_runtime(
        &data.state,
        track,
        params.warp_enabled,
        params.warp_mode,
        request.sample_bpm.unwrap_or(params.sample_bpm),
    );
    // A retarget plays its stem as one held note: the same voice every time
    // (transpose 0 retriggers it in poly mode too), so the outgoing audio is
    // that voice's own fade, never a second voice left looping.
    let voice = data.voice_pools[track].allocate_voice_retriggering_same_note(0.0);
    let voice_lid = voice.logical_id;
    let modulator_id = voice.modulator_id;
    let gatepitch_id = voice.gatepitch_id;
    if voice_lid == 0 {
        return false;
    }
    let sample_rate = data.sample_rate as f32;
    let tp = &data.state.pattern.track_params[track];
    let gate_mode = if tp.is_gate_on() { 1.0 } else { 0.0 };
    let loop_mode = if request.region().is_some() { 2.0 } else { params.loop_mode };
    let aux = sampler_retarget_aux(
        request.buffer_id,
        request.source_sample_rate,
        request.start_frame,
        request.region(),
        request.anchor(),
    );
    let retarget_seq = next_event_sequence_from(&mut data.event_seq);
    unsafe {
        if modulator_id > 0 {
            let gatepitch_seq = next_event_sequence_from(&mut data.event_seq);
            dispatch_sampler_modulator_params_to_voice(
                data.lg.0,
                modulator_id as u64,
                &instrument_params,
            );
            send_custom_trigger(
                data.lg.0,
                gatepitch_id as u64,
                frame,
                gatepitch_seq,
                custom_pitch_hz(0.0, 0.0),
                1.0,
            );
        }
        push_graph_block_event(data.lg.0, voice_lid, frame, retarget_seq, GBE_SAMPLER_RETARGET, &aux);
        let note_seq = next_event_sequence_from(&mut data.event_seq);
        send_keyboard_trigger(
            data.lg.0,
            voice_lid,
            frame,
            note_seq,
            0.0,
            1.0,
            params.playback_speed,
            params.attack_ms * sample_rate / 1000.0,
            params.release_ms * sample_rate / 1000.0,
            gate_mode,
            params.start_point,
            params.end_point,
            params.instrument_enabled,
            params.reverse,
            loop_mode,
            params.loop_xfade_ms * sample_rate / 1000.0,
            params.sr_hz,
            warp_enabled,
            warp_mode,
            warp_ratio,
            sample_bpm,
            project_bpm,
            // The track's onset table describes its own sample, not this
            // buffer: Beats runs off the uniform grid here.
            0.0,
            0.0,
            params.warp_preserve,
            params.warp_seg_loop_mode,
            params.warp_seg_envelope,
            params.scrub,
        );
        dispatch_sampler_extra_params_to_voice(data.lg.0, voice_lid, &instrument_params);
    }
    data.state.transport.trigger_flash[track].store(255, Ordering::Relaxed);
    if let Some(held) = data.sampler_retarget_voices.get_mut(track) {
        *held = Some(ActiveKeyboardVoice {
            logical_id: voice_lid,
            gatepitch_id,
            target: ActiveKeyboardVoiceTarget::Sampler { pool_id: track },
        });
    }
    true
}
