use sequencer::effects::space_echo::{
    space_echo_vtable, SPACE_ECHO_PARAM_AGE, SPACE_ECHO_PARAM_BASS, SPACE_ECHO_PARAM_BPM,
    SPACE_ECHO_PARAM_DRY, SPACE_ECHO_PARAM_ECHO_VOL, SPACE_ECHO_PARAM_INPUT_DB,
    SPACE_ECHO_PARAM_INTENSITY, SPACE_ECHO_PARAM_MODE, SPACE_ECHO_PARAM_RATE,
    SPACE_ECHO_PARAM_REVERB_VOL, SPACE_ECHO_PARAM_STEREO_WIDTH, SPACE_ECHO_PARAM_SYNC,
    SPACE_ECHO_PARAM_SYNC_DIV, SPACE_ECHO_PARAM_TREBLE, SPACE_ECHO_PARAM_WOW_FLUTTER,
    SPACE_ECHO_STATE_SIZE,
};
use std::os::raw::{c_int, c_void};

const SR: usize = 48_000;
const BLOCK: usize = 256;

struct SpaceEchoHarness {
    state: Vec<f32>,
}

impl SpaceEchoHarness {
    fn new() -> Self {
        let mut state = vec![0.0f32; SPACE_ECHO_STATE_SIZE];
        let vtable = space_echo_vtable();
        unsafe {
            (vtable.init.unwrap())(
                state.as_mut_ptr().cast::<c_void>(),
                SR as c_int,
                BLOCK as c_int,
                std::ptr::null(),
            );
        }
        Self { state }
    }

    fn set(&mut self, param: u64, value: f32) {
        self.state[param as usize] = value;
    }

    fn render(&mut self, left: &[f32], right: &[f32]) -> (Vec<f32>, Vec<f32>) {
        assert_eq!(left.len(), right.len());
        let vtable = space_echo_vtable();
        let process = vtable.process.unwrap();
        let mut out_l = Vec::with_capacity(left.len());
        let mut out_r = Vec::with_capacity(right.len());
        let mut zeros = vec![0.0f32; BLOCK];
        let mut blk_out_l = vec![0.0f32; BLOCK];
        let mut blk_out_r = vec![0.0f32; BLOCK];

        for (cl, cr) in left.chunks(BLOCK).zip(right.chunks(BLOCK)) {
            let n = cl.len();
            let mut in_l = cl.to_vec();
            let mut in_r = cr.to_vec();
            let inputs = [
                in_l.as_mut_ptr(),
                in_r.as_mut_ptr(),
                zeros.as_mut_ptr(),
                zeros.as_mut_ptr(),
                zeros.as_mut_ptr(),
                zeros.as_mut_ptr(),
            ];
            let outputs = [blk_out_l.as_mut_ptr(), blk_out_r.as_mut_ptr()];
            unsafe {
                process(
                    inputs.as_ptr(),
                    outputs.as_ptr(),
                    n as c_int,
                    self.state.as_mut_ptr().cast::<c_void>(),
                    std::ptr::null_mut(),
                );
            }
            out_l.extend_from_slice(&blk_out_l[..n]);
            out_r.extend_from_slice(&blk_out_r[..n]);
        }
        (out_l, out_r)
    }
}

fn rms(samples: &[f32]) -> f32 {
    (samples.iter().map(|x| x * x).sum::<f32>() / samples.len().max(1) as f32).sqrt()
}

fn mean(samples: &[f32]) -> f32 {
    samples.iter().sum::<f32>() / samples.len().max(1) as f32
}

// 2nd-order Butterworth filter for clean band-energy measurement.
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn lowpass(freq: f32) -> Self {
        let omega = std::f32::consts::TAU * freq / SR as f32;
        let sin = omega.sin();
        let cos = omega.cos();
        let alpha = sin * std::f32::consts::FRAC_1_SQRT_2;
        let a0 = 1.0 + alpha;
        Self {
            b0: (1.0 - cos) * 0.5 / a0,
            b1: (1.0 - cos) / a0,
            b2: (1.0 - cos) * 0.5 / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn highpass(freq: f32) -> Self {
        let omega = std::f32::consts::TAU * freq / SR as f32;
        let sin = omega.sin();
        let cos = omega.cos();
        let alpha = sin * std::f32::consts::FRAC_1_SQRT_2;
        let a0 = 1.0 + alpha;
        Self {
            b0: (1.0 + cos) * 0.5 / a0,
            b1: -(1.0 + cos) / a0,
            b2: (1.0 + cos) * 0.5 / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

fn low_band_rms(samples: &[f32], cutoff: f32) -> f32 {
    let mut lp1 = Biquad::lowpass(cutoff);
    let mut lp2 = Biquad::lowpass(cutoff);
    let out: Vec<f32> = samples.iter().map(|&x| lp2.process(lp1.process(x))).collect();
    rms(&out[out.len() / 4..])
}

fn high_band_rms(samples: &[f32], cutoff: f32) -> f32 {
    let mut hp1 = Biquad::highpass(cutoff);
    let mut hp2 = Biquad::highpass(cutoff);
    let out: Vec<f32> = samples.iter().map(|&x| hp2.process(hp1.process(x))).collect();
    rms(&out[out.len() / 4..])
}

fn band_rms(samples: &[f32], lo: f32, hi: f32) -> f32 {
    let mut hp = Biquad::highpass(lo);
    let mut lp = Biquad::lowpass(hi);
    let out: Vec<f32> = samples.iter().map(|&x| lp.process(hp.process(x))).collect();
    rms(&out[out.len() / 4..])
}

fn tone_mag(samples: &[f32], freq: f32) -> f32 {
    let mut re = 0.0f64;
    let mut im = 0.0f64;
    let w = std::f64::consts::TAU * freq as f64 / SR as f64;
    for (i, &x) in samples.iter().enumerate() {
        let a = w * i as f64;
        re += x as f64 * a.cos();
        im += x as f64 * a.sin();
    }
    ((re * re + im * im).sqrt() * 2.0 / samples.len().max(1) as f64) as f32
}

#[test]
fn full_intensity_self_oscillation_lives_in_midrange_not_sub_bass() {
    // Test single-head, 2-head, and all-3-head modes with a bass-heavy
    // excitation (strong 55 Hz sub + 110 Hz bass + midrange harmonics) at max
    // intensity. Every mode should bloom into warm midrange vibes without low
    // end taking over or high end turning shrill.
    for mode in [1.0f32, 3.0, 5.0] {
        let mut fx = SpaceEchoHarness::new();
        fx.set(SPACE_ECHO_PARAM_MODE, mode);
        fx.set(SPACE_ECHO_PARAM_INTENSITY, 1.0);
        fx.set(SPACE_ECHO_PARAM_DRY, 0.0);
        fx.set(SPACE_ECHO_PARAM_ECHO_VOL, 0.8);
        fx.set(SPACE_ECHO_PARAM_STEREO_WIDTH, 0.0);

        let burst_len = SR / 10; // 100 ms bass-heavy excitation
        let burst: Vec<f32> = (0..burst_len)
            .map(|i| {
                let t = i as f32 / SR as f32;
                let env = (1.0 - i as f32 / burst_len as f32).powi(2);
                env * (0.60 * (std::f32::consts::TAU * 55.0 * t).sin()
                    + 0.35 * (std::f32::consts::TAU * 110.0 * t).sin()
                    + 0.25 * (std::f32::consts::TAU * 440.0 * t).sin()
                    + 0.20 * (std::f32::consts::TAU * 1100.0 * t).sin())
            })
            .collect();
        let _ = fx.render(&burst, &burst);

        let silence = vec![0.0f32; SR * 10];
        let (out_l, _) = fx.render(&silence, &silence);

        let peak = out_l.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak.is_finite() && peak < 2.5, "mode {mode}: runaway peak {peak}");

        // Inspect sustained self-oscillation over seconds 6..10.
        let tail = &out_l[SR * 6..];
        let dc = mean(tail).abs();
        let sub_rms = low_band_rms(tail, 120.0);
        let mid_rms = band_rms(tail, 200.0, 2500.0);
        let high_rms = high_band_rms(tail, 4000.0);

        assert!(dc < 0.01, "mode {mode}: DC drift in self-oscillation: {dc}");
        assert!(
            mid_rms > 0.05,
            "mode {mode}: self-oscillation died out (mid_rms={mid_rms})"
        );
        assert!(
            mid_rms > sub_rms * 4.0,
            "mode {mode}: low end dominated self-oscillation (sub={sub_rms}, mid={mid_rms})"
        );
        assert!(
            mid_rms > high_rms * 2.5,
            "mode {mode}: high end became shrill in self-oscillation (high={high_rms}, mid={mid_rms})"
        );
    }
}

#[test]
fn bass_and_treble_sit_post_feedback_and_never_trigger_runaway() {
    // At intensity = 0.80 (below unity), even maxed Bass (+8 dB) and Treble
    // (+8 dB) must still decay cleanly rather than throwing the loop into
    // low-end self-oscillation.
    let mut fx = SpaceEchoHarness::new();
    fx.set(SPACE_ECHO_PARAM_MODE, 1.0);
    fx.set(SPACE_ECHO_PARAM_INTENSITY, 0.80);
    fx.set(SPACE_ECHO_PARAM_BASS, 1.0);
    fx.set(SPACE_ECHO_PARAM_TREBLE, 1.0);
    fx.set(SPACE_ECHO_PARAM_DRY, 0.0);
    fx.set(SPACE_ECHO_PARAM_AGE, 0.0);
    fx.set(SPACE_ECHO_PARAM_WOW_FLUTTER, 0.0);
    fx.set(SPACE_ECHO_PARAM_STEREO_WIDTH, 0.0);

    let burst: Vec<f32> = (0..4800)
        .map(|i| {
            let t = i as f32 / SR as f32;
            0.5 * (std::f32::consts::TAU * 60.0 * t).sin()
                + 0.4 * (std::f32::consts::TAU * 500.0 * t).sin()
        })
        .collect();
    let _ = fx.render(&burst, &burst);

    let silence = vec![0.0f32; SR * 5];
    let (out_l, _) = fx.render(&silence, &silence);
    let tail_rms = rms(&out_l[SR * 4..]);
    assert!(
        tail_rms < 0.02,
        "maxed bass/treble should not cause feedback runaway below unity: tail_rms={tail_rms}"
    );

    // And Bass still audibly shapes the echo output (early repeats with full
    // low-end content AND sustained full-intensity tail) while staying bounded.
    let run_bass = |bass: f32| {
        let mut fx = SpaceEchoHarness::new();
        fx.set(SPACE_ECHO_PARAM_MODE, 1.0);
        fx.set(SPACE_ECHO_PARAM_INTENSITY, 1.0);
        fx.set(SPACE_ECHO_PARAM_BASS, bass);
        fx.set(SPACE_ECHO_PARAM_DRY, 0.0);
        fx.set(SPACE_ECHO_PARAM_AGE, 0.2);
        fx.set(SPACE_ECHO_PARAM_STEREO_WIDTH, 0.0);
        let _ = fx.render(&burst, &burst);
        let (out_l, _) = fx.render(&vec![0.0f32; SR * 6], &vec![0.0f32; SR * 6]);
        let peak = out_l.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak < 3.0, "bass={bass} caused runaway peak={peak}");
        let early_low = low_band_rms(&out_l[..SR], 250.0);
        let tail_low = low_band_rms(&out_l[SR * 4..], 350.0);
        (early_low, tail_low)
    };
    let (early_cut, tail_cut) = run_bass(-1.0);
    let (early_boost, tail_boost) = run_bass(1.0);
    assert!(
        early_boost > early_cut * 3.0,
        "bass knob should strongly shape early echoes: cut={early_cut} boost={early_boost}"
    );
    assert!(
        tail_boost > tail_cut * 1.4,
        "bass knob should shape the self-oscillation output: cut={tail_cut} boost={tail_boost}"
    );

    // Also verify all-head modes still decay cleanly at intensity = 0.80 with
    // zero wow/flutter (exact comb alignment worst case).
    for mode in [0.0f32, 3.0, 5.0] {
        let mut fx = SpaceEchoHarness::new();
        fx.set(SPACE_ECHO_PARAM_MODE, mode);
        fx.set(SPACE_ECHO_PARAM_INTENSITY, 0.80);
        fx.set(SPACE_ECHO_PARAM_DRY, 0.0);
        fx.set(SPACE_ECHO_PARAM_AGE, 0.0);
        fx.set(SPACE_ECHO_PARAM_WOW_FLUTTER, 0.0);
        fx.set(SPACE_ECHO_PARAM_STEREO_WIDTH, 0.0);
        let _ = fx.render(&burst, &burst);
        let (out_l, _) = fx.render(&vec![0.0f32; SR * 4], &vec![0.0f32; SR * 4]);
        let tail = rms(&out_l[SR * 3..]);
        assert!(
            tail < 0.05,
            "mode {mode} should decay cleanly at intensity 0.80: tail_rms={tail}"
        );
    }
}

#[test]
fn first_echo_keeps_warm_lows_while_later_repeats_tighten() {
    let mut fx = SpaceEchoHarness::new();
    fx.set(SPACE_ECHO_PARAM_MODE, 0.0); // head 1 only (69 ms at nominal speed)
    fx.set(SPACE_ECHO_PARAM_INTENSITY, 0.72);
    fx.set(SPACE_ECHO_PARAM_DRY, 0.0);
    fx.set(SPACE_ECHO_PARAM_AGE, 0.0);
    fx.set(SPACE_ECHO_PARAM_WOW_FLUTTER, 0.0);
    fx.set(SPACE_ECHO_PARAM_STEREO_WIDTH, 0.0);
    // Nominal speed = 1.0 in the exponential map (MIN_SPEED=0.406, MAX_SPEED=1.38).
    let nominal_rate = (1.0f32 / 0.406).ln() / (1.38f32 / 0.406).ln();
    fx.set(SPACE_ECHO_PARAM_RATE, nominal_rate);

    // Let smoothers settle on silence before feeding the test burst.
    let settle = vec![0.0f32; SR];
    let _ = fx.render(&settle, &settle);

    let burst_len = (0.040 * SR as f32) as usize; // 40 ms burst (< 69 ms head delay)
    let mut input = vec![0.0f32; SR];
    for i in 0..burst_len {
        let t = i as f32 / SR as f32;
        let win = 0.5 * (1.0 - (std::f32::consts::TAU * i as f32 / burst_len as f32).cos());
        input[i] = win
            * 0.35
            * ((std::f32::consts::TAU * 85.0 * t).sin()
                + (std::f32::consts::TAU * 700.0 * t).sin());
    }
    let (out_l, _) = fx.render(&input, &input);

    let window_ratio = |repeat_idx: usize| {
        let start = (repeat_idx as f32 * 0.069 * SR as f32) as usize;
        let seg = &out_l[start..start + burst_len];
        tone_mag(seg, 85.0) / tone_mag(seg, 700.0).max(1e-9)
    };
    let r1 = window_ratio(1);
    let r5 = window_ratio(5);

    assert!(
        r1 > 0.55,
        "1st echo should retain warm 85 Hz body, got ratio={r1}"
    );
    assert!(
        r5 < r1 * 0.45,
        "later repeats should tighten low end vs mids: 1st={r1}, 5th={r5}"
    );
}

#[test]
fn long_synced_division_preserves_midrange_bandwidth() {
    let mut fx = SpaceEchoHarness::new();
    fx.set(SPACE_ECHO_PARAM_MODE, 0.0); // head 1 only
    fx.set(SPACE_ECHO_PARAM_SYNC, 1.0);
    fx.set(SPACE_ECHO_PARAM_SYNC_DIV, 9.0); // 1/2 note @ 60 BPM = 2000 ms
    fx.set(SPACE_ECHO_PARAM_BPM, 60.0);
    fx.set(SPACE_ECHO_PARAM_INTENSITY, 0.0);
    fx.set(SPACE_ECHO_PARAM_DRY, 0.0);
    fx.set(SPACE_ECHO_PARAM_AGE, 0.0);
    fx.set(SPACE_ECHO_PARAM_WOW_FLUTTER, 0.0);
    fx.set(SPACE_ECHO_PARAM_STEREO_WIDTH, 0.0);

    // Let motor smoother reach synced speed.
    let _ = fx.render(&vec![0.0f32; SR * 2], &vec![0.0f32; SR * 2]);

    let burst_len = SR / 10;
    let mut input = vec![0.0f32; SR * 3];
    for i in 0..burst_len {
        let t = i as f32 / SR as f32;
        input[i] = 0.4 * (std::f32::consts::TAU * 1000.0 * t).sin();
    }
    let (out_l, _) = fx.render(&input, &input);

    // Echo arrives around 2.0 s.
    let echo_seg = &out_l[SR * 2 - 2000..SR * 2 + burst_len + 2000];
    let echo_rms = rms(echo_seg);
    assert!(
        echo_rms > 0.06,
        "long synced echo lost 1 kHz midrange (loss_lp unclamped?): echo_rms={echo_rms}"
    );
}

#[test]
fn extreme_drive_and_max_intensity_stay_bounded_and_clean() {
    let mut fx = SpaceEchoHarness::new();
    fx.set(SPACE_ECHO_PARAM_MODE, 5.0); // all 3 heads
    fx.set(SPACE_ECHO_PARAM_INTENSITY, 1.0);
    fx.set(SPACE_ECHO_PARAM_INPUT_DB, 24.0);
    fx.set(SPACE_ECHO_PARAM_BASS, 1.0);
    fx.set(SPACE_ECHO_PARAM_TREBLE, 1.0);
    fx.set(SPACE_ECHO_PARAM_AGE, 1.0);
    fx.set(SPACE_ECHO_PARAM_WOW_FLUTTER, 1.0);
    fx.set(SPACE_ECHO_PARAM_ECHO_VOL, 1.5);
    fx.set(SPACE_ECHO_PARAM_REVERB_VOL, 1.5);
    fx.set(SPACE_ECHO_PARAM_DRY, 0.0);

    let drive: Vec<f32> = (0..SR)
        .map(|i| {
            let t = i as f32 / SR as f32;
            0.9 * (std::f32::consts::TAU * 55.0 * t).sin()
                + 0.7 * (std::f32::consts::TAU * 330.0 * t).sin()
        })
        .collect();
    let (out_l, out_r) = fx.render(&drive, &drive);
    let (tail_l, tail_r) = fx.render(&vec![0.0f32; SR * 3], &vec![0.0f32; SR * 3]);

    for &v in out_l.iter().chain(&out_r).chain(&tail_l).chain(&tail_r) {
        assert!(v.is_finite() && v.abs() < 12.0, "unstable sample: {v}");
    }
    assert!(
        mean(&tail_l[SR..]).abs() < 0.02,
        "DC buildup under extreme drive: {}",
        mean(&tail_l[SR..])
    );
}

#[test]
fn splice_thump_remains_audible_and_periodic_with_age() {
    // Same physics check as space_echo::tests::splice_thump_is_periodic_with_age:
    // the 25 Hz in-loop DC block and 65 Hz playback HPF must scrub sub-bass
    // buildup without erasing the periodic 5.4 s tape-splice thump.
    let mut fx = SpaceEchoHarness::new();
    fx.set(SPACE_ECHO_PARAM_MODE, 0.0);
    fx.set(SPACE_ECHO_PARAM_AGE, 1.0);
    fx.set(SPACE_ECHO_PARAM_WOW_FLUTTER, 0.0);
    fx.set(SPACE_ECHO_PARAM_INTENSITY, 0.0);
    fx.set(SPACE_ECHO_PARAM_DRY, 0.0);
    fx.set(SPACE_ECHO_PARAM_ECHO_VOL, 1.5);
    fx.set(SPACE_ECHO_PARAM_STEREO_WIDTH, 0.0);
    let nominal_rate = (1.0f32 / 0.406).ln() / (1.38f32 / 0.406).ln();
    fx.set(SPACE_ECHO_PARAM_RATE, nominal_rate);

    let silence = vec![0.0f32; SR * 12];
    let (out_l, _) = fx.render(&silence, &silence);

    let mut lp = Biquad::lowpass(120.0);
    let coef = 1.0 - (-std::f32::consts::TAU * 30.0 / SR as f32).exp();
    let mut env = 0.0f32;
    let envelope: Vec<f32> = out_l
        .iter()
        .map(|&x| {
            let y = lp.process(x);
            env += coef * (y.abs() - env);
            env
        })
        .collect();

    let argmax_in = |from_s: f32, to_s: f32| {
        let a = (from_s * SR as f32) as usize;
        let b = (to_s * SR as f32) as usize;
        let (idx, peak) = envelope[a..b]
            .iter()
            .enumerate()
            .max_by(|x, y| x.1.total_cmp(y.1))
            .unwrap();
        (a + idx, *peak)
    };
    let (first, first_peak) = argmax_in(4.0, 7.0);
    let (second, second_peak) = argmax_in(9.4, 12.0);
    let noise_floor = envelope[SR * 2..SR * 4]
        .iter()
        .cloned()
        .fold(0.0f32, f32::max);
    let period_s = (second - first) as f32 / SR as f32;
    assert!(
        first_peak > noise_floor * 1.5 && second_peak > noise_floor * 1.5,
        "thumps ({first_peak}, {second_peak}) should clear hiss floor {noise_floor}"
    );
    assert!(
        (period_s - 5.4).abs() < 0.3,
        "splice period {period_s} s, expected ~5.4 s"
    );
}

#[test]
fn stereo_width_preserves_panning_and_mono_sum_with_equal_power_scaling() {
    let run = |width: f32| {
        let mut fx = SpaceEchoHarness::new();
        fx.set(SPACE_ECHO_PARAM_MODE, 3.0); // heads 1+2
        fx.set(SPACE_ECHO_PARAM_INTENSITY, 0.0);
        fx.set(SPACE_ECHO_PARAM_DRY, 0.0);
        fx.set(SPACE_ECHO_PARAM_AGE, 0.0);
        fx.set(SPACE_ECHO_PARAM_WOW_FLUTTER, 0.0);
        fx.set(SPACE_ECHO_PARAM_STEREO_WIDTH, width);
        let nominal_rate = (1.0f32 / 0.406).ln() / (1.38f32 / 0.406).ln();
        fx.set(SPACE_ECHO_PARAM_RATE, nominal_rate);
        let _ = fx.render(&vec![0.0f32; SR], &vec![0.0f32; SR]);
        let mut imp = vec![0.0f32; SR / 2];
        imp[0] = 1.0;
        fx.render(&imp, &imp)
    };
    let (nl, nr) = run(0.0);
    let (wl, wr) = run(1.0);
    for i in 0..nl.len() {
        assert!(
            (nl[i] - nr[i]).abs() < 1e-6,
            "zero width diverged at {i}: {} vs {}",
            nl[i],
            nr[i]
        );
        let mid_n = 0.5 * (nl[i] + nr[i]);
        let mid_w = 0.5 * (wl[i] + wr[i]);
        assert!((mid_n - mid_w).abs() < 1e-5, "mono sum diverged at {i}");
    }
    let peak_near = |samples: &[f32], ms: f32| {
        let c = (ms * 0.001 * SR as f32) as usize;
        samples[c - 200..c + 200]
            .iter()
            .fold(0.0f32, |m, x| m.max(x.abs()))
    };
    let (l1, r1) = (peak_near(&wl, 69.0), peak_near(&wr, 69.0));
    let (l2, r2) = (peak_near(&wl, 138.0), peak_near(&wr, 138.0));
    assert!(l1 > 3.0 * r1, "head 1 should lean left: L={l1} R={r1}");
    assert!(r2 > 3.0 * l2, "head 2 should lean right: L={l2} R={r2}");
}

