//! Shimmer reverb tank: modulated diffuse figure-eight network with a dual-head
//! Hann-windowed granular pitch shifter inside the feedback path.
//!
//! Designed for zero audio-thread allocations: all delay lines are pre-allocated
//! on the control thread sized for up to 96 kHz sample rate.

use std::f32::consts::{PI, TAU};

const DATTORRO_FS: f32 = 29_761.0;

#[inline(always)]
fn flush(x: f32) -> f32 {
    if x.abs() < 1.0e-18 || !x.is_finite() {
        0.0
    } else {
        x
    }
}

#[inline(always)]
fn soft_limit(x: f32) -> f32 {
    // Smooth saturation well above nominal operating range (±2.5) so infinite
    // shimmer feedback never explodes or hard-clips.
    if x.abs() <= 1.5 {
        x
    } else {
        1.5 * (x / 1.5).tanh()
    }
}

#[inline(always)]
fn one_pole_coef(cutoff_hz: f32, fs: f32) -> f32 {
    (1.0 - (-TAU * cutoff_hz / fs.max(1.0)).exp()).clamp(0.0, 1.0)
}

/// Simple power-of-two fractional delay line.
struct DelayLine {
    buf: Vec<f32>,
    mask: usize,
    wpos: usize,
}

impl DelayLine {
    fn new(min_cap: usize) -> Self {
        let cap = min_cap.next_power_of_two().max(64);
        Self {
            buf: vec![0.0; cap],
            mask: cap - 1,
            wpos: 0,
        }
    }

    fn clear(&mut self) {
        self.buf.fill(0.0);
        self.wpos = 0;
    }

    #[inline(always)]
    fn write(&mut self, value: f32) {
        self.buf[self.wpos] = flush(value);
        self.wpos = (self.wpos + 1) & self.mask;
    }

    #[inline(always)]
    fn read_frac(&self, delay: f32) -> f32 {
        let max_d = (self.buf.len() - 3) as f32;
        let d = delay.clamp(1.0, max_d);
        let di = d as usize;
        let frac = d - di as f32;
        let i0 = self.wpos.wrapping_sub(di) & self.mask;
        let i1 = i0.wrapping_sub(1) & self.mask;
        let v0 = self.buf[i0];
        let v1 = self.buf[i1];
        v0 + (v1 - v0) * frac
    }

    #[inline(always)]
    fn allpass(&mut self, x: f32, g: f32, delay: f32) -> f32 {
        let d = self.read_frac(delay);
        let u = soft_limit(x + g * d);
        self.write(u);
        d - g * u
    }
}

/// Dual-head Hann-windowed granular pitch shifter for one channel.
struct GranularPitchShifter {
    line: DelayLine,
    phase: f32,
    grain_samples: f32,
}

impl GranularPitchShifter {
    fn new(sample_rate: f32) -> Self {
        // ~68 ms grain window: long enough for smooth low-mid pitch tracking,
        // short enough for responsive shimmer build-up.
        let grain_samples = (0.068 * sample_rate.max(8_000.0)).clamp(512.0, 8192.0);
        let cap = (grain_samples as usize * 2 + 256).next_power_of_two();
        Self {
            line: DelayLine::new(cap),
            phase: 0.0,
            grain_samples,
        }
    }

    fn clear(&mut self) {
        self.line.clear();
        self.phase = 0.0;
    }

    #[inline(always)]
    fn process(&mut self, x: f32, semitones: f32) -> f32 {
        self.line.write(x);
        if semitones.abs() < 1e-3 {
            return x;
        }
        let ratio = 2.0_f32.powf(semitones.clamp(-24.0, 24.0) / 12.0);
        // Delay moves at (1 - ratio) samples per sample.
        let delta = (1.0 - ratio) / self.grain_samples;
        self.phase = (self.phase + delta).rem_euclid(1.0);

        let p0 = self.phase;
        let p1 = (self.phase + 0.5).rem_euclid(1.0);

        // Hann windows 180 deg out of phase sum identically to 1.0.
        let w0 = 0.5 * (1.0 - (TAU * p0).cos());
        let w1 = 0.5 * (1.0 - (TAU * p1).cos());

        let d0 = 2.0 + p0 * self.grain_samples;
        let d1 = 2.0 + p1 * self.grain_samples;

        let s0 = self.line.read_frac(d0);
        let s1 = self.line.read_frac(d1);
        s0 * w0 + s1 * w1
    }
}

pub struct ShimmerParams {
    pub decay_g: f32,
    pub diffusion: f32,
    pub scale: f32,
    pub damp_coef: f32,
    pub mod_excursion: f32,
    pub mod_inc: f32,
    pub pitch_semitones: f32,
    pub shimmer_amount: f32,
    pub freeze_mix: f32, // 0 = normal, 1 = fully frozen
    pub in_gain: f32,    // 1 = normal / freeze-in, 0 = gated during freeze
}

pub struct ShimmerTank {
    // 4 series input diffusers
    in_diff: [DelayLine; 4],
    // Figure-eight diffuse tank (L and R halves)
    ap_l1: DelayLine,
    del_l1: DelayLine,
    ap_l2: DelayLine,
    del_l2: DelayLine,
    ap_r1: DelayLine,
    del_r1: DelayLine,
    ap_r2: DelayLine,
    del_r2: DelayLine,
    // Dual-head pitch shifters in the feedback return
    shift_l: GranularPitchShifter,
    shift_r: GranularPitchShifter,
    // Damping LP + DC blocker states
    damp_l: f32,
    damp_r: f32,
    dc_x_l: f32,
    dc_y_l: f32,
    dc_x_r: f32,
    dc_y_r: f32,
    lfo_phase: f32,
}

// Base lengths @ 29,761 Hz (mutually prime, spacious shimmer voicing)
const IN_DIFF_LENS: [f32; 4] = [173.0, 241.0, 389.0, 521.0];
const AP_L1_LEN: f32 = 757.0;
const DEL_L1_LEN: f32 = 4637.0;
const AP_L2_LEN: f32 = 1931.0;
const DEL_L2_LEN: f32 = 3851.0;
const AP_R1_LEN: f32 = 971.0;
const DEL_R1_LEN: f32 = 4391.0;
const AP_R2_LEN: f32 = 2593.0;
const DEL_R2_LEN: f32 = 3307.0;

impl ShimmerTank {
    pub fn new(sample_rate: f32) -> Self {
        let max_scale = (sample_rate.max(44_100.0) / DATTORRO_FS) * 2.2;
        let cap = |base: f32| -> usize { (base * max_scale) as usize + 512 };
        Self {
            in_diff: [
                DelayLine::new(cap(IN_DIFF_LENS[0])),
                DelayLine::new(cap(IN_DIFF_LENS[1])),
                DelayLine::new(cap(IN_DIFF_LENS[2])),
                DelayLine::new(cap(IN_DIFF_LENS[3])),
            ],
            ap_l1: DelayLine::new(cap(AP_L1_LEN)),
            del_l1: DelayLine::new(cap(DEL_L1_LEN)),
            ap_l2: DelayLine::new(cap(AP_L2_LEN)),
            del_l2: DelayLine::new(cap(DEL_L2_LEN)),
            ap_r1: DelayLine::new(cap(AP_R1_LEN)),
            del_r1: DelayLine::new(cap(DEL_R1_LEN)),
            ap_r2: DelayLine::new(cap(AP_R2_LEN)),
            del_r2: DelayLine::new(cap(DEL_R2_LEN)),
            shift_l: GranularPitchShifter::new(sample_rate),
            shift_r: GranularPitchShifter::new(sample_rate),
            damp_l: 0.0,
            damp_r: 0.0,
            dc_x_l: 0.0,
            dc_y_l: 0.0,
            dc_x_r: 0.0,
            dc_y_r: 0.0,
            lfo_phase: 0.0,
        }
    }

    pub fn clear(&mut self) {
        for d in &mut self.in_diff {
            d.clear();
        }
        self.ap_l1.clear();
        self.del_l1.clear();
        self.ap_l2.clear();
        self.del_l2.clear();
        self.ap_r1.clear();
        self.del_r1.clear();
        self.ap_r2.clear();
        self.del_r2.clear();
        self.shift_l.clear();
        self.shift_r.clear();
        self.damp_l = 0.0;
        self.damp_r = 0.0;
        self.dc_x_l = 0.0;
        self.dc_y_l = 0.0;
        self.dc_x_r = 0.0;
        self.dc_y_r = 0.0;
        self.lfo_phase = 0.0;
    }

    #[inline(always)]
    pub fn process_sample(&mut self, in_l: f32, in_r: f32, p: &ShimmerParams) -> (f32, f32) {
        let mono_in = 0.5 * (in_l + in_r) * p.in_gain;

        // 4 series input diffusers
        let in_g = (0.3 + 0.42 * p.diffusion).clamp(0.15, 0.72);
        let mut x = mono_in;
        for (i, d) in self.in_diff.iter_mut().enumerate() {
            x = d.allpass(x, in_g, IN_DIFF_LENS[i] * p.scale);
        }

        // Quadrature LFO for tank modulation
        self.lfo_phase += p.mod_inc;
        if self.lfo_phase >= 1.0 {
            self.lfo_phase -= 1.0;
        }
        let ph = self.lfo_phase * TAU;
        let mod_l = ph.sin() * p.mod_excursion;
        let mod_r = (ph + PI * 0.5).sin() * p.mod_excursion;

        // Effective feedback gain & damping (freeze latches unity feedback & flat damping).
        let eff_decay = p.decay_g + p.freeze_mix * (0.9998 - p.decay_g);
        let eff_damp = p.damp_coef + p.freeze_mix * (1.0 - p.damp_coef);
        let shimmer = p.shimmer_amount.clamp(0.0, 1.0) * (1.0 - 0.85 * p.freeze_mix);

        // Read cross-coupled feedback from opposite halves
        let fb_from_r = self.del_r2.read_frac(DEL_R2_LEN * p.scale);
        let fb_from_l = self.del_l2.read_frac(DEL_L2_LEN * p.scale);

        // Pitch-shift feedback taps and blend by shimmer amount
        let shifted_l = self.shift_l.process(fb_from_r, p.pitch_semitones);
        let shifted_r = self.shift_r.process(fb_from_l, p.pitch_semitones);

        let ret_l = fb_from_r * (1.0 - shimmer) + shifted_l * shimmer;
        let ret_r = fb_from_l * (1.0 - shimmer) + shifted_r * shimmer;

        // DC block in feedback path
        let dc_l = ret_l - self.dc_x_l + 0.995 * self.dc_y_l;
        self.dc_x_l = ret_l;
        self.dc_y_l = flush(dc_l);
        let dc_r = ret_r - self.dc_x_r + 0.995 * self.dc_y_r;
        self.dc_x_r = ret_r;
        self.dc_y_r = flush(dc_r);

        let ap1_g = (0.45 + 0.25 * p.diffusion).clamp(0.2, 0.72);
        let ap2_g = (0.35 + 0.22 * p.diffusion).clamp(0.15, 0.62);

        // Left half of figure-eight tank
        let l_in = soft_limit(x + eff_decay * dc_l);
        let l1 = self.ap_l1.allpass(l_in, -ap1_g, AP_L1_LEN * p.scale + mod_l);
        self.del_l1.write(l1);
        let l_del1 = self.del_l1.read_frac(DEL_L1_LEN * p.scale);
        self.damp_l = flush(self.damp_l + eff_damp * (l_del1 - self.damp_l));
        let l2 = self.ap_l2.allpass(self.damp_l, ap2_g, AP_L2_LEN * p.scale);
        self.del_l2.write(l2);

        // Right half of figure-eight tank
        let r_in = soft_limit(x + eff_decay * dc_r);
        let r1 = self.ap_r1.allpass(r_in, -ap1_g, AP_R1_LEN * p.scale + mod_r);
        self.del_r1.write(r1);
        let r_del1 = self.del_r1.read_frac(DEL_R1_LEN * p.scale);
        self.damp_r = flush(self.damp_r + eff_damp * (r_del1 - self.damp_r));
        let r2 = self.ap_r2.allpass(self.damp_r, ap2_g, AP_R2_LEN * p.scale);
        self.del_r2.write(r2);

        // Rich stereo output taps
        let sc = p.scale;
        let out_l = 0.32
            * (self.del_r1.read_frac(311.0 * sc)
                + self.del_r1.read_frac(2879.0 * sc)
                - self.ap_r2.read_frac(1789.0 * sc)
                + self.del_r2.read_frac(2017.0 * sc)
                - self.del_l1.read_frac(1993.0 * sc)
                - self.del_l2.read_frac(1103.0 * sc));
        let out_r = 0.32
            * (self.del_l1.read_frac(379.0 * sc)
                + self.del_l1.read_frac(3547.0 * sc)
                - self.ap_l2.read_frac(1259.0 * sc)
                + self.del_l2.read_frac(2557.0 * sc)
                - self.del_r1.read_frac(2143.0 * sc)
                - self.del_r2.read_frac(163.0 * sc));

        (out_l, out_r)
    }

    pub fn make_params(
        sample_rate: f32,
        decay_s: f32,
        size: f32,
        damping: f32,
        mod_depth: f32,
        diffusion: f32,
        pitch_semitones: f32,
        shimmer_amount: f32,
        freeze_mix: f32,
        in_gain: f32,
    ) -> ShimmerParams {
        let fs = sample_rate.max(8_000.0);
        let size_mult = 0.35 + 1.45 * size.clamp(0.0, 1.0);
        let scale = (fs / DATTORRO_FS) * size_mult;
        // Approximate half-loop time in seconds for calibrated RT60 decay.
        let loop_samples = (DEL_L1_LEN + DEL_L2_LEN + AP_L1_LEN + AP_L2_LEN) * scale;
        let loop_s = (loop_samples / fs).max(0.01);
        let rt60 = decay_s.clamp(0.2, 60.0);
        let decay_g = 10.0_f32.powf(-3.0 * loop_s / rt60).clamp(0.05, 0.996);

        let damp_hz = 19_000.0 * (1.0 - damping.clamp(0.0, 1.0)).powi(2) + 800.0;
        let damp_coef = one_pole_coef(damp_hz, fs);
        let mod_excursion = mod_depth.clamp(0.0, 1.0) * (0.0028 * fs);
        let mod_inc = (0.35 + 0.85 * mod_depth.clamp(0.0, 1.0)) / fs;

        ShimmerParams {
            decay_g,
            diffusion: diffusion.clamp(0.0, 1.0),
            scale,
            damp_coef,
            mod_excursion,
            mod_inc,
            pitch_semitones: pitch_semitones.clamp(-24.0, 24.0),
            shimmer_amount: shimmer_amount.clamp(0.0, 1.0),
            freeze_mix: freeze_mix.clamp(0.0, 1.0),
            in_gain: in_gain.clamp(0.0, 1.0),
        }
    }
}
