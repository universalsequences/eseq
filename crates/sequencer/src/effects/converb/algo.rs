//! Algorithmic reverb engine for ConVerb: 4 selectable tanks (`Hall`, `Plate`,
//! `Galaxy`, `Shimmer`) with shared algorithmic predelay, smooth mode switching,
//! and `Freeze` (with optional input pass-through).
//!
//! All delay buffers are pre-allocated on the control thread; audio-thread
//! processing performs zero allocations.

use std::f32::consts::TAU;

use super::shimmer::ShimmerTank;

const DATTORRO_FS: f32 = 29_761.0;

pub const ALGO_HALL: usize = 0;
pub const ALGO_PLATE: usize = 1;
pub const ALGO_GALAXY: usize = 2;
pub const ALGO_SHIMMER: usize = 3;

#[inline(always)]
fn flush(x: f32) -> f32 {
    if x.abs() < 1.0e-18 || !x.is_finite() {
        0.0
    } else {
        x
    }
}

#[inline(always)]
fn clamp4(x: f32) -> f32 {
    x.clamp(-4.0, 4.0)
}

#[inline(always)]
fn one_pole_coef(cutoff_hz: f32, fs: f32) -> f32 {
    (1.0 - (-TAU * cutoff_hz / fs.max(1.0)).exp()).clamp(0.0, 1.0)
}

#[inline(always)]
fn xorshift32(state: &mut u32) -> f32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    (x as f32) * (2.0 / 4_294_967_296.0) - 1.0
}

struct Ring {
    buf: Vec<f32>,
    wpos: usize,
}

impl Ring {
    fn new(cap: usize) -> Self {
        Self {
            buf: vec![0.0; cap.max(16)],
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
        self.wpos += 1;
        if self.wpos >= self.buf.len() {
            self.wpos = 0;
        }
    }

    #[inline(always)]
    fn read_frac(&self, delay: f32) -> f32 {
        let cap = self.buf.len();
        let d = delay.clamp(1.0, (cap - 2) as f32);
        let di = d as usize;
        let frac = d - di as f32;
        let i0 = (self.wpos + cap - di) % cap;
        let i1 = if i0 == 0 { cap - 1 } else { i0 - 1 };
        let v0 = self.buf[i0];
        let v1 = self.buf[i1];
        v0 + (v1 - v0) * frac
    }

    #[inline(always)]
    fn allpass(&mut self, x: f32, g: f32, delay: f32) -> f32 {
        let d = self.read_frac(delay);
        let u = clamp4(x + g * d);
        self.write(u);
        d - g * u
    }
}

// ── Hall tank (Lexicon 224 4-section modulated loop, matching effects/reverb/hall.rs) ──

struct HallTank {
    diff: [Ring; 2],
    ap: [Ring; 8],
    del: [Ring; 4],
    walk: [f32; 4],
    walk_tgt: [f32; 4],
    damp: f32,
    lfo_phase: f32,
    rng: u32,
}

const HALL_DIFF_LENS: [f32; 2] = [131.0, 239.0];
const HALL_AP_LENS: [f32; 8] = [229.0, 411.0, 331.0, 527.0, 433.0, 359.0, 283.0, 617.0];
const HALL_DEL_LENS: [f32; 4] = [743.0, 907.0, 1123.0, 1429.0];
const HALL_AP_G: [f32; 8] = [0.62, 0.70, 0.66, 0.72, 0.60, 0.68, 0.64, 0.71];
const HALL_TAPS_L: [(usize, f32, f32); 4] = [
    (0, 601.0, 1.0),
    (1, 211.0, -1.0),
    (2, 887.0, 1.0),
    (3, 359.0, -1.0),
];
const HALL_TAPS_R: [(usize, f32, f32); 4] = [
    (0, 313.0, 1.0),
    (1, 719.0, 1.0),
    (2, 197.0, -1.0),
    (3, 1123.0, -1.0),
];

impl HallTank {
    fn new(sample_rate: f32) -> Self {
        let max_scale = (sample_rate.max(44_100.0) / DATTORRO_FS) * 2.2;
        let exc = (0.030 * sample_rate.max(44_100.0)) as usize + 128;
        Self {
            diff: [
                Ring::new((HALL_DIFF_LENS[0] * max_scale) as usize + 64),
                Ring::new((HALL_DIFF_LENS[1] * max_scale) as usize + 64),
            ],
            ap: std::array::from_fn(|i| Ring::new((HALL_AP_LENS[i] * max_scale) as usize + 64)),
            del: std::array::from_fn(|i| Ring::new((HALL_DEL_LENS[i] * max_scale) as usize + exc)),
            walk: [0.0; 4],
            walk_tgt: [0.0; 4],
            damp: 0.0,
            lfo_phase: 0.0,
            rng: 0x9e37_79b9,
        }
    }

    fn clear(&mut self) {
        for r in &mut self.diff {
            r.clear();
        }
        for r in &mut self.ap {
            r.clear();
        }
        for r in &mut self.del {
            r.clear();
        }
        self.walk = [0.0; 4];
        self.walk_tgt = [0.0; 4];
        self.damp = 0.0;
        self.lfo_phase = 0.0;
    }

    #[inline(always)]
    fn process_sample(
        &mut self,
        in_l: f32,
        in_r: f32,
        fs: f32,
        decay_s: f32,
        size: f32,
        damping: f32,
        mod_depth: f32,
        diffusion: f32,
        freeze_mix: f32,
        in_gain: f32,
    ) -> (f32, f32) {
        let scale = (fs / DATTORRO_FS) * (0.35 + 1.45 * size);
        let loop_s = ((743.0 + 907.0 + 1123.0 + 1429.0) * scale / fs).max(0.01);
        let loop_g = 10.0_f32.powf(-3.0 * loop_s / decay_s.clamp(0.2, 60.0)).clamp(0.02, 0.997);
        let eff_loop_g = loop_g + freeze_mix * (0.9999 - loop_g);
        let sect_g = eff_loop_g.powf(0.25);

        let damp_hz = 19_000.0 * (1.0 - damping).powi(2) + 800.0;
        let damp_c = one_pole_coef(damp_hz, fs);
        let eff_damp = damp_c + freeze_mix * (1.0 - damp_c);

        let exc = mod_depth * 0.018 * fs;
        let lfo_rate = 0.35 + 0.95 * mod_depth;
        let prev_q = ((self.lfo_phase * 4.0) as usize).min(3);
        self.lfo_phase += lfo_rate / fs;
        let wrapped = self.lfo_phase >= 1.0;
        if wrapped {
            self.lfo_phase -= 1.0;
        }
        let next_q = ((self.lfo_phase * 4.0) as usize).min(3);
        if next_q != prev_q || wrapped {
            self.walk_tgt[next_q] = xorshift32(&mut self.rng);
        }
        let walk_c = one_pole_coef(0.8 + 1.8 * mod_depth, fs);

        let mono_in = 0.5 * (in_l + in_r) * in_gain;
        let in_g = (0.3 + 0.42 * diffusion).clamp(0.15, 0.72);
        let mut x = self.diff[0].allpass(mono_in, in_g, HALL_DIFF_LENS[0] * scale);
        x = self.diff[1].allpass(x, in_g, HALL_DIFF_LENS[1] * scale);

        let mut sig = self.del[3].read_frac(HALL_DEL_LENS[3] * scale);
        self.damp = flush(self.damp + eff_damp * (sig - self.damp));
        sig = clamp4(x + self.damp);

        let dscale = 0.45 + 0.55 * diffusion;
        for k in 0..4 {
            self.walk[k] += walk_c * (self.walk_tgt[k] - self.walk[k]);
            let ph = (self.lfo_phase + k as f32 * 0.25) * TAU;
            let m = (0.65 * ph.sin() + 0.35 * self.walk[k]) * exc;
            let a0 = self.ap[2 * k].allpass(sig, HALL_AP_G[2 * k] * dscale, HALL_AP_LENS[2 * k] * scale);
            let a1 = self.ap[2 * k + 1].allpass(
                a0,
                HALL_AP_G[2 * k + 1] * dscale,
                HALL_AP_LENS[2 * k + 1] * scale,
            );
            let base = HALL_DEL_LENS[k] * scale;
            let d = (base + m).clamp(1.0, (self.del[k].buf.len() - 2) as f32);
            self.del[k].write(a1 * sect_g);
            sig = self.del[k].read_frac(d);
        }

        let mut out_l = 0.0f32;
        let mut out_r = 0.0f32;
        for &(idx, tap, sign) in &HALL_TAPS_L {
            out_l += sign * self.del[idx].read_frac(tap * scale);
        }
        for &(idx, tap, sign) in &HALL_TAPS_R {
            out_r += sign * self.del[idx].read_frac(tap * scale);
        }
        (out_l * 0.35, out_r * 0.35)
    }
}

// ── Plate tank (Dattorro figure-eight, matching effects/reverb/plate.rs) ──

struct PlateTank {
    diff: [Ring; 4],
    ap_l1: Ring,
    del_l1: Ring,
    ap_l2: Ring,
    del_l2: Ring,
    ap_r1: Ring,
    del_r1: Ring,
    ap_r2: Ring,
    del_r2: Ring,
    damp_l: f32,
    damp_r: f32,
    walk_l: f32,
    walk_tgt_l: f32,
    walk_r: f32,
    walk_tgt_r: f32,
    lfo_phase: f32,
    rng: u32,
}

const P_DIFF: [f32; 4] = [142.0, 107.0, 379.0, 277.0];
const P_AP_L1: f32 = 672.0;
const P_DEL_L1: f32 = 4453.0;
const P_AP_L2: f32 = 1800.0;
const P_DEL_L2: f32 = 3720.0;
const P_AP_R1: f32 = 908.0;
const P_DEL_R1: f32 = 4217.0;
const P_AP_R2: f32 = 2656.0;
const P_DEL_R2: f32 = 3163.0;

impl PlateTank {
    fn new(sample_rate: f32) -> Self {
        let max_scale = (sample_rate.max(44_100.0) / DATTORRO_FS) * 2.2;
        let cap = |base: f32| -> usize { (base * max_scale) as usize + 512 };
        Self {
            diff: std::array::from_fn(|i| Ring::new(cap(P_DIFF[i]))),
            ap_l1: Ring::new(cap(P_AP_L1)),
            del_l1: Ring::new(cap(P_DEL_L1)),
            ap_l2: Ring::new(cap(P_AP_L2)),
            del_l2: Ring::new(cap(P_DEL_L2)),
            ap_r1: Ring::new(cap(P_AP_R1)),
            del_r1: Ring::new(cap(P_DEL_R1)),
            ap_r2: Ring::new(cap(P_AP_R2)),
            del_r2: Ring::new(cap(P_DEL_R2)),
            damp_l: 0.0,
            damp_r: 0.0,
            walk_l: 0.0,
            walk_tgt_l: 0.0,
            walk_r: 0.0,
            walk_tgt_r: 0.0,
            lfo_phase: 0.0,
            rng: 0x243f_6a88,
        }
    }

    fn clear(&mut self) {
        for r in &mut self.diff {
            r.clear();
        }
        self.ap_l1.clear();
        self.del_l1.clear();
        self.ap_l2.clear();
        self.del_l2.clear();
        self.ap_r1.clear();
        self.del_r1.clear();
        self.ap_r2.clear();
        self.del_r2.clear();
        self.damp_l = 0.0;
        self.damp_r = 0.0;
        self.walk_l = 0.0;
        self.walk_tgt_l = 0.0;
        self.walk_r = 0.0;
        self.walk_tgt_r = 0.0;
        self.lfo_phase = 0.0;
    }

    #[inline(always)]
    fn process_sample(
        &mut self,
        in_l: f32,
        in_r: f32,
        fs: f32,
        decay_s: f32,
        size: f32,
        damping: f32,
        mod_depth: f32,
        diffusion: f32,
        freeze_mix: f32,
        in_gain: f32,
    ) -> (f32, f32) {
        let scale = (fs / DATTORRO_FS) * (0.35 + 1.45 * size);
        let loop_s = ((P_DEL_L1 + P_DEL_L2 + P_AP_L1 + P_AP_L2) * scale / fs).max(0.01);
        let decay_g = 10.0_f32.powf(-3.0 * loop_s / decay_s.clamp(0.2, 60.0)).clamp(0.05, 0.996);
        let eff_decay = decay_g + freeze_mix * (0.9999 - decay_g);

        let damp_hz = 19_000.0 * (1.0 - damping).powi(2) + 800.0;
        let damp_c = one_pole_coef(damp_hz, fs);
        let eff_damp = damp_c + freeze_mix * (1.0 - damp_c);

        self.lfo_phase += (0.4 + 0.9 * mod_depth) / fs;
        if self.lfo_phase >= 1.0 {
            self.lfo_phase -= 1.0;
            self.walk_tgt_l = xorshift32(&mut self.rng);
            self.walk_tgt_r = xorshift32(&mut self.rng);
        }
        let walk_c = one_pole_coef(1.0 + 1.5 * mod_depth, fs);
        self.walk_l += walk_c * (self.walk_tgt_l - self.walk_l);
        self.walk_r += walk_c * (self.walk_tgt_r - self.walk_r);
        let exc = mod_depth * 0.0028 * fs;
        let ph = self.lfo_phase * TAU;
        let mod_l = (0.75 * ph.sin() + 0.25 * self.walk_l) * exc;
        let mod_r = (0.75 * ph.cos() + 0.25 * self.walk_r) * exc;

        let mono_in = 0.5 * (in_l + in_r) * in_gain;
        let in_g1 = (0.45 + 0.30 * diffusion).clamp(0.2, 0.75);
        let in_g2 = (0.38 + 0.25 * diffusion).clamp(0.2, 0.63);
        let mut x = self.diff[0].allpass(mono_in, in_g1, P_DIFF[0] * scale);
        x = self.diff[1].allpass(x, in_g1, P_DIFF[1] * scale);
        x = self.diff[2].allpass(x, in_g2, P_DIFF[2] * scale);
        x = self.diff[3].allpass(x, in_g2, P_DIFF[3] * scale);

        let fb_r = self.del_r2.read_frac(P_DEL_R2 * scale);
        let fb_l = self.del_l2.read_frac(P_DEL_L2 * scale);

        let ap1_g = (0.45 + 0.25 * diffusion).clamp(0.2, 0.70);
        let ap2_g = (0.35 + 0.15 * diffusion).clamp(0.15, 0.50);

        // Left half
        let l0 = clamp4(x + eff_decay * fb_r);
        let l1 = self.ap_l1.allpass(l0, -ap1_g, P_AP_L1 * scale + mod_l);
        self.del_l1.write(l1);
        let ld1 = self.del_l1.read_frac(P_DEL_L1 * scale);
        self.damp_l = flush(self.damp_l + eff_damp * (ld1 - self.damp_l));
        let l2 = self.ap_l2.allpass(self.damp_l, ap2_g, P_AP_L2 * scale);
        self.del_l2.write(l2);

        // Right half
        let r0 = clamp4(x + eff_decay * fb_l);
        let r1 = self.ap_r1.allpass(r0, -ap1_g, P_AP_R1 * scale + mod_r);
        self.del_r1.write(r1);
        let rd1 = self.del_r1.read_frac(P_DEL_R1 * scale);
        self.damp_r = flush(self.damp_r + eff_damp * (rd1 - self.damp_r));
        let r2 = self.ap_r2.allpass(self.damp_r, ap2_g, P_AP_R2 * scale);
        self.del_r2.write(r2);

        let out_l = 0.28
            * (self.del_r1.read_frac(266.0 * scale)
                + self.del_r1.read_frac(2974.0 * scale)
                - self.ap_r2.read_frac(1913.0 * scale)
                + self.del_r2.read_frac(1996.0 * scale)
                - self.del_l1.read_frac(1990.0 * scale)
                - self.ap_l2.read_frac(187.0 * scale)
                - self.del_l2.read_frac(1066.0 * scale));
        let out_r = 0.28
            * (self.del_l1.read_frac(353.0 * scale)
                + self.del_l1.read_frac(3627.0 * scale)
                - self.ap_l2.read_frac(1228.0 * scale)
                + self.del_l2.read_frac(2673.0 * scale)
                - self.del_r1.read_frac(2111.0 * scale)
                - self.ap_r2.read_frac(335.0 * scale)
                - self.del_r2.read_frac(121.0 * scale));

        (out_l, out_r)
    }
}

// ── Galaxy tank (Airwindows Galactic Householder 4×4 matrix FDN) ──

struct GalaxyTank {
    banks: [[Ring; 4]; 3], // 3 cascaded 4-channel Householder stages (stereo interleaved -> L/R pairs)
    banks_r: [[Ring; 4]; 3],
    fb_l: [f32; 4],
    fb_r: [f32; 4],
    damp_l: [f32; 4],
    damp_r: [f32; 4],
    vib_phase: f32,
}

const GALAXY_LENS: [[f32; 4]; 3] = [
    [4801.0, 2909.0, 1153.0, 461.0],
    [7607.0, 4217.0, 2269.0, 1597.0],
    [3407.0, 1823.0, 859.0, 331.0],
];

impl GalaxyTank {
    fn new(sample_rate: f32) -> Self {
        let max_scale = (sample_rate.max(44_100.0) / 44_100.0) * 1.6;
        let make = |bank: usize| -> [Ring; 4] {
            std::array::from_fn(|i| Ring::new((GALAXY_LENS[bank][i] * max_scale) as usize + 256))
        };
        Self {
            banks: [make(0), make(1), make(2)],
            banks_r: [make(0), make(1), make(2)],
            fb_l: [0.0; 4],
            fb_r: [0.0; 4],
            damp_l: [0.0; 4],
            damp_r: [0.0; 4],
            vib_phase: 0.0,
        }
    }

    fn clear(&mut self) {
        for b in &mut self.banks {
            for r in b {
                r.clear();
            }
        }
        for b in &mut self.banks_r {
            for r in b {
                r.clear();
            }
        }
        self.fb_l = [0.0; 4];
        self.fb_r = [0.0; 4];
        self.damp_l = [0.0; 4];
        self.damp_r = [0.0; 4];
        self.vib_phase = 0.0;
    }

    #[inline(always)]
    fn householder(v: [f32; 4]) -> [f32; 4] {
        let s = 0.5 * (v[0] + v[1] + v[2] + v[3]);
        [v[0] - s, v[1] - s, v[2] - s, v[3] - s]
    }

    #[inline(always)]
    fn process_sample(
        &mut self,
        in_l: f32,
        in_r: f32,
        fs: f32,
        decay_s: f32,
        size: f32,
        damping: f32,
        mod_depth: f32,
        diffusion: f32,
        freeze_mix: f32,
        in_gain: f32,
    ) -> (f32, f32) {
        let scale = (fs / 44_100.0) * (0.25 + 1.15 * size);
        let loop_s = ((4801.0 + 7607.0 + 3407.0) * 0.5 * scale / fs).max(0.02);
        let regen = 10.0_f32.powf(-3.0 * loop_s / decay_s.clamp(0.2, 60.0)).clamp(0.05, 0.996);
        let eff_regen = regen + freeze_mix * (0.9999 - regen);

        let damp_hz = 19_000.0 * (1.0 - damping).powi(2) + 700.0;
        let damp_c = one_pole_coef(damp_hz, fs);
        let eff_damp = damp_c + freeze_mix * (1.0 - damp_c);

        self.vib_phase += (0.25 + 1.1 * mod_depth) / fs;
        if self.vib_phase >= 1.0 {
            self.vib_phase -= 1.0;
        }
        let vib = (self.vib_phase * TAU).sin() * mod_depth * 0.0022 * fs;
        let diff_gain = 0.5 + 0.5 * diffusion;

        let xl = in_l * in_gain * 0.5;
        let xr = in_r * in_gain * 0.5;

        // Stage 0: inject input + feedback
        let mut vl = [0.0f32; 4];
        let mut vr = [0.0f32; 4];
        for i in 0..4 {
            let mod_off = if i % 2 == 0 { vib } else { -vib };
            let dl = GALAXY_LENS[0][i] * scale + mod_off;
            let dr = GALAXY_LENS[0][i] * scale - mod_off;
            self.banks[0][i].write(clamp4(xl + self.fb_l[i] * eff_regen));
            self.banks_r[0][i].write(clamp4(xr + self.fb_r[i] * eff_regen));
            vl[i] = self.banks[0][i].read_frac(dl);
            vr[i] = self.banks_r[0][i].read_frac(dr);
        }
        let hl = Self::householder(vl);
        let hr = Self::householder(vr);
        for i in 0..4 {
            vl[i] = vl[i] * (1.0 - diff_gain) + hl[i] * diff_gain;
            vr[i] = vr[i] * (1.0 - diff_gain) + hr[i] * diff_gain;
        }

        // Stage 1
        for i in 0..4 {
            self.banks[1][i].write(vl[i]);
            self.banks_r[1][i].write(vr[i]);
            vl[i] = self.banks[1][i].read_frac(GALAXY_LENS[1][i] * scale);
            vr[i] = self.banks_r[1][i].read_frac(GALAXY_LENS[1][i] * scale);
        }
        vl = Self::householder(vl);
        vr = Self::householder(vr);

        // Stage 2 + per-lane damping
        for i in 0..4 {
            self.damp_l[i] = flush(self.damp_l[i] + eff_damp * (vl[i] - self.damp_l[i]));
            self.damp_r[i] = flush(self.damp_r[i] + eff_damp * (vr[i] - self.damp_r[i]));
            self.banks[2][i].write(self.damp_l[i]);
            self.banks_r[2][i].write(self.damp_r[i]);
            vl[i] = self.banks[2][i].read_frac(GALAXY_LENS[2][i] * scale);
            vr[i] = self.banks_r[2][i].read_frac(GALAXY_LENS[2][i] * scale);
        }
        // Cross-couple L/R feedback slightly for rich stereo image
        let next_l = Self::householder(vl);
        let next_r = Self::householder(vr);
        for i in 0..4 {
            self.fb_l[i] = 0.85 * next_l[i] + 0.15 * next_r[i];
            self.fb_r[i] = 0.85 * next_r[i] + 0.15 * next_l[i];
        }

        let out_l = 0.25 * (vl[0] - vl[1] + vl[2] - vl[3]);
        let out_r = 0.25 * (vr[0] + vr[1] - vr[2] - vr[3]);
        (out_l, out_r)
    }
}

/// Parameters passed per block into [`AlgoEngine`].
#[derive(Clone, Copy)]
pub struct AlgoParams {
    pub mode: usize,
    pub decay_s: f32,
    pub size: f32,
    pub damping: f32,
    pub mod_depth: f32,
    pub diffusion: f32,
    pub algo_delay_ms: f32,
    pub freeze: bool,
    pub freeze_in: bool,
    pub shimmer_pitch: f32,
    pub shimmer_amount: f32,
}

/// Unified 4-mode algorithmic reverb engine with smooth mode switching and Freeze.
pub struct AlgoEngine {
    sample_rate: f32,
    predelay_l: Ring,
    predelay_r: Ring,
    sm_predelay: f32,
    sm_size: f32,
    sm_freeze: f32,
    sm_in_gain: f32,

    active_mode: Option<usize>,
    mode_fade: f32,

    hall: HallTank,
    plate: PlateTank,
    galaxy: GalaxyTank,
    shimmer: ShimmerTank,
}

impl AlgoEngine {
    pub fn new(sample_rate: f32) -> Self {
        let fs = sample_rate.max(8_000.0);
        // Up to 500 ms algorithmic predelay offset + headroom.
        let pre_cap = (0.505 * fs) as usize + 64;
        Self {
            sample_rate: fs,
            predelay_l: Ring::new(pre_cap),
            predelay_r: Ring::new(pre_cap),
            sm_predelay: 1.0,
            sm_size: 0.5,
            sm_freeze: 0.0,
            sm_in_gain: 1.0,
            active_mode: None,
            mode_fade: 1.0,
            hall: HallTank::new(fs),
            plate: PlateTank::new(fs),
            galaxy: GalaxyTank::new(fs),
            shimmer: ShimmerTank::new(fs),
        }
    }

    pub fn reset(&mut self) {
        self.predelay_l.clear();
        self.predelay_r.clear();
        self.sm_predelay = 1.0;
        self.sm_freeze = 0.0;
        self.sm_in_gain = 1.0;
        self.active_mode = None;
        self.mode_fade = 1.0;
        self.hall.clear();
        self.plate.clear();
        self.galaxy.clear();
        self.shimmer.clear();
    }

    fn clear_mode(&mut self, mode: usize) {
        match mode {
            ALGO_HALL => self.hall.clear(),
            ALGO_PLATE => self.plate.clear(),
            ALGO_GALAXY => self.galaxy.clear(),
            _ => self.shimmer.clear(),
        }
    }

    #[inline]
    pub fn process_sample(&mut self, in_l: f32, in_r: f32, p: &AlgoParams) -> (f32, f32) {
        let fs = self.sample_rate;
        let target_mode = p.mode.min(ALGO_SHIMMER);
        let active = match self.active_mode {
            None => {
                self.active_mode = Some(target_mode);
                self.mode_fade = 1.0;
                target_mode
            }
            Some(m) => m,
        };

        // Smooth 25 ms fade out -> clear -> fade in on mode switch.
        let fade_step = 1.0 / (0.025 * fs).max(1.0);
        let cur_mode = if active != target_mode {
            self.mode_fade = (self.mode_fade - fade_step).max(0.0);
            if self.mode_fade <= 0.0 {
                self.clear_mode(target_mode);
                self.active_mode = Some(target_mode);
                target_mode
            } else {
                active
            }
        } else {
            self.mode_fade = (self.mode_fade + fade_step).min(1.0);
            active
        };

        // Algo-specific predelay offset (0..500 ms).
        let target_pre = (p.algo_delay_ms.clamp(0.0, 500.0) * 0.001 * fs).max(0.0);
        let pre_c = one_pole_coef(30.0, fs);
        self.sm_predelay += pre_c * (target_pre - self.sm_predelay);
        let (xl, xr) = if self.sm_predelay < 0.5 {
            self.predelay_l.write(in_l);
            self.predelay_r.write(in_r);
            (in_l, in_r)
        } else {
            let dl = self.predelay_l.read_frac(self.sm_predelay);
            let dr = self.predelay_r.read_frac(self.sm_predelay);
            self.predelay_l.write(in_l);
            self.predelay_r.write(in_r);
            (dl, dr)
        };

        // Smooth size & freeze transitions.
        let size_c = one_pole_coef(35.0, fs);
        self.sm_size += size_c * (p.size.clamp(0.0, 1.0) - self.sm_size);

        let freeze_c = one_pole_coef(60.0, fs);
        let target_freeze = if p.freeze { 1.0 } else { 0.0 };
        let target_in_gain = if p.freeze && !p.freeze_in { 0.0 } else { 1.0 };
        self.sm_freeze += freeze_c * (target_freeze - self.sm_freeze);
        self.sm_in_gain += freeze_c * (target_in_gain - self.sm_in_gain);

        let (yl, yr) = match cur_mode {
            ALGO_HALL => self.hall.process_sample(
                xl,
                xr,
                fs,
                p.decay_s,
                self.sm_size,
                p.damping,
                p.mod_depth,
                p.diffusion,
                self.sm_freeze,
                self.sm_in_gain,
            ),
            ALGO_PLATE => self.plate.process_sample(
                xl,
                xr,
                fs,
                p.decay_s,
                self.sm_size,
                p.damping,
                p.mod_depth,
                p.diffusion,
                self.sm_freeze,
                self.sm_in_gain,
            ),
            ALGO_GALAXY => self.galaxy.process_sample(
                xl,
                xr,
                fs,
                p.decay_s,
                self.sm_size,
                p.damping,
                p.mod_depth,
                p.diffusion,
                self.sm_freeze,
                self.sm_in_gain,
            ),
            _ => {
                let sp = ShimmerTank::make_params(
                    fs,
                    p.decay_s,
                    self.sm_size,
                    p.damping,
                    p.mod_depth,
                    p.diffusion,
                    p.shimmer_pitch,
                    p.shimmer_amount,
                    self.sm_freeze,
                    self.sm_in_gain,
                );
                self.shimmer.process_sample(xl, xr, &sp)
            }
        };

        (yl * self.mode_fade, yr * self.mode_fade)
    }
}
