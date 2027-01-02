use super::*;
use crate::instruments::warp_map::markers_key;

const HOST: f32 = 48_000.0;
/// 120 BPM at 48 kHz.
const BPF: f64 = 1.0 / 24_000.0;
const BLOCK: usize = 64;

/// Left = frame index, right = minus it: a read says where it came from.
fn ramp_pcm(frames: usize) -> Arc<SourcePcm> {
    let samples = (0..frames).flat_map(|n| [n as f32, -(n as f32)]).collect();
    Arc::new(SourcePcm { samples, sample_rate: 48_000 })
}

fn sine_pcm(frames: usize, hz: f64, phase: f64) -> Arc<SourcePcm> {
    let samples = (0..frames)
        .flat_map(|n| {
            let v = (std::f64::consts::TAU * hz * n as f64 / 48_000.0 + phase).sin() as f32 * 0.5;
            [v, v]
        })
        .collect();
    Arc::new(SourcePcm { samples, sample_rate: 48_000 })
}

fn noise_pcm(frames: usize) -> Arc<SourcePcm> {
    let mut x: u32 = 12_345;
    let samples = (0..frames)
        .flat_map(|_| {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let v = (x >> 8) as f32 / (1u32 << 24) as f32 - 0.5;
            [v, v]
        })
        .collect();
    Arc::new(SourcePcm { samples, sample_rate: 48_000 })
}

fn launch(token: u64, clip: u64) -> SessionLaunch {
    SessionLaunch { token, clip, warp: SessionWarp::Repitch, ..SessionLaunch::default() }
}

/// A node's session half driven block by block, with the callback's clock.
struct Rig {
    state: SessionState,
    engines: SessionComplexEngines,
    playback: AudioSessionPlayback,
    status: SessionStatusCell,
    rendered: u64,
    beat: f64,
    bpf: f64,
    playing: bool,
    serial: u64,
    /// What the arrangement renders under the session (a constant).
    arrangement: f32,
    /// The song transport's loop brace (song beat = render beat until it
    /// wraps); `None`: no song pass.
    song_loop: Option<(f64, f64)>,
    out: Vec<f32>,
}

impl Rig {
    fn new() -> Self {
        Self {
            state: SessionState::new(),
            engines: SessionComplexEngines::new(),
            playback: AudioSessionPlayback::default(),
            status: SessionStatusCell::default(),
            rendered: 0,
            beat: 0.0,
            bpf: BPF,
            playing: false,
            serial: 0,
            arrangement: 0.0,
            song_loop: None,
            out: Vec::new(),
        }
    }

    fn source(&mut self, clip: u64, pcm: Arc<SourcePcm>) {
        self.playback.sources.push(SessionSource {
            clip,
            pcm,
            onsets: Arc::from([]),
            markers: Arc::from([]),
            markers_key: markers_key(&[]),
            edit_rev: 0,
            live_overlay: None,
        });
    }

    fn set_markers(&mut self, markers: Arc<[WarpMarker]>) {
        self.playback.sources[0].markers_key = markers_key(&markers);
        self.playback.sources[0].markers = markers;
    }

    fn play(&mut self, at_beat: f64) {
        self.playing = true;
        self.serial += 1;
        self.beat = at_beat;
    }

    fn block(&mut self) {
        let clock = ClockReading {
            block_sample: self.rendered,
            block_beat: self.beat,
            beats_per_frame: self.bpf,
            playing: self.playing,
            play_serial: self.serial,
        };
        let mut left = vec![self.arrangement; BLOCK];
        let mut right = vec![self.arrangement; BLOCK];
        render_session(
            &mut self.state,
            &mut self.engines,
            Some(&self.playback),
            clock,
            self.song_loop.map(|window| crate::sequencer::SongRenderMapping {
                beat: self.beat,
                beats_per_sample: self.bpf,
                pass_start_sample: 0,
                end_beat: 1e9,
                anchor_beat: 0.0,
                anchor_wrapped: false,
                loop_window: Some(window),
                open_ended: false,
            }),
            self.rendered,
            HOST,
            0.0,
            Some(&self.status),
            &mut left,
            &mut right,
        );
        self.out.extend_from_slice(&left);
        self.rendered += BLOCK as u64;
        if self.playing {
            self.beat += BLOCK as f64 * self.bpf;
        }
    }

    fn run_until_beat(&mut self, beat: f64) {
        while self.beat < beat {
            self.block();
        }
    }

    fn frames(&mut self, frames: usize) {
        for _ in 0..frames.div_ceil(BLOCK) {
            self.block();
        }
    }

    /// Output index of the frame at render-timeline `beat` (Play at 0).
    fn index_at(&self, beat: f64, play_index: usize) -> usize {
        play_index + (beat / self.bpf).round() as usize
    }
}

#[test]
fn a_bar_quantized_launch_fires_on_the_bars_exact_frame() {
    let mut rig = Rig::new();
    rig.source(1, ramp_pcm(400_000));
    rig.play(0.0);
    rig.run_until_beat(5.3);
    rig.playback.launch = Some(SessionLaunch { quantize: LaunchQuantize::Bar, start_frame: 1000.0, ..launch(7, 1) });
    rig.run_until_beat(9.0);
    let status = rig.status.read();
    assert_eq!((status.applied, status.boundary_beat, status.anchor_beat, status.playing_clip), (7, 8.0, 8.0, 1));
    let bar = rig.index_at(8.0, 0);
    assert!(rig.out[..bar].iter().all(|v| *v == 0.0), "silent before the bar");
    assert!(rig.out[bar + 1] > 0.0, "sounding from the bar's frame");
    // Past the declick ramp it reads the start frame plus one per frame
    // (sample BPM 120 at 120 BPM, same rate).
    assert!((rig.out[bar + 200] - 1200.0).abs() < 1e-2, "{}", rig.out[bar + 200]);
    // The status reports where it is.
    let expected = 1000.0 + (rig.beat - 8.0) / BPF;
    assert!((status.position_frame - expected).abs() < 1.5, "{} vs {expected}", status.position_frame);
}

#[test]
fn a_launch_whose_source_arrives_late_catches_up_to_its_boundary() {
    let mut rig = Rig::new();
    rig.play(0.0);
    rig.run_until_beat(3.5);
    // Issued at 3.5 for the next bar; the source is still decoding.
    rig.playback.launch =
        Some(SessionLaunch { quantize: LaunchQuantize::Bar, issued_beat: Some(3.5), start_frame: 500.0, ..launch(2, 4) });
    rig.run_until_beat(5.25);
    assert_eq!(rig.status.read().armed, 2, "armed, waiting for its source");
    assert!(rig.out.iter().all(|v| *v == 0.0));
    let arrived = rig.out.len();
    rig.source(4, ramp_pcm(400_000));
    rig.frames(512);
    let status = rig.status.read();
    assert_eq!((status.applied, status.boundary_beat, status.anchor_beat), (2, 4.0, 4.0));
    // It plays where it would have been had it started on beat 4.
    let i = arrived + 300;
    let expected = 500.0 + (i as f64 * BPF - 4.0) / BPF;
    assert!((rig.out[i] as f64 - expected).abs() < 1e-1, "{} vs {expected}", rig.out[i]);
}

#[test]
fn stems_launched_together_start_on_one_frame_whatever_their_decode_order() {
    // Two tracks, one launch each with the same issued beat; one source
    // lands before the boundary, the other two beats after it.
    let mut a = Rig::new();
    let mut b = Rig::new();
    for rig in [&mut a, &mut b] {
        rig.play(0.0);
        rig.run_until_beat(1.2);
        rig.playback.launch =
            Some(SessionLaunch { quantize: LaunchQuantize::Bar, issued_beat: Some(1.2), start_frame: 2000.0, ..launch(9, 3) });
    }
    a.source(3, ramp_pcm(400_000));
    a.run_until_beat(6.0);
    b.run_until_beat(6.0);
    b.source(3, ramp_pcm(400_000));
    a.run_until_beat(8.0);
    b.run_until_beat(8.0);
    let (sa, sb) = (a.status.read(), b.status.read());
    assert_eq!((sa.boundary_beat, sb.boundary_beat), (4.0, 4.0));
    let end = a.out.len() - 1;
    assert!((a.out[end] - b.out[end]).abs() < 1e-3, "{} vs {}", a.out[end], b.out[end]);
    assert!((sa.position_frame - sb.position_frame).abs() < 1e-6);
}

#[test]
fn a_legato_launch_keeps_the_outgoing_clips_position() {
    let mut rig = Rig::new();
    rig.source(1, ramp_pcm(400_000));
    rig.source(2, ramp_pcm(400_000));
    rig.playback.launch = Some(launch(1, 1));
    rig.play(0.0);
    rig.run_until_beat(3.1);
    rig.playback.launch =
        Some(SessionLaunch { quantize: LaunchQuantize::Bar, legato: true, start_frame: 10_000.0, ..launch(2, 2) });
    rig.run_until_beat(5.0);
    let status = rig.status.read();
    assert_eq!((status.playing_clip, status.boundary_beat, status.anchor_beat), (2, 4.0, 0.0));
    let i = rig.index_at(4.5, 0);
    assert!((rig.out[i] as f64 - (10_000.0 + 4.5 / BPF)).abs() < 1e-1, "{}", rig.out[i]);
}

#[test]
fn play_starts_the_current_clip_from_its_start_and_stop_silences_it() {
    let mut rig = Rig::new();
    rig.source(1, ramp_pcm(400_000));
    // Launched while stopped: current for the next Play.
    rig.playback.launch = Some(SessionLaunch { start_frame: 300.0, ..launch(1, 1) });
    rig.frames(256);
    assert!(rig.out.iter().all(|v| *v == 0.0));
    let start = rig.out.len();
    rig.play(0.0);
    rig.run_until_beat(1.0);
    assert_eq!(rig.status.read().boundary_beat, 0.0);
    let first = rig.status.read();
    assert!((rig.out[start + 100] - 400.0).abs() < 1e-2, "{}", rig.out[start + 100]);
    // Stop: silent within the declick ramp.
    rig.playing = false;
    let stopped = rig.out.len();
    rig.frames(256);
    assert!(rig.out[stopped + DECLICK_FRAMES as usize + 1..].iter().all(|v| *v == 0.0));
    assert_eq!(rig.status.read().playing_clip, 0);
    // Play again: from the start again, at the new Play's first frame.
    let again = rig.out.len();
    rig.play(0.0);
    rig.run_until_beat(0.5);
    assert!((rig.out[again + 100] - 400.0).abs() < 1e-2, "{}", rig.out[again + 100]);
    // The same launch on the same beat: only the fire count says it fired
    // again (what an arrangement capture watches).
    let second = rig.status.read();
    assert_eq!((second.applied, second.boundary_beat), (first.applied, first.boundary_beat));
    assert_eq!(second.fires, first.fires + 1);
}

#[test]
fn a_session_clip_ducks_the_arrangement_and_a_stop_hands_it_back() {
    let mut rig = Rig::new();
    rig.arrangement = 0.25;
    rig.source(1, Arc::new(SourcePcm { samples: vec![0.5; 2 * 400_000].into(), sample_rate: 48_000 }));
    rig.play(0.0);
    rig.run_until_beat(0.5);
    assert!(rig.out.iter().all(|v| *v == 0.25), "the arrangement plays alone");
    rig.playback.launch = Some(SessionLaunch { quantize: LaunchQuantize::Bar, ..launch(1, 1) });
    rig.run_until_beat(5.0);
    let i = rig.index_at(4.5, 0);
    assert!((rig.out[i] - 0.5).abs() < 1e-4, "the clip alone: {}", rig.out[i]);
    rig.playback.launch = Some(SessionLaunch { quantize: LaunchQuantize::Bar, ..launch(2, 0) });
    rig.run_until_beat(9.0);
    let status = rig.status.read();
    assert_eq!((status.applied, status.playing_clip), (2, 0));
    let i = rig.index_at(8.5, 0);
    assert!((rig.out[i] - 0.25).abs() < 1e-4, "the arrangement is back: {}", rig.out[i]);
    let worst = rig.out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
    assert!(worst < 0.03, "no step at either edge: {worst}");
}

#[test]
fn a_swap_crossfades_without_a_click() {
    let mut rig = Rig::new();
    rig.source(1, sine_pcm(400_000, 220.0, 0.0));
    rig.source(2, sine_pcm(400_000, 220.0, 2.5));
    rig.playback.launch = Some(launch(1, 1));
    rig.play(0.0);
    rig.run_until_beat(1.5);
    rig.playback.launch = Some(SessionLaunch { quantize: LaunchQuantize::Quarter, ..launch(2, 2) });
    rig.run_until_beat(3.0);
    let swap = rig.index_at(2.0, 0);
    let worst = |a: usize, b: usize| rig.out[a..b].windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max);
    let steady = worst(swap - 4000, swap - 100);
    let around = worst(swap - 10, swap + 600);
    // Equal power: two correlated sines sum to at most √2 of one.
    assert!(around < 1.5 * steady, "swap step {around} vs steady {steady}");
}

#[test]
fn beats_warp_holds_the_source_in_time_over_a_long_play() {
    let mut rig = Rig::new();
    let pcm = noise_pcm(48_000 * 40);
    rig.source(1, Arc::clone(&pcm));
    rig.playback.launch = Some(SessionLaunch {
        warp: SessionWarp::Beats,
        sample_bpm: 120.0,
        preserve: 4,
        loop_window: (0.0, 0.0),
        ..launch(1, 1)
    });
    rig.play(0.0);
    rig.run_until_beat(64.0); // 32 s
    let n = 4096;
    let a = rig.out.len() - n - 10;
    let src = |i: usize| pcm.samples[2 * (i % pcm.frames())];
    let dot: f64 = (0..n).map(|k| rig.out[a + k] as f64 * src(a + k) as f64).sum();
    let e1: f64 = (0..n).map(|k| (rig.out[a + k] as f64).powi(2)).sum();
    let e2: f64 = (0..n).map(|k| (src(a + k) as f64).powi(2)).sum();
    let corr = dot / (e1 * e2).sqrt();
    assert!(corr > 0.99, "drifted: corr {corr}");
}

#[test]
fn a_clip_that_does_not_loop_ends() {
    let mut rig = Rig::new();
    rig.source(1, ramp_pcm(48_000));
    rig.playback.launch = Some(SessionLaunch { looping: false, ..launch(1, 1) });
    rig.play(0.0);
    rig.run_until_beat(3.0);
    assert_eq!(rig.status.read().playing_clip, 0, "one second of audio is two beats");
    assert_eq!(*rig.out.last().unwrap(), 0.0);
}

/// Bar 1 at the source's 120 BPM, bar 2 stretched to 80 (36 000 frames a
/// beat), then 120 again.
fn two_tempo_markers() -> Arc<[WarpMarker]> {
    Arc::from([
        WarpMarker { frame: 0.0, beat: 0.0 },
        WarpMarker { frame: 96_000.0, beat: 4.0 },
        WarpMarker { frame: 240_000.0, beat: 8.0 },
        WarpMarker { frame: 336_000.0, beat: 12.0 },
    ])
}

#[test]
fn repitch_reads_where_the_warp_markers_put_each_beat() {
    let mut rig = Rig::new();
    rig.source(1, ramp_pcm(400_000));
    rig.set_markers(two_tempo_markers());
    rig.playback.launch = Some(SessionLaunch { looping: false, ..launch(1, 1) });
    rig.play(0.0);
    rig.run_until_beat(11.0);
    let at = |beat: f64| rig.out[rig.index_at(beat, 0)];
    assert!((at(2.0) - 48_000.0).abs() < 2.0, "bar 1 at 24 000 a beat: {}", at(2.0));
    assert!((at(6.0) - 168_000.0).abs() < 2.0, "bar 2 at 36 000 a beat: {}", at(6.0));
    assert!((at(10.0) - 288_000.0).abs() < 2.0, "bar 3 back at 24 000: {}", at(10.0));
    let status = rig.status.read();
    let expected = 240_000.0 + (rig.beat - 8.0) * 24_000.0;
    assert!((status.position_frame - expected).abs() < 2.0, "{} vs {expected}", status.position_frame);
}

#[test]
fn a_looped_warped_clip_wraps_in_the_markers_beats() {
    let mut rig = Rig::new();
    rig.source(1, ramp_pcm(400_000));
    rig.set_markers(two_tempo_markers());
    // Loop bars 1-2 (frames 0..240 000 = beats 0..8).
    rig.playback.launch = Some(SessionLaunch { loop_window: (0.0, 240_000.0), ..launch(1, 1) });
    rig.play(0.0);
    rig.run_until_beat(15.0);
    let at = |beat: f64| rig.out[rig.index_at(beat, 0)];
    assert!((at(10.0) - 48_000.0).abs() < 2.0, "beat 10 is the loop's beat 2: {}", at(10.0));
    assert!((at(14.0) - 168_000.0).abs() < 2.0, "beat 14 is the loop's beat 6: {}", at(14.0));
}

#[test]
fn beats_warp_follows_the_markers_tempo_changes_in_time() {
    let mut rig = Rig::new();
    let pcm = noise_pcm(400_000);
    rig.source(1, Arc::clone(&pcm));
    rig.set_markers(two_tempo_markers());
    rig.playback.launch = Some(SessionLaunch {
        warp: SessionWarp::Beats,
        preserve: 4,
        looping: false,
        loop_window: (0.0, 0.0),
        ..launch(1, 1)
    });
    rig.play(0.0);
    rig.run_until_beat(11.0);
    // Mid bar 2 the 120 BPM transport plays 80 BPM audio: each 1/16
    // segment reads 9 000 source frames over 6 000 output frames. Where a
    // segment starts, the output is the source at the map's frame (give or
    // take the frame a segment hands off on).
    let n = 2_000;
    for (beat, frame) in [(6.0, 168_000usize), (9.0, 264_000)] {
        let out = rig.index_at(beat, 0) + 10;
        let corr = (frame + 7..=frame + 13)
            .map(|src| {
                let dot: f64 = (0..n).map(|k| rig.out[out + k] as f64 * pcm.samples[2 * (src + k)] as f64).sum();
                let e1: f64 = (0..n).map(|k| (rig.out[out + k] as f64).powi(2)).sum();
                let e2: f64 = (0..n).map(|k| (pcm.samples[2 * (src + k)] as f64).powi(2)).sum();
                dot / (e1 * e2).sqrt()
            })
            .fold(0.0, f64::max);
        assert!(corr > 0.95, "beat {beat} should read frame {frame}: corr {corr}");
    }
}

/// Moving a marker re-stretches only its two neighbouring segments: the
/// audio between two markers it does not touch plays as before (past the
/// crossfade out of the slice before them), in every mode.
#[test]
fn moving_a_marker_leaves_the_segments_it_does_not_touch_alone() {
    // A..E a bar apart (in source and beats, 44.1 kHz audio on a 48 kHz
    // host), then C moved most of the way to D.
    let marker = |frame: f64, beat: f64| WarpMarker { frame, beat };
    let even = [marker(0.0, 0.0), marker(88_200.0, 4.0), marker(176_400.0, 8.0), marker(264_600.0, 12.0), marker(352_800.0, 16.0)];
    let mut moved = even;
    moved[2].beat = 11.0;
    let pcm = {
        let p = noise_pcm(400_000);
        Arc::new(SourcePcm { samples: p.samples.clone(), sample_rate: 44_100 })
    };
    for warp in [SessionWarp::Repitch, SessionWarp::Beats] {
        for preserve in 0..=6 {
            for fill in 0..=2 {
                for looping in [false, true] {
                    let render = |markers: &[WarpMarker]| {
                        let mut rig = Rig::new();
                        rig.source(1, Arc::clone(&pcm));
                        rig.set_markers(Arc::from(markers));
                        let loop_window = if looping { (0.0, 352_800.0) } else { (0.0, 0.0) };
                        rig.playback.launch = Some(SessionLaunch { warp, preserve, fill, looping, loop_window, ..launch(1, 1) });
                        rig.play(0.0);
                        rig.run_until_beat(16.5);
                        rig
                    };
                    let (a, b) = (render(&even), render(&moved));
                    // D..E (beats 12..16), past the hand-off out of C..D.
                    let (from, to) = (a.index_at(12.25, 0), a.index_at(16.0, 0) - 64);
                    let (worst, at) = (from..to).map(|i| ((a.out[i] - b.out[i]).abs(), i)).fold((0.0f32, from), |m, x| if x.0 > m.0 { x } else { m });
                    assert!(
                        worst < 1e-3,
                        "{warp:?} preserve {preserve} fill {fill} looping {looping}: D..E differs by {worst} at beat {}",
                        at as f64 * BPF
                    );
                }
            }
        }
    }
}

/// The status reports how far the clip has got: passes through a loop
/// (counted from the loop's start, so a start inside it is part way
/// through the first) and, not looping, the part of its run behind it.
#[test]
fn the_status_counts_loop_passes_and_a_one_shots_progress() {
    let close = |a: f64, b: f64| (a - b).abs() < 0.02;
    // Two seconds at 120 BPM: a four-beat loop, launched a beat in.
    let mut rig = Rig::new();
    rig.source(1, ramp_pcm(96_000));
    rig.playback.launch = Some(SessionLaunch {
        start_frame: 24_000.0,
        ..launch(1, 1)
    });
    rig.play(0.0);
    rig.run_until_beat(1.0);
    let status = rig.status.read();
    assert!(
        close(status.progress.cycle_beats, 4.0) && status.progress.looping,
        "{status:?}"
    );
    assert!(close(status.progress.cycles, 0.5), "{status:?}");
    rig.run_until_beat(9.0);
    assert!(
        close(rig.status.read().progress.cycles, 2.5),
        "{:?}",
        rig.status.read()
    );
    // One second that does not loop: two beats, half done after one.
    let mut rig = Rig::new();
    rig.source(1, ramp_pcm(48_000));
    rig.playback.launch = Some(SessionLaunch {
        looping: false,
        ..launch(1, 1)
    });
    rig.play(0.0);
    rig.run_until_beat(1.0);
    let status = rig.status.read();
    assert!(
        close(status.progress.cycle_beats, 2.0) && close(status.progress.cycles, 0.5),
        "{status:?}"
    );
}

#[test]
fn complex_warp_session_clip_holds_pitch_across_stretch_and_crossfade() {
    let mut rig = Rig::new();
    rig.source(1, sine_pcm(96_000, 330.0, 0.0));
    rig.source(2, sine_pcm(96_000, 660.0, 0.0));
    // Launch clip 1 at 160 BPM sample tempo in a 120 BPM session (0.75x slowdown).
    rig.playback.launch = Some(SessionLaunch {
        warp: SessionWarp::Complex,
        sample_bpm: 160.0,
        looping: true,
        loop_window: (0.0, 96_000.0),
        ..launch(1, 1)
    });
    rig.play(0.0);
    rig.run_until_beat(1.0);
    // Count rising zero-crossings in steady state (frames 4000..20000 at 48 kHz).
    let seg = &rig.out[4000..20_000];
    let crossings = seg.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
    let hz = crossings as f32 * HOST / seg.len() as f32;
    assert!((hz - 330.0).abs() < 15.0, "session complex clip 1 pitch drifted: {hz:.1} Hz");

    // Swap to clip 2 (660 Hz): must crossfade cleanly without NaNs or clicks and land on 660 Hz.
    let swap_idx = rig.out.len();
    rig.playback.launch = Some(SessionLaunch {
        warp: SessionWarp::Complex,
        sample_bpm: 90.0,
        looping: true,
        loop_window: (0.0, 96_000.0),
        ..launch(2, 2)
    });
    rig.run_until_beat(2.0);
    let seg2 = &rig.out[swap_idx + 4000..swap_idx + 20_000];
    assert!(seg2.iter().all(|v| v.is_finite()), "non-finite output after complex clip swap");
    let crossings2 = seg2.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
    let hz2 = crossings2 as f32 * HOST / seg2.len() as f32;
    assert!((hz2 - 660.0).abs() < 20.0, "session complex clip 2 pitch drifted: {hz2:.1} Hz");
}

#[test]
fn sync_anchor_joins_active_play_pass_in_exact_phase_and_resets_on_next_play() {
    let pcm = ramp_pcm(96_000); // 4 beats at 120 BPM
    // Track A starts playing at beat 0 (play_serial = 1) and advances to beat 1.75.
    let mut track_a = Rig::new();
    track_a.source(1, Arc::clone(&pcm));
    track_a.playback.launch = Some(SessionLaunch {
        looping: true,
        loop_window: (0.0, 96_000.0),
        ..launch(1, 1)
    });
    track_a.play(0.0);
    track_a.run_until_beat(1.75);
    let anchor = track_a.status.read().anchor_beat;
    let serial = track_a.serial;
    let join_beat = track_a.beat;
    let join_rendered = track_a.rendered;

    // Track B is spawned brand-new mid-playback (seen_serial = 0) with sync_anchor
    // targeting Track A's play_serial and anchor_beat.
    let mut track_b = Rig::new();
    track_b.source(1, Arc::clone(&pcm));
    track_b.playback.launch = Some(SessionLaunch {
        looping: true,
        loop_window: (0.0, 96_000.0),
        sync_anchor: Some((serial, anchor)),
        ..launch(2, 1)
    });
    track_b.rendered = join_rendered;
    track_b.beat = join_beat;
    track_b.playing = true;
    track_b.serial = serial;

    // Advance both tracks together past the 128-frame declick ramp and across a loop wrap.
    let a_before = track_a.out.len();
    for _ in 0..800 {
        track_a.block();
        track_b.block();
    }
    let a_tail = &track_a.out[a_before + 256..];
    let b_tail = &track_b.out[256..];
    assert_eq!(a_tail.len(), b_tail.len());
    let max_diff = a_tail
        .iter()
        .zip(b_tail.iter())
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_diff < 1e-3,
        "newly spawned track with sync_anchor must match source phase sample-for-sample, max_diff={max_diff}"
    );
    assert!((track_b.status.read().anchor_beat - anchor).abs() < 1e-9);

    // Stop and press Play again (play_serial increments): sync_anchor from the old
    // play pass is ignored so both tracks restart together from beat 0.
    track_a.playing = false;
    track_b.playing = false;
    track_a.block();
    track_b.block();
    track_a.play(0.0);
    track_b.play(0.0);
    let a_start2 = track_a.out.len();
    let b_start2 = track_b.out.len();
    for _ in 0..200 {
        track_a.block();
        track_b.block();
    }
    let max_diff2 = track_a.out[a_start2 + 256..]
        .iter()
        .zip(track_b.out[b_start2 + 256..].iter())
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        max_diff2 < 1e-3,
        "after Stop+Play both tracks restart in phase at beat 0, max_diff={max_diff2}"
    );
    assert!((track_b.status.read().anchor_beat - 0.0).abs() < 1e-9);
}

#[test]
fn live_overlay_matches_flattened_pcm_across_all_warp_modes() {
    let frames = 48_000usize;
    let mut base_samples = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = i as f32 / 48_000.0;
        base_samples.push(0.4 * (2.0 * std::f32::consts::PI * 220.0 * t).sin());
        base_samples.push(0.4 * (2.0 * std::f32::consts::PI * 330.0 * t).sin());
    }
    let base_pcm = Arc::new(SourcePcm {
        samples: base_samples.into_boxed_slice(),
        sample_rate: 48_000,
    });

    let slice_frames = 12_000usize;
    let mut slice_samples = Vec::with_capacity(slice_frames * 2);
    for i in 0..slice_frames {
        let t = i as f32 / 48_000.0;
        slice_samples.push(0.6 * (2.0 * std::f32::consts::PI * 550.0 * t).sin());
        slice_samples.push(0.6 * (2.0 * std::f32::consts::PI * 660.0 * t).sin());
    }
    let overlay = Arc::new(SessionLiveOverlay {
        samples: Arc::from(slice_samples.into_boxed_slice()),
        at_frame: 18_000,
        nominal_frames: slice_frames,
        cut_range: Some((4_000, 14_000, 144)),
        overwrite: false,
        gain_l: 0.75,
        gain_r: 0.35,
        fade_in_frames: 144,
        fade_out_frames: 144,
    });
    let flattened = Arc::new(overlay.apply_to_pcm(&base_pcm));

    for warp in [SessionWarp::Off, SessionWarp::Repitch, SessionWarp::Beats, SessionWarp::Complex] {
        let mut rig_live = Rig::new();
        rig_live.playback.sources.push(SessionSource {
            clip: 1,
            pcm: Arc::clone(&base_pcm),
            onsets: Arc::from([]),
            markers: Arc::from([]),
            markers_key: markers_key(&[]),
            edit_rev: 0,
            live_overlay: Some(Arc::clone(&overlay)),
        });
        rig_live.playback.launch = Some(SessionLaunch {
            warp,
            sample_bpm: 120.0,
            looping: true,
            loop_window: (0.0, frames as f64),
            ..launch(1, 1)
        });

        let mut rig_flat = Rig::new();
        rig_flat.source(1, Arc::clone(&flattened));
        rig_flat.playback.launch = Some(SessionLaunch {
            warp,
            sample_bpm: 120.0,
            looping: true,
            loop_window: (0.0, frames as f64),
            ..launch(1, 1)
        });

        rig_live.play(0.0);
        rig_flat.play(0.0);
        for _ in 0..400 {
            rig_live.block();
            rig_flat.block();
        }
        let max_diff = rig_live
            .out
            .iter()
            .zip(rig_flat.out.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_diff < 1e-5,
            "SessionLiveOverlay must match flattened PCM bit-accurately in {warp:?} mode, max_diff={max_diff}"
        );
    }
}

/// Play starts a Complex clip without priming its engine in one callback
/// (eseq-my0n0): a Beats bridge sounds at once while the prime is sliced,
/// then hands over to the engine.
#[test]
fn complex_clip_on_play_bridges_while_its_engine_primes() {
    let mut rig = Rig::new();
    rig.source(1, sine_pcm(96_000, 330.0, 0.0));
    rig.playback.launch = Some(SessionLaunch {
        warp: SessionWarp::Complex,
        sample_bpm: 160.0,
        looping: true,
        loop_window: (0.0, 96_000.0),
        ..launch(1, 1)
    });
    rig.play(0.0);
    rig.block();
    assert!(matches!(rig.state.voice.complex.start, ComplexStart::Priming { .. }));
    assert!(!rig.engines.voice.is_primed(), "one block must not finish the prime");
    rig.frames(2_048);
    let early = &rig.out[256..2_048];
    assert!(early.iter().any(|v| v.abs() > 0.1), "the bridge sounds while the engine primes");
    rig.frames(4_096);
    assert_eq!(rig.state.voice.complex.start, ComplexStart::Engine);
    assert!(rig.engines.voice.is_primed());
    assert!(rig.out.iter().all(|v| v.is_finite()));
}

/// A quantized Complex launch primes during its wait and fires primed: no
/// bridge, no prime in the boundary's callback.
#[test]
fn quantized_complex_launch_fires_primed_without_bridging() {
    let mut rig = Rig::new();
    rig.source(1, sine_pcm(96_000, 330.0, 0.0));
    rig.source(2, sine_pcm(96_000, 660.0, 0.0));
    let complex = |token, clip| SessionLaunch {
        warp: SessionWarp::Complex,
        sample_bpm: 100.0,
        looping: true,
        loop_window: (0.0, 96_000.0),
        quantize: LaunchQuantize::Bar,
        ..launch(token, clip)
    };
    rig.playback.launch = Some(complex(1, 1));
    rig.play(0.0);
    rig.run_until_beat(1.0);
    rig.playback.launch = Some(complex(2, 2));
    // Up to the frame before the bar the new clip waits, primed ahead.
    rig.run_until_beat(4.0 - 2.0 * BLOCK as f64 * BPF);
    assert_eq!(rig.status.read().armed, 2);
    for _ in 0..4 {
        rig.block();
        if rig.state.voice.launch.clip == 2 {
            break;
        }
    }
    let voice = &rig.state.voice;
    assert_eq!(voice.launch.clip, 2, "the launch fired on the bar");
    assert_eq!(voice.complex.start, ComplexStart::Engine, "a primed launch does not bridge");
    assert!(rig.engines.voice.is_primed());
    let fire_idx = rig.out.len();
    rig.frames(20_000);
    let seg = &rig.out[fire_idx + 2_000..fire_idx + 18_000];
    let crossings = seg.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
    let hz = crossings as f32 * HOST / seg.len() as f32;
    assert!((hz - 660.0).abs() < 20.0, "pre-primed clip plays its pitch: {hz:.1} Hz");
}

#[test]
fn a_looping_clip_follows_the_song_transports_loop_wrap() {
    // The transport loop brace [4, 8): latched MIDI lanes wrap with the
    // song beat, so a session clip must too, not run on past it.
    let mut rig = Rig::new();
    rig.source(1, ramp_pcm(2_000_000));
    rig.playback.launch = Some(SessionLaunch { looping: true, ..launch(1, 1) });
    rig.song_loop = Some((4.0, 8.0));
    rig.play(0.0);
    rig.run_until_beat(9.0);
    // Render beat 9 is song beat 5: the clip reads where it was at beat 5.
    let at = rig.index_at(9.0, 0);
    let expected = 5.0 / BPF;
    assert!((rig.out[at] - expected as f32).abs() < 2.0, "{} vs {expected}", rig.out[at]);
    // Before the wrap it ran straight (render beat 7 = song beat 7).
    let before = rig.index_at(7.0, 0);
    assert!((rig.out[before] - (7.0 / BPF) as f32).abs() < 2.0, "{}", rig.out[before]);
    // Reported on the render timeline still: the anchor shifted by the wrap.
    let status = rig.status.read();
    assert_eq!(status.anchor_beat, 4.0);
    assert!((status.position_frame - (rig.beat - 4.0) / BPF).abs() < 1.5, "{}", status.position_frame);
    // A launch made after the wrap starts from its own start on its bar.
    rig.playback.launch = Some(SessionLaunch { quantize: LaunchQuantize::Bar, looping: true, start_frame: 100.0, ..launch(2, 1) });
    rig.run_until_beat(13.0);
    let bar = rig.index_at(12.0, 0);
    assert!((rig.out[bar + 300] - 400.0).abs() < 1e-2, "{}", rig.out[bar + 300]);
}

#[test]
fn non_looping_clip_follows_to_next_clip_on_exact_end_beat_and_chains() {
    // Two 2-beat segments (48_000 frames each at 120 BPM / 48 kHz) chained
    // via follow_clip: clip 1 -> clip 2 -> clip 1.
    let mut rig = Rig::new();
    let pcm = ramp_pcm(200_000);
    rig.source(1, Arc::clone(&pcm));
    rig.source(2, pcm);
    let clip1 = SessionLaunch {
        start_frame: 0.0,
        loop_window: (0.0, 48_000.0),
        looping: false,
        follow_clip: 2,
        ..launch(1, 1)
    };
    let clip2 = SessionLaunch {
        start_frame: 48_000.0,
        loop_window: (48_000.0, 96_000.0),
        looping: false,
        follow_clip: 1,
        ..launch(0, 2)
    };
    rig.playback.follow_clips = vec![SessionLaunch { token: 0, ..clip1 }, clip2];
    rig.playback.launch = Some(clip1);
    rig.play(0.0);

    // Beat 1.0: still in clip 1.
    rig.run_until_beat(1.0);
    assert_eq!(rig.status.read().playing_clip, 1);

    // Beat 2.5: followed seamlessly into clip 2 at exact boundary beat 2.0.
    rig.run_until_beat(2.5);
    let status = rig.status.read();
    assert_eq!(status.playing_clip, 2);
    assert_eq!(status.applied, 1, "follow keeps the external launch token");
    assert!((status.boundary_beat - 2.0).abs() < 1e-6, "boundary {}", status.boundary_beat);
    assert!((status.anchor_beat - 2.0).abs() < 1e-6, "anchor {}", status.anchor_beat);
    let at_2_5 = rig.index_at(2.5, 0);
    assert!((rig.out[at_2_5] - 60_000.0).abs() < 2.0, "clip 2 audio at beat 2.5: {}", rig.out[at_2_5]);

    // Beat 4.5: clip 2 followed back into clip 1 at exact boundary beat 4.0.
    rig.run_until_beat(4.5);
    let status = rig.status.read();
    assert_eq!(status.playing_clip, 1);
    assert!((status.boundary_beat - 4.0).abs() < 1e-6, "boundary {}", status.boundary_beat);
    assert!((status.anchor_beat - 4.0).abs() < 1e-6, "anchor {}", status.anchor_beat);
    let at_4_5 = rig.index_at(4.5, 0);
    assert!((rig.out[at_4_5] - 12_000.0).abs() < 2.0, "clip 1 audio at beat 4.5: {}", rig.out[at_4_5]);
}

#[test]
fn looping_clip_ignores_follow_until_looping_turns_off_mid_pass() {
    // Clip 1 is 2 beats (48_000 frames) with follow_clip = 2 and looping = true.
    let mut rig = Rig::new();
    let pcm = ramp_pcm(200_000);
    rig.source(1, Arc::clone(&pcm));
    rig.source(2, pcm);
    let clip1_looping = SessionLaunch {
        start_frame: 0.0,
        loop_window: (0.0, 48_000.0),
        looping: true,
        follow_clip: 2,
        ..launch(1, 1)
    };
    let clip2 = SessionLaunch {
        start_frame: 48_000.0,
        loop_window: (48_000.0, 96_000.0),
        looping: false,
        follow_clip: 1,
        ..launch(0, 2)
    };
    rig.playback.follow_clips = vec![SessionLaunch { token: 0, looping: false, ..clip1_looping }, clip2];
    rig.playback.launch = Some(clip1_looping);
    rig.play(0.0);

    // Run 2.5 passes (beat 5.0): must STILL be looping clip 1, not clip 2.
    rig.run_until_beat(5.0);
    assert_eq!(rig.status.read().playing_clip, 1);

    // Turn looping OFF in place (legato, immediate) at beat 5.0 (halfway through pass 3):
    // it must finish pass 3 (beat 5.0 -> 6.0) without jumping, then follow to clip 2 at beat 6.0!
    rig.playback.launch = Some(SessionLaunch {
        token: 2,
        quantize: LaunchQuantize::Off,
        legato: true,
        looping: false,
        ..clip1_looping
    });
    rig.run_until_beat(5.5);
    assert_eq!(rig.status.read().playing_clip, 1, "still finishing pass 3 at beat 5.5");
    let at_5_5 = rig.index_at(5.5, 0);
    assert!((rig.out[at_5_5] - 36_000.0).abs() < 20.0, "plays second half of pass 3: {}", rig.out[at_5_5]);

    rig.run_until_beat(6.5);
    let status = rig.status.read();
    assert_eq!(status.playing_clip, 2, "followed into clip 2 right when pass 3 finished");
    assert!((status.boundary_beat - 6.0).abs() < 0.01, "followed at beat 6.0, got {}", status.boundary_beat);
}

#[test]
fn clearing_narrowed_playhead_loop_continues_through_second_half_and_follows() {
    // Full segment is 4 beats [0, 96_000). Start with a narrowed playhead loop
    // on beats 1..2 [24_000, 48_000) with looping = true.
    let mut rig = Rig::new();
    let pcm = ramp_pcm(200_000);
    rig.source(1, Arc::clone(&pcm));
    rig.source(2, pcm);
    let narrowed = SessionLaunch {
        start_frame: 24_000.0,
        loop_window: (24_000.0, 48_000.0),
        looping: true,
        follow_clip: 2,
        ..launch(1, 1)
    };
    let clip2 = SessionLaunch {
        start_frame: 96_000.0,
        loop_window: (96_000.0, 144_000.0),
        looping: false,
        follow_clip: 1,
        ..launch(0, 2)
    };
    rig.playback.follow_clips = vec![
        SessionLaunch {
            token: 0,
            start_frame: 0.0,
            loop_window: (0.0, 96_000.0),
            looping: false,
            follow_clip: 2,
            ..launch(0, 1)
        },
        clip2,
    ];
    rig.playback.launch = Some(narrowed);
    rig.play(0.0);

    // Run 2.5 beats into the 1-beat narrowed loop -> currently at frame 36_000 (beat 1.5 of segment).
    rig.run_until_beat(2.5);
    assert_eq!(rig.status.read().playing_clip, 1);

    // Clear the narrowed loop back to full segment [0, 96_000) with looping = false.
    rig.playback.launch = Some(SessionLaunch {
        token: 2,
        quantize: LaunchQuantize::Off,
        legato: true,
        start_frame: 0.0,
        loop_window: (0.0, 96_000.0),
        looping: false,
        follow_clip: 2,
        ..launch(2, 1)
    });
    // 1.5 beats later (beat 4.0) we should be at frame 72_000 (the latter half of segment 1!).
    rig.run_until_beat(4.1);
    assert_eq!(rig.status.read().playing_clip, 1);
    let at_4_0 = rig.index_at(4.0, 0);
    assert!((rig.out[at_4_0] - 72_000.0).abs() < 30.0, "plays latter half of segment: {}", rig.out[at_4_0]);

    // 1.5 beats after that (beat 5.5 -> 0.5 beats past the segment's end at beat 5.0): followed to clip 2!
    rig.run_until_beat(5.5);
    assert_eq!(rig.status.read().playing_clip, 2);
    assert!((rig.status.read().boundary_beat - 5.0).abs() < 0.01, "boundary {}", rig.status.read().boundary_beat);
}

#[test]
fn complex_warped_follow_clip_primes_ahead_and_transitions_without_bridge() {
    let mut rig = Rig::new();
    rig.source(1, sine_pcm(200_000, 440.0, 0.0));
    rig.source(2, sine_pcm(200_000, 660.0, 0.0));
    let clip1 = SessionLaunch {
        warp: SessionWarp::Complex,
        start_frame: 0.0,
        loop_window: (0.0, 48_000.0), // 2 beats
        looping: false,
        follow_clip: 2,
        ..launch(1, 1)
    };
    let clip2 = SessionLaunch {
        warp: SessionWarp::Complex,
        start_frame: 0.0,
        loop_window: (0.0, 48_000.0),
        looping: false,
        follow_clip: 1,
        ..launch(0, 2)
    };
    rig.playback.follow_clips = vec![SessionLaunch { token: 0, ..clip1 }, clip2];
    rig.playback.launch = Some(clip1);
    rig.play(0.0);

    // Run up to just past the 2-beat boundary where clip 1 follows into clip 2.
    rig.run_until_beat(2.0 - 2.0 * BLOCK as f64 * BPF);
    assert_eq!(rig.status.read().playing_clip, 1);
    for _ in 0..5 {
        rig.block();
        if rig.state.voice.launch.clip == 2 {
            break;
        }
    }
    assert_eq!(rig.state.voice.launch.clip, 2, "followed into clip 2");
    assert_eq!(rig.state.voice.complex.start, ComplexStart::Engine, "follow clip pre-primed ahead without Beats bridge");
    assert!(rig.engines.voice.is_primed());
}
