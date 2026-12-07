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
    playback: AudioSessionPlayback,
    status: SessionStatusCell,
    rendered: u64,
    beat: f64,
    bpf: f64,
    playing: bool,
    serial: u64,
    /// What the arrangement renders under the session (a constant).
    arrangement: f32,
    out: Vec<f32>,
}

impl Rig {
    fn new() -> Self {
        Self {
            state: SessionState::new(),
            playback: AudioSessionPlayback::default(),
            status: SessionStatusCell::default(),
            rendered: 0,
            beat: 0.0,
            bpf: BPF,
            playing: false,
            serial: 0,
            arrangement: 0.0,
            out: Vec::new(),
        }
    }

    fn source(&mut self, clip: u64, pcm: Arc<SourcePcm>) {
        self.playback.sources.push(SessionSource { clip, pcm, onsets: Arc::from([]), markers: Arc::from([]), markers_key: markers_key(&[]), edit_rev: 0 });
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
            Some(&self.playback),
            clock,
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
