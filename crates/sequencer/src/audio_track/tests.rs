use super::*;

const HOST_RATE: f32 = 48_000.0;
/// 120 bpm at 48 kHz: 24 000 host frames per beat.
const SAMPLES_PER_BEAT: f64 = 24_000.0;

fn mapping(beat: f64) -> SongRenderMapping {
    SongRenderMapping {
        beat,
        beats_per_sample: 1.0 / SAMPLES_PER_BEAT,
        pass_start_sample: 0,
        end_beat: 64.0,
        anchor_beat: beat,
        anchor_wrapped: false,
        loop_window: None,
        open_ended: false,
    }
}

fn player() -> RegionPlayerState {
    RegionPlayerState {
        slot: std::ptr::null(),
        host_rate: HOST_RATE,
        ramp: 1.0,
        last_beat: 0.0,
        last_beats_per_sample: 0.0,
        region_hint: 0,
        monitor_seen: std::ptr::null(),
        monitor_cursor: 0,
        monitor_ramp: 0.0,
        beats_voices: [BeatsVoiceSlot::default(); 2],
        complex_voices: [ComplexVoiceMeta::default(); 2],
        session: SessionState::new(),
        slices: SliceState::new(),
    }
}

/// A source whose left channel at frame `n` is `n` and right is `-n`, so
/// every read says which frame it came from.
fn ramp_pcm(frames: usize, sample_rate: u32) -> Arc<SourcePcm> {
    let samples = (0..frames).flat_map(|n| [n as f32, -(n as f32)]).collect();
    Arc::new(SourcePcm { samples, sample_rate })
}

fn region(start: f64, end: f64, offset: f64, pcm: Arc<SourcePcm>) -> PlaybackRegion {
    PlaybackRegion {
        id: 1,
        start_beat: start,
        end_beat: end,
        source_offset: offset,
        step: sample_core::playback_ratio(pcm.sample_rate, HOST_RATE),
        repitch_frames_per_beat: None,
        beats_warp: None,
        complex_warp: None,
        warp_map: None,
        loop_window: None,
        reversed: false,
        reverse_anchor: 0.0,
        polarity_invert: false,
        channel_mode: ChannelMode::Stereo,
        gain: 1.0,
        fade_in: 0.0,
        fade_out: 0.0,
        fade_in_power: 1.0,
        fade_out_power: 1.0,
        xfade_pre: 0.0,
        xfade_post: 0.0,
        pcm,
        locks: Vec::new(),
    }
}

fn render(
    player: &mut RegionPlayerState,
    playback: &AudioTrackPlayback,
    mapping: Option<SongRenderMapping>,
    block_start: u64,
    frames: usize,
) -> (Vec<f32>, Vec<f32>) {
    let mut engines = [ComplexWarp::new(), ComplexWarp::new()];
    render_with_engines(player, &mut engines, playback, mapping, block_start, frames)
}

fn render_with_engines(
    player: &mut RegionPlayerState,
    engines: &mut [ComplexWarp; 2],
    playback: &AudioTrackPlayback,
    mapping: Option<SongRenderMapping>,
    block_start: u64,
    frames: usize,
) -> (Vec<f32>, Vec<f32>) {
    let (mut left, mut right) = (vec![9.0; frames], vec![9.0; frames]);
    render_block(player, engines, Some(playback), mapping, block_start, &mut left, &mut right);
    (left, right)
}

#[test]
fn plays_the_source_frame_for_each_song_position_past_the_declick() {
    let pcm = ramp_pcm(96_000, 48_000);
    let playback = AudioTrackPlayback { regions: vec![region(1.0, 3.0, 100.0, pcm)], ..Default::default() };
    let mut player = player();
    // Block starts half a beat into the region: 12 000 host frames in.
    let (left, right) = render(&mut player, &playback, Some(mapping(1.5)), 0, 8);
    for (n, (l, r)) in left.iter().zip(&right).enumerate() {
        let frame = 100.0 + 12_000.0 + n as f32;
        assert!((l - frame).abs() < 1e-3 && (r + frame).abs() < 1e-3, "frame {n}: {l} {r}");
    }
}

#[test]
fn a_44k_source_steps_at_its_native_rate() {
    let pcm = ramp_pcm(96_000, 44_100);
    let playback = AudioTrackPlayback { regions: vec![region(0.0, 4.0, 0.0, pcm)], ..Default::default() };
    let mut player = player();
    // One beat in: 24 000 host frames = 22 050 source frames.
    let (left, _) = render(&mut player, &playback, Some(mapping(1.0)), 0, 2);
    assert!((left[0] - 22_050.0).abs() < 1e-2, "{}", left[0]);
    assert!((left[1] - 22_050.919).abs() < 1e-2, "{}", left[1]);
}

#[test]
fn edges_fade_over_the_declick_and_gaps_are_silent() {
    let pcm = Arc::new(SourcePcm { samples: vec![1.0; 2 * 96_000].into(), sample_rate: 48_000 });
    let playback = AudioTrackPlayback { regions: vec![region(1.0, 2.0, 0.0, pcm)], ..Default::default() };
    let mut player = player();
    // Start 4 frames before the region.
    let start = 1.0 - 4.0 / SAMPLES_PER_BEAT;
    let (left, _) = render(&mut player, &playback, Some(mapping(start)), 0, 72);
    assert_eq!(&left[..4], &[0.0; 4], "nothing plays before the region");
    assert_eq!(left[4], 0.0, "the first frame of the region starts the fade at zero");
    assert!((left[4 + 32] - 0.5).abs() < 1e-6, "halfway through the declick");
    assert!((left[4 + 64] - 1.0).abs() < 1e-6);

    // The last frames before the end fade back down.
    let mut player = self::player();
    let end = 2.0 - 2.0 / SAMPLES_PER_BEAT;
    let (left, _) = render(&mut player, &playback, Some(mapping(end)), 0, 4);
    assert!((left[0] - 2.0 / 64.0).abs() < 1e-6, "{}", left[0]);
    assert!((left[1] - 1.0 / 64.0).abs() < 1e-6, "{}", left[1]);
    assert_eq!(&left[2..], &[0.0, 0.0], "past the end is silence");
}

#[test]
fn regions_past_their_audio_play_silence() {
    let pcm = ramp_pcm(10, 48_000);
    let playback = AudioTrackPlayback { regions: vec![region(0.0, 4.0, 0.0, pcm)], ..Default::default() };
    let mut player = player();
    let (left, _) = render(&mut player, &playback, Some(mapping(1.0)), 0, 4);
    assert_eq!(left, vec![0.0; 4]);
}

#[test]
fn starting_ramps_in_and_stopping_ramps_out_from_where_it_was() {
    let pcm = Arc::new(SourcePcm { samples: vec![1.0; 2 * 960_000].into(), sample_rate: 48_000 });
    let playback = AudioTrackPlayback { regions: vec![region(0.0, 32.0, 0.0, pcm)], ..Default::default() };
    let mut player = player();
    player.ramp = 0.0;
    let (left, _) = render(&mut player, &playback, Some(mapping(4.0)), 0, 128);
    assert!((left[0] - 1.0 / 64.0).abs() < 1e-6, "the transport starts silent");
    assert_eq!(left[127], 1.0);

    let (left, _) = render(&mut player, &playback, None, 128, 128);
    assert!(left[0] > 0.9 && left[0] < 1.0, "stopping fades instead of cutting: {}", left[0]);
    assert_eq!(left[127], 0.0);
    assert_eq!(player.ramp, 0.0);
}

#[test]
fn a_seek_ramps_from_silence_instead_of_splicing() {
    let pcm = Arc::new(SourcePcm { samples: vec![1.0; 2 * 960_000].into(), sample_rate: 48_000 });
    let playback = AudioTrackPlayback { regions: vec![region(0.0, 32.0, 0.0, pcm)], ..Default::default() };
    let mut player = player();
    render(&mut player, &playback, Some(mapping(4.0)), 0, 64);
    let (left, _) = render(&mut player, &playback, Some(mapping(9.0)), 64, 4);
    assert!(left[0] < 0.05, "the jump restarts the ramp: {}", left[0]);
}

#[test]
fn a_loop_wrap_inside_a_block_lands_on_the_exact_frame() {
    let pcm = ramp_pcm(960_000, 48_000);
    let playback = AudioTrackPlayback { regions: vec![region(0.0, 1.0, 0.0, pcm)], ..Default::default() };
    let mut player = player();
    let looping = SongRenderMapping {
        end_beat: 8.0,
        anchor_beat: 0.0,
        loop_window: Some((0.0, 8.0)),
        ..mapping(8.0 - 2.0 / SAMPLES_PER_BEAT)
    };
    let (left, _) = render(&mut player, &playback, Some(looping), 0, 4);
    assert_eq!(&left[..2], &[0.0, 0.0], "beats 7.99… hold no region");
    // Frame 2 is song beat 0 again: source frame 0, and the ramp restarts.
    assert_eq!(left[2], 0.0);
    assert!(left[3] > 0.0 && left[3] < 1.0, "{}", left[3]);
}

#[test]
fn frames_before_the_pass_start_are_silent() {
    let pcm = Arc::new(SourcePcm { samples: vec![1.0; 2 * 96_000].into(), sample_rate: 48_000 });
    let playback = AudioTrackPlayback { regions: vec![region(0.0, 4.0, 0.0, pcm)], ..Default::default() };
    let mut player = player();
    let pre_roll = SongRenderMapping { pass_start_sample: 1_002, ..mapping(1.0) };
    let (left, _) = render(&mut player, &playback, Some(pre_roll), 1_000, 4);
    assert_eq!(&left[..2], &[0.0, 0.0]);
    assert!(left[2] > 0.0);
}

#[test]
fn hint_search_finds_regions_in_any_order() {
    let pcm = ramp_pcm(10, 48_000);
    let playback = AudioTrackPlayback {
        regions: (0..8)
            .map(|n| region(n as f64 * 2.0, n as f64 * 2.0 + 1.0, 0.0, Arc::clone(&pcm)))
            .collect(),
        ..Default::default()
    };
    assert_eq!(playback.region_at(6.5, 0), Some(3));
    assert_eq!(playback.region_at(6.5, 3), Some(3));
    assert_eq!(playback.region_at(8.0, 3), Some(4));
    assert_eq!(playback.region_at(7.5, 3), None);
    assert_eq!(playback.region_at(100.0, 7), None);
}

#[test]
fn retired_snapshots_wait_for_the_audio_thread_to_finish_a_block() {
    let rendered = Box::leak(Box::new(AtomicU64::new(512)));
    let song = Box::leak(Box::new(SongPositionShared::default()));
    let mut players = AudioTrackPlayers::default();
    players.rendered = Some(rendered as *const AtomicU64);
    players.slots.push(Box::new(AudioTrackSlot {
        playback: AtomicPtr::new(std::ptr::null_mut()),
        song: song as *const SongPositionShared,
        applied_playback: AtomicU64::new(0),
        applied_region: std::sync::atomic::AtomicI64::new(-1),
        monitor_ring: AtomicPtr::new(std::ptr::null_mut()),
        monitor_channels: std::sync::atomic::AtomicU32::new(0),
        session: AtomicPtr::new(std::ptr::null_mut()),
        session_pitch: std::sync::atomic::AtomicU32::new(0),
        session_status: SessionStatusCell::default(),
        slices: crossbeam_queue::ArrayQueue::new(1),
        slice_report: SliceReport::default(),
        slices_playing: std::ptr::null(),
        registry: std::ptr::null(),
        clock: std::ptr::null(),
        rendered: rendered as *const AtomicU64,
        complex_engines: UnsafeCell::new(Box::new(ComplexTrackEngines::new())),
    }));
    players.publish(0, AudioTrackPlayback::default());
    assert_eq!(players.retired_len(), 0, "nothing to retire on the first publish");
    players.publish(0, AudioTrackPlayback::default());
    assert_eq!(players.retired_len(), 1, "a block may still be reading the old snapshot");
    rendered.store(1_024, Ordering::SeqCst);
    players.reclaim();
    assert_eq!(players.retired_len(), 0);
    // Session snapshots retire the same way.
    players.publish_session(0, AudioSessionPlayback::default());
    players.publish_session(0, AudioSessionPlayback::default());
    assert_eq!(players.retired_sessions.len(), 1);
    rendered.store(2_048, Ordering::SeqCst);
    players.reclaim();
    assert!(players.retired_sessions.is_empty());
    assert!(players.published_session(0).is_some());
}

#[test]
fn a_looping_region_repeats_its_window() {
    let pcm = ramp_pcm(96_000, 48_000);
    let mut looped = region(0.0, 8.0, 100.0, pcm);
    looped.loop_window = Some((100.0, 1_100.0));
    let playback = AudioTrackPlayback { regions: vec![looped], ..Default::default() };
    let mut player = player();
    // 2 000 host frames in: 1 000 frames through the loop twice, back at its start.
    let (left, _) = render(&mut player, &playback, Some(mapping(2_000.0 / SAMPLES_PER_BEAT)), 0, 2);
    assert!((left[0] - 100.0).abs() < 1e-2, "{}", left[0]);
    assert!((left[1] - 101.0).abs() < 1e-2, "{}", left[1]);
}

fn lock_slot() -> AudioTrackSlot {
    let rendered = Box::leak(Box::new(AtomicU64::new(0)));
    let song = Box::leak(Box::new(SongPositionShared::default()));
    AudioTrackSlot {
        playback: AtomicPtr::new(std::ptr::null_mut()),
        applied_playback: AtomicU64::new(0),
        applied_region: std::sync::atomic::AtomicI64::new(-1),
        monitor_ring: AtomicPtr::new(std::ptr::null_mut()),
        monitor_channels: std::sync::atomic::AtomicU32::new(0),
        session: AtomicPtr::new(std::ptr::null_mut()),
        session_pitch: std::sync::atomic::AtomicU32::new(0),
        session_status: SessionStatusCell::default(),
        slices: crossbeam_queue::ArrayQueue::new(1),
        slice_report: SliceReport::default(),
        slices_playing: std::ptr::null(),
        registry: std::ptr::null(),
        clock: std::ptr::null(),
        song: song as *const SongPositionShared,
        rendered: rendered as *const AtomicU64,
        complex_engines: UnsafeCell::new(Box::new(ComplexTrackEngines::new())),
    }
}

/// eseq-a921: entering a locking region pushes its value, staying in it
/// re-asserts it every block, and leaving it (or stopping) pushes the track
/// value back. A region that locks nothing reverts too.
#[test]
fn region_locks_apply_inside_their_region_and_revert_outside() {
    let pcm = ramp_pcm(48_000, 48_000);
    let wet = LockParam { logical_id: 7, idx: 2, base: 0.18 };
    let mut locked = region(1.0, 2.0, 0.0, Arc::clone(&pcm));
    locked.locks = vec![(0, 0.6)];
    let playback = AudioTrackPlayback {
        regions: vec![region(0.0, 1.0, 0.0, Arc::clone(&pcm)), locked],
        lock_params: vec![wet],
        generation: 1,
    };
    let slot = lock_slot();
    let step = |beat: Option<f64>| {
        let mut pushed = Vec::new();
        apply_slot_locks(&slot, &playback, beat, &mut |param, value| pushed.push((param.logical_id, value)));
        pushed
    };
    assert_eq!(step(Some(0.5)), vec![(7, 0.18)], "first block: the track value");
    assert_eq!(step(Some(0.6)), vec![], "an unlocked region pushes nothing after that");
    assert_eq!(step(Some(1.0)), vec![(7, 0.6)], "entering the locking region");
    assert_eq!(step(Some(1.5)), vec![(7, 0.6)], "re-asserted every block inside it");
    assert_eq!(step(Some(2.5)), vec![(7, 0.18)], "past its end: back to the track value");
    assert_eq!(step(Some(1.2)), vec![(7, 0.6)], "a seek back in");
    assert_eq!(step(None), vec![(7, 0.18)], "stopping reverts");
}

/// A republished snapshot is told apart by its generation, not its address
/// (a freed snapshot's can come back): one that drops the lock reverts the
/// parameter even though the region index did not change.
#[test]
fn a_republished_snapshot_without_the_lock_reverts_it() {
    let pcm = ramp_pcm(48_000, 48_000);
    let wet = LockParam { logical_id: 7, idx: 2, base: 0.18 };
    let mut locked = region(0.0, 2.0, 0.0, Arc::clone(&pcm));
    locked.locks = vec![(0, 0.6)];
    let before = AudioTrackPlayback { regions: vec![locked], lock_params: vec![wet], generation: 1 };
    let after = AudioTrackPlayback {
        regions: vec![region(0.0, 2.0, 0.0, pcm)],
        lock_params: vec![wet],
        generation: 2,
    };
    let slot = lock_slot();
    let step = |playback: &AudioTrackPlayback| {
        let mut pushed = Vec::new();
        apply_slot_locks(&slot, playback, Some(1.0), &mut |_, value| pushed.push(value));
        pushed
    };
    assert_eq!(step(&before), vec![0.6]);
    assert_eq!(step(&after), vec![0.18], "the lock was removed: back to the track value");
    assert_eq!(step(&after), Vec::<f32>::new());
}

/// One constant-1.0 source, long enough for every region below.
fn ones() -> Arc<SourcePcm> {
    Arc::new(SourcePcm { samples: vec![1.0; 2 * 480_000].into(), sample_rate: 48_000 })
}

fn level_at(playback: &AudioTrackPlayback, beat: f64) -> f32 {
    let mut hint = 0;
    let mut voices = [BeatsVoiceSlot::default(); 2];
    let mut complex_meta = [ComplexVoiceMeta::default(); 2];
    let mut complex_engines = [ComplexWarp::new(), ComplexWarp::new()];
    playback
        .frame_at(
            beat,
            1.0 / SAMPLES_PER_BEAT,
            HOST_RATE,
            &mut hint,
            &mut voices,
            &mut complex_meta,
            &mut complex_engines,
        )
        .0
}

#[test]
fn a_curved_fade_follows_its_power() {
    let mut fading = region(0.0, 4.0, 0.0, ones());
    fading.fade_in = SAMPLES_PER_BEAT;
    fading.fade_in_power = crate::sequencer::fade_curve_power(-1.0 / 3.0);
    fading.fade_out = SAMPLES_PER_BEAT;
    fading.fade_out_power = 0.5;
    let playback = AudioTrackPlayback { regions: vec![fading], ..Default::default() };
    // Halfway into the fade-in: 0.5^2 with power 2.
    assert!((level_at(&playback, 0.5) - 0.25).abs() < 1e-4, "{}", level_at(&playback, 0.5));
    assert!((level_at(&playback, 2.0) - 1.0).abs() < 1e-6, "full between the fades");
    // Three quarters of the way through the fade-out: 0.25^0.5.
    assert!((level_at(&playback, 3.75) - 0.5).abs() < 1e-4, "{}", level_at(&playback, 3.75));
}

#[test]
fn a_crossfade_keeps_one_recording_at_full_level_across_the_cut() {
    // A cut through one constant recording, crossfaded over a beat before
    // and half a beat after the cut: the sum never dips or bumps.
    let pcm = ones();
    let head = region(0.0, 4.0, 0.0, pcm.clone());
    let mut tail = region(4.0, 8.0, 4.0 * SAMPLES_PER_BEAT, pcm);
    tail.xfade_pre = SAMPLES_PER_BEAT;
    tail.xfade_post = SAMPLES_PER_BEAT / 2.0;
    let playback = AudioTrackPlayback { regions: vec![head, tail], ..Default::default() };
    for step in 0..=24 {
        let beat = 2.75 + step as f64 * 0.0625;
        let level = level_at(&playback, beat);
        assert!((level - 1.0).abs() < 1e-4, "beat {beat}: {level}");
    }
}

#[test]
fn a_crossfade_hands_one_source_to_the_other() {
    // The head plays +1, the tail -1, so the mix says how far along it is.
    let minus = Arc::new(SourcePcm { samples: vec![-1.0; 2 * 480_000].into(), sample_rate: 48_000 });
    let head = region(0.0, 4.0, 0.0, ones());
    let mut tail = region(4.0, 8.0, SAMPLES_PER_BEAT, minus);
    tail.xfade_pre = SAMPLES_PER_BEAT;
    let playback = AudioTrackPlayback { regions: vec![head, tail], ..Default::default() };
    assert!((level_at(&playback, 2.9) - 1.0).abs() < 1e-6, "before the window only the head plays");
    assert!(level_at(&playback, 3.5).abs() < 1e-4, "equal gain at the middle: 1 - 1 = 0");
    assert!((level_at(&playback, 3.999) + 1.0).abs() < 1e-3, "the tail has taken over by the cut");
    assert!((level_at(&playback, 4.0) + 1.0).abs() < 1e-6, "no declick dip at a crossfaded start");
}

/// A stereo ring holding `frames` frames: left is the frame number, right
/// its negative.
fn input_ring(frames: usize, block: usize) -> crate::audio_input::InputRing {
    let ring = crate::audio_input::InputRing::new(2, 48_000);
    let mut from = 0;
    while from < frames {
        let take = block.min(frames - from);
        let samples: Vec<f32> = (from..from + take).flat_map(|n| [n as f32, -(n as f32)]).collect();
        ring.write(&samples, None);
        from += take;
    }
    ring
}

#[test]
fn the_monitor_trails_the_device_by_the_rings_margin_and_ramps_in() {
    let ring = input_ring(4_096, 256);
    let mut state = player();
    let (mut left, mut right) = (vec![1.0f32; 128], vec![1.0f32; 128]);
    // Left from channel 0, right from channel 1.
    mix_monitor(&mut state, &ring, 1 << 16, &mut left, &mut right);
    let margin = ring.monitor_margin();
    assert_eq!(margin, 256 + 32);
    // After the block the cursor sits one margin behind the newest frame.
    assert_eq!(state.monitor_cursor, 4_096 - margin);
    let first = (4_096 - margin - 128) as f32;
    // Added to what the regions played, under a short ramp.
    assert!((left[0] - (1.0 + first / 64.0)).abs() < 1e-3, "{}", left[0]);
    assert_eq!(left[127], 1.0 + first + 127.0);
    assert_eq!(right[127], 1.0 - (first + 127.0));
    // The next block carries on from the cursor, at full level.
    ring.write(&vec![0.5; 256], None);
    let (mut left, mut right) = (vec![0.0f32; 128], vec![0.0f32; 128]);
    mix_monitor(&mut state, &ring, 1 << 16, &mut left, &mut right);
    assert_eq!(left[0], first + 128.0);
    assert_eq!(ring.underruns(), 0);
}

#[test]
fn a_stalled_input_is_silence_until_the_monitor_rejoins_it() {
    let ring = input_ring(2_048, 256);
    let mut state = player();
    let block = || (vec![0.0f32; 512], vec![0.0f32; 512]);
    let (mut left, mut right) = block();
    mix_monitor(&mut state, &ring, 0, &mut left, &mut right);
    assert!(left[511] != 0.0);
    // The device delivers nothing: the ring cannot cover the next block.
    let (mut left, mut right) = block();
    mix_monitor(&mut state, &ring, 0, &mut left, &mut right);
    assert!(left.iter().all(|sample| *sample == 0.0), "no stale audio is replayed");
    assert_eq!(ring.underruns(), 1);
    // It comes back: the monitor rejoins a margin behind it, ramping in.
    for _ in 0..16 {
        ring.write(&vec![1.0; 256 * 2], None);
    }
    let (mut left, mut right) = block();
    mix_monitor(&mut state, &ring, 0, &mut left, &mut right);
    assert!(left[0] < 0.1 && left[511] == 1.0);
    // No ring: nothing is added, and the cursor is forgotten.
    let (mut left, mut right) = block();
    mix_monitor(&mut state, std::ptr::null(), 0, &mut left, &mut right);
    assert!(left.iter().all(|sample| *sample == 0.0));
    assert!(state.monitor_seen.is_null());
}

#[test]
fn a_slot_monitors_what_it_is_pointed_at_and_stops_when_cleared() {
    let rendered = Box::leak(Box::new(AtomicU64::new(0)));
    let mut players = AudioTrackPlayers::default();
    players.rendered = Some(rendered as *const AtomicU64);
    players.slots.push(Box::new(lock_slot()));
    let ring = Arc::new(input_ring(64, 64));
    players.set_monitor(0, Some((&ring, 3, 4)));
    players.set_monitor(0, Some((&ring, 1, 1)));
    assert_eq!(players.monitor_rings.len(), 1, "a ring is kept once");
    assert_eq!(players.slots[0].monitor_ring.load(Ordering::Acquire) as *const _, Arc::as_ptr(&ring));
    assert_eq!(players.slots[0].monitor_channels.load(Ordering::Relaxed), 1 | 1 << 16);
    players.set_monitor(0, None);
    assert!(players.slots[0].monitor_ring.load(Ordering::Acquire).is_null());
    players.set_monitor(0, Some((&ring, 0, 0)));
    players.clear(0);
    assert!(players.slots[0].monitor_ring.load(Ordering::Acquire).is_null());
}

#[test]
fn reversed_region_reads_backwards_and_folds_loops_cleanly() {
    let pcm = ramp_pcm(1000, 48_000);
    // One-shot reversed over frames [0, 1000): anchor is 999.0.
    let mut rev = region(0.0, 1.0, 0.0, Arc::clone(&pcm));
    rev.reversed = true;
    rev.reverse_anchor = 999.0;
    let playback = AudioTrackPlayback { regions: vec![rev], ..Default::default() };
    let mut player = player();
    // 100 host frames past start (past 64-frame declick): reads frame 899, 898, 897, 896.
    let beat = 100.0 / SAMPLES_PER_BEAT;
    let (left, right) = render(&mut player, &playback, Some(mapping(beat)), 0, 4);
    for (n, (l, r)) in left.iter().zip(&right).enumerate() {
        let expected = 899.0 - n as f32;
        assert!((l - expected).abs() < 1e-3 && (r + expected).abs() < 1e-3, "frame {n}: {l} {r}");
    }

    // Reversed looping over [100, 110): length 10, anchor 109.
    let mut rev_loop = region(0.0, 1.0, 100.0, pcm);
    rev_loop.reversed = true;
    rev_loop.loop_window = Some((100.0, 110.0));
    rev_loop.reverse_anchor = 109.0;
    let playback = AudioTrackPlayback { regions: vec![rev_loop], ..Default::default() };
    let mut player = self::player();
    // 100 host frames in: 100 = 10 full loops -> back at 109, 108, 107, ..., 100, 109!
    let (left, _) = render(&mut player, &playback, Some(mapping(100.0 / SAMPLES_PER_BEAT)), 0, 12);
    let expected = [109.0, 108.0, 107.0, 106.0, 105.0, 104.0, 103.0, 102.0, 101.0, 100.0, 109.0, 108.0];
    for (n, (&got, &want)) in left.iter().zip(&expected).enumerate() {
        assert!((got - want).abs() < 1e-3, "loop frame {n}: got {got}, want {want}");
    }
}

#[test]
fn polarity_invert_and_channel_modes_transform_stereo_output() {
    // Stereo source where L = +0.8, R = -0.2.
    let samples: Box<[f32]> = (0..1024).flat_map(|_| [0.8_f32, -0.2_f32]).collect();
    let pcm = Arc::new(SourcePcm { samples, sample_rate: 48_000 });
    let eval = |mode: ChannelMode, invert: bool| {
        let mut r = region(0.0, 1.0, 0.0, Arc::clone(&pcm));
        r.channel_mode = mode;
        r.polarity_invert = invert;
        let playback = AudioTrackPlayback { regions: vec![r], ..Default::default() };
        let mut player = player();
        let (l, r) = render(&mut player, &playback, Some(mapping(100.0 / SAMPLES_PER_BEAT)), 0, 1);
        (l[0], r[0])
    };
    assert_eq!(eval(ChannelMode::Stereo, false), (0.8, -0.2));
    assert_eq!(eval(ChannelMode::Stereo, true), (-0.8, 0.2));
    let (ml, mr) = eval(ChannelMode::Mono, false);
    assert!((ml - 0.3).abs() < 1e-6 && (mr - 0.3).abs() < 1e-6);
    assert_eq!(eval(ChannelMode::Left, false), (0.8, 0.8));
    assert_eq!(eval(ChannelMode::Right, false), (-0.2, -0.2));
    assert_eq!(eval(ChannelMode::Swap, false), (-0.2, 0.8));
}

#[test]
fn repitch_warp_locks_source_beats_to_project_tempo() {
    // 48 kHz sample at 60 BPM = 48,000 source frames per sample beat.
    // Playing in a 120 BPM project (24,000 host frames/beat) must consume 2 source
    // frames per host frame so beat 1.0 lands on frame 48,000 regardless of project BPM.
    let pcm = ramp_pcm(120_000, 48_000);
    let mut r = region(0.0, 2.0, 0.0, pcm);
    r.repitch_frames_per_beat = Some(48_000.0);
    let playback = AudioTrackPlayback { regions: vec![r], ..Default::default() };
    let mut player = player();
    let (left, _) = render(&mut player, &playback, Some(mapping(1.0)), 0, 4);
    for (n, &got) in left.iter().enumerate() {
        let want = 48_000.0 + (n as f32) * 2.0;
        assert!((got - want).abs() < 1e-2, "frame {n}: got {got}, want {want}");
    }
}

#[test]
fn beats_warp_preserves_pitch_across_tempo_stretch_and_reverses_cleanly() {
    // 48 kHz sample at 120 BPM (24,000 frames per beat), stretched to 240 BPM
    // (2x faster timeline: 12,000 host frames per project beat).
    // Preserve 1/4 beat = 24,000 source frames per segment.
    // Within a segment, voice must advance by 1.0 source frame per host frame (pitch unchanged),
    // NOT 2.0! And at beat 1.0 (host frame 12,000), it must jump to segment 2 (frame 24,000).
    let pcm = ramp_pcm(96_000, 48_000);
    let mut r = region(0.0, 4.0, 0.0, Arc::clone(&pcm));
    r.id = 42;
    r.beats_warp = Some(BeatsWarpConfig {
        sample_bpm: 120.0,
        anchor_frame: 0.0,
        preserve: warp_grid::PRESERVE_1_4,
        fill: crate::instruments::beats_warp::FILL_LOOP,
        decay: 0.0,
        voice_step: 1.0,
        start_pos: 0.0,
        bounds: (0.0, 96_000.0),
        mirror_sum: 95_999.0,
        onsets: Arc::from([]),
        config_tag: 1,
    });
    let playback = AudioTrackPlayback { regions: vec![r], ..Default::default() };
    let mut player = player();
    // 240 BPM at 48 kHz: 12,000 host frames per beat.
    let mut fast_map = mapping(0.0);
    fast_map.beats_per_sample = 1.0 / 12_000.0;
    // Render 12,500 frames (past the first beat boundary at 12,000).
    let (left, _) = render(&mut player, &playback, Some(fast_map), 0, 12_500);
    // Mid-segment 0 (past 64-frame declick): frames 100..104 read 100, 101, 102, 103 (pitch 1.0!).
    for n in 100..104 {
        assert!(
            (left[n] - n as f32).abs() < 1e-2,
            "seg 0 frame {n}: got {}, want {n}",
            left[n]
        );
    }
    // Past the beat-1 boundary (host frame 12,000 + 200 frames, after 2.5ms = 120-frame xfade):
    // voice jumped to segment 1 (source frame 24,000) and advances at +1.0/frame -> ~24,200!
    let at_12200 = left[12_200];
    assert!(
        (at_12200 - 24_200.0).abs() < 5.0,
        "seg 1 frame 12200: got {at_12200}, want ~24200"
    );

    // Reversed + Beats warp at unity tempo: reads backwards from 95_999 down by 1 per frame.
    let mut rev = region(0.0, 4.0, 0.0, pcm);
    rev.id = 43;
    rev.reversed = true;
    rev.reverse_anchor = 95_999.0;
    rev.beats_warp = Some(BeatsWarpConfig {
        sample_bpm: 120.0,
        anchor_frame: 95_999.0,
        preserve: warp_grid::PRESERVE_1_4,
        fill: crate::instruments::beats_warp::FILL_LOOP,
        decay: 0.0,
        voice_step: 1.0,
        start_pos: 0.0,
        bounds: (0.0, 96_000.0),
        mirror_sum: 95_999.0,
        onsets: Arc::from([]),
        config_tag: 2,
    });
    let playback = AudioTrackPlayback { regions: vec![rev], ..Default::default() };
    let mut player = self::player();
    let (left, _) = render(&mut player, &playback, Some(mapping(0.0)), 0, 200);
    for n in 100..104 {
        let want = 95_999.0 - n as f32;
        assert!(
            (left[n] - want).abs() < 1e-2,
            "reversed beats frame {n}: got {}, want {want}",
            left[n]
        );
    }
}

/// Bar 1 at 120 BPM, bar 2 stretched to 80 (36 000 frames a beat).
fn two_tempo_map(rate: f64, loop_beats: Option<(f64, f64)>) -> RegionWarpMap {
    RegionWarpMap {
        markers: Arc::from([
            WarpMarker { frame: 0.0, beat: 0.0 },
            WarpMarker { frame: 96_000.0, beat: 4.0 },
            WarpMarker { frame: 240_000.0, beat: 8.0 },
        ]),
        source_rate: 48_000.0,
        sample_bpm: 120.0,
        rate,
        start_beat: 0.0,
        loop_beats,
    }
}

#[test]
fn a_repitched_region_reads_where_its_warp_markers_put_each_beat() {
    let pcm = ramp_pcm(400_000, 48_000);
    let mut warped = region(0.0, 12.0, 0.0, pcm);
    warped.repitch_frames_per_beat = Some(24_000.0);
    warped.warp_map = Some(two_tempo_map(1.0, None));
    let playback = AudioTrackPlayback { regions: vec![warped], ..Default::default() };
    let mut player = player();
    let (left, _) = render(&mut player, &playback, Some(mapping(6.0)), 0, 2);
    // Beat 6 is frame 168 000, and bar 2 reads 1.5 source frames a frame.
    assert!((left[0] - 168_000.0).abs() < 1e-1, "{}", left[0]);
    assert!((left[1] - 168_001.5).abs() < 1e-1, "{}", left[1]);
    let mut player = self::player();
    let (left, _) = render(&mut player, &playback, Some(mapping(2.0)), 0, 1);
    assert!((left[0] - 48_000.0).abs() < 1e-1, "bar 1 at 24 000 a beat: {}", left[0]);
}

#[test]
fn a_looping_warped_region_wraps_in_map_beats() {
    let pcm = ramp_pcm(400_000, 48_000);
    let mut warped = region(0.0, 32.0, 0.0, pcm);
    warped.repitch_frames_per_beat = Some(24_000.0);
    warped.loop_window = Some((0.0, 240_000.0));
    warped.warp_map = Some(two_tempo_map(1.0, Some((0.0, 8.0))));
    let playback = AudioTrackPlayback { regions: vec![warped], ..Default::default() };
    let mut player = player();
    let (left, _) = render(&mut player, &playback, Some(mapping(14.0)), 0, 1);
    assert!((left[0] - 168_000.0).abs() < 1e-1, "beat 14 is the loop's beat 6: {}", left[0]);
}

#[test]
fn complex_warp_preserves_pitch_across_tempo_stretch_and_transpose() {
    // 48 kHz 440 Hz stereo sine at 120 BPM played at 80 BPM (0.667x slowdown).
    // Pitch must stay at ~440 Hz; with +7 st transpose it must shift to ~659.25 Hz.
    let len = 96_000usize;
    let sr = 48_000.0_f32;
    let freq = 440.0_f32;
    let samples: Box<[f32]> = (0..len)
        .flat_map(|i| {
            let v = (std::f32::consts::TAU * freq * i as f32 / sr).sin() * 0.6;
            [v, v]
        })
        .collect();
    let pcm = Arc::new(SourcePcm { samples, sample_rate: 48_000 });

    let measure_zero_cross_hz = |buf: &[f32]| -> f32 {
        let mut crossings = 0usize;
        for w in buf.windows(2) {
            if w[0] <= 0.0 && w[1] > 0.0 {
                crossings += 1;
            }
        }
        crossings as f32 * sr / buf.len() as f32
    };

    // Stretch only (pitch 1.0, 80 BPM project on 120 BPM sample).
    let mut r = region(0.0, 4.0, 0.0, Arc::clone(&pcm));
    r.id = 91;
    r.complex_warp = Some(ComplexWarpConfig {
        sample_bpm: 120.0,
        pitch_ratio: 1.0,
        start_pos: 0.0,
        bounds: (0.0, len as f64),
        mirror_sum: (len - 1) as f64,
        config_tag: 1,
        anchor_frame: 0.0,
        preserve: crate::instruments::warp_grid::PRESERVE_TRANSIENTS,
        fill: crate::instruments::beats_warp::FILL_LOOP,
        decay: 0.0,
        voice_step: 1.0,
        formant_preserve: false,
    });
    let playback = AudioTrackPlayback { regions: vec![r], ..Default::default() };
    let mut p = player();
    let mut engines = [ComplexWarp::new(), ComplexWarp::new()];
    let mut slow_map = mapping(0.0);
    slow_map.beats_per_sample = 80.0 / (60.0 * sr as f64);
    let (left, _) = render_with_engines(&mut p, &mut engines, &playback, Some(slow_map), 0, 24_000);
    let hz = measure_zero_cross_hz(&left[4000..20_000]);
    assert!((hz - 440.0).abs() < 15.0, "complex stretch pitch drifted: {hz:.1} Hz");

    // Stretch + transpose +7 st (~659.25 Hz).
    let mut r2 = region(0.0, 4.0, 0.0, pcm);
    r2.id = 92;
    r2.complex_warp = Some(ComplexWarpConfig {
        sample_bpm: 120.0,
        pitch_ratio: 2.0_f32.powf(7.0 / 12.0),
        start_pos: 0.0,
        bounds: (0.0, len as f64),
        mirror_sum: (len - 1) as f64,
        config_tag: 2,
        anchor_frame: 0.0,
        preserve: crate::instruments::warp_grid::PRESERVE_TRANSIENTS,
        fill: crate::instruments::beats_warp::FILL_LOOP,
        decay: 0.0,
        voice_step: 1.0,
        formant_preserve: false,
    });
    let playback2 = AudioTrackPlayback { regions: vec![r2], ..Default::default() };
    let mut p2 = player();
    let mut engines2 = [ComplexWarp::new(), ComplexWarp::new()];
    let (left2, _) = render_with_engines(&mut p2, &mut engines2, &playback2, Some(slow_map), 0, 24_000);
    let hz2 = measure_zero_cross_hz(&left2[4000..20_000]);
    let expected2 = 440.0 * 2.0_f32.powf(7.0 / 12.0);
    assert!((hz2 - expected2).abs() < 20.0, "complex +7st pitch drifted: {hz2:.1} Hz vs {expected2:.1} Hz");
}
