//! 4-band stereo wet EQ for ConVerb (Low Cut / Low Shelf, 2× Bell, High Shelf / High Cut).
//!
//! Uses Audio EQ Cookbook RBJ biquad formulas matching `effects/eq8.rs`, plus
//! 12 dB/oct resonant highpass (`low-cut`) and lowpass (`high-cut`) modes.

use std::f32::consts::TAU;

pub const CONVERB_EQ_BANDS: usize = 4;

pub const EQ_TYPE_LOW_SHELF: f32 = 0.0;
pub const EQ_TYPE_BELL: f32 = 1.0;
pub const EQ_TYPE_HIGH_SHELF: f32 = 2.0;
pub const EQ_TYPE_LOW_CUT: f32 = 3.0;
pub const EQ_TYPE_HIGH_CUT: f32 = 4.0;

#[derive(Clone, Copy, Debug)]
pub struct EqBandDefault {
    pub enabled: bool,
    pub filter_type: f32,
    pub freq: f32,
    pub gain: f32,
    pub q: f32,
}

/// Default 4-band EQ layout: all 4 bands flat (0 dB shelves/bells) so a fresh
/// ConVerb is 100% transparent until the user shapes the EQ tab.
pub const CONVERB_EQ_DEFAULTS: [EqBandDefault; CONVERB_EQ_BANDS] = [
    EqBandDefault {
        enabled: true,
        filter_type: EQ_TYPE_LOW_SHELF,
        freq: 100.0,
        gain: 0.0,
        q: 0.707,
    },
    EqBandDefault {
        enabled: true,
        filter_type: EQ_TYPE_BELL,
        freq: 500.0,
        gain: 0.0,
        q: 1.0,
    },
    EqBandDefault {
        enabled: true,
        filter_type: EQ_TYPE_BELL,
        freq: 2_500.0,
        gain: 0.0,
        q: 1.0,
    },
    EqBandDefault {
        enabled: true,
        filter_type: EQ_TYPE_HIGH_SHELF,
        freq: 8_000.0,
        gain: 0.0,
        q: 0.707,
    },
];

#[derive(Clone, Copy, Debug)]
struct BiquadCoeffs {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
}

impl BiquadCoeffs {
    const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    fn is_finite(self) -> bool {
        self.b0.is_finite()
            && self.b1.is_finite()
            && self.b2.is_finite()
            && self.a1.is_finite()
            && self.a2.is_finite()
    }

    fn compute(filter_type: f32, freq_hz: f32, gain_db: f32, q: f32, sample_rate: f32) -> Self {
        let fs = sample_rate.max(8_000.0);
        let freq = freq_hz.clamp(20.0, (fs * 0.48).min(20_000.0));
        let q = q.clamp(0.1, 18.0);
        let gain_db = gain_db.clamp(-24.0, 24.0);
        let kind = filter_type.round() as i32;

        // Shelves and bells with ~0 dB gain are exact identity.
        if matches!(kind, 0..=2) && gain_db.abs() < 1e-4 {
            return Self::IDENTITY;
        }

        let w0 = TAU * freq / fs;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        let alpha = sin_w0 / (2.0 * q);
        let a = 10.0_f32.powf(gain_db / 40.0);
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let (b0, b1, b2, a0, a1, a2) = match kind {
            0 => {
                // Low shelf
                (
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                    (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
            1 => {
                // Peaking bell
                (
                    1.0 + alpha * a,
                    -2.0 * cos_w0,
                    1.0 - alpha * a,
                    1.0 + alpha / a,
                    -2.0 * cos_w0,
                    1.0 - alpha / a,
                )
            }
            2 => {
                // High shelf
                (
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                    (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
            3 => {
                // Low cut (12 dB/oct HPF)
                (
                    (1.0 + cos_w0) * 0.5,
                    -(1.0 + cos_w0),
                    (1.0 + cos_w0) * 0.5,
                    1.0 + alpha,
                    -2.0 * cos_w0,
                    1.0 - alpha,
                )
            }
            _ => {
                // High cut (12 dB/oct LPF)
                (
                    (1.0 - cos_w0) * 0.5,
                    1.0 - cos_w0,
                    (1.0 - cos_w0) * 0.5,
                    1.0 + alpha,
                    -2.0 * cos_w0,
                    1.0 - alpha,
                )
            }
        };

        if a0.abs() < 1e-12 || !a0.is_finite() {
            return Self::IDENTITY;
        }
        let inv_a0 = 1.0 / a0;
        let c = Self {
            b0: b0 * inv_a0,
            b1: b1 * inv_a0,
            b2: b2 * inv_a0,
            a1: a1 * inv_a0,
            a2: a2 * inv_a0,
        };
        if c.is_finite() {
            c
        } else {
            Self::IDENTITY
        }
    }
}

#[derive(Clone, Copy)]
struct BandState {
    coeffs: BiquadCoeffs,
    target: BiquadCoeffs,
    lx1: f32,
    lx2: f32,
    ly1: f32,
    ly2: f32,
    rx1: f32,
    rx2: f32,
    ry1: f32,
    ry2: f32,
}

impl BandState {
    fn new() -> Self {
        Self {
            coeffs: BiquadCoeffs::IDENTITY,
            target: BiquadCoeffs::IDENTITY,
            lx1: 0.0,
            lx2: 0.0,
            ly1: 0.0,
            ly2: 0.0,
            rx1: 0.0,
            rx2: 0.0,
            ry1: 0.0,
            ry2: 0.0,
        }
    }

    fn clear(&mut self) {
        self.lx1 = 0.0;
        self.lx2 = 0.0;
        self.ly1 = 0.0;
        self.ly2 = 0.0;
        self.rx1 = 0.0;
        self.rx2 = 0.0;
        self.ry1 = 0.0;
        self.ry2 = 0.0;
    }

    #[inline(always)]
    fn step(&mut self, l: f32, r: f32, smooth_c: f32) -> (f32, f32) {
        self.coeffs.b0 += smooth_c * (self.target.b0 - self.coeffs.b0);
        self.coeffs.b1 += smooth_c * (self.target.b1 - self.coeffs.b1);
        self.coeffs.b2 += smooth_c * (self.target.b2 - self.coeffs.b2);
        self.coeffs.a1 += smooth_c * (self.target.a1 - self.coeffs.a1);
        self.coeffs.a2 += smooth_c * (self.target.a2 - self.coeffs.a2);

        let c = self.coeffs;
        let mut yl = c.b0 * l + c.b1 * self.lx1 + c.b2 * self.lx2 - c.a1 * self.ly1 - c.a2 * self.ly2;
        if !yl.is_finite() || yl.abs() < 1e-20 {
            yl = 0.0;
        }
        self.lx2 = self.lx1;
        self.lx1 = l;
        self.ly2 = self.ly1;
        self.ly1 = yl;

        let mut yr = c.b0 * r + c.b1 * self.rx1 + c.b2 * self.rx2 - c.a1 * self.ry1 - c.a2 * self.ry2;
        if !yr.is_finite() || yr.abs() < 1e-20 {
            yr = 0.0;
        }
        self.rx2 = self.rx1;
        self.rx1 = r;
        self.ry2 = self.ry1;
        self.ry1 = yr;

        (yl, yr)
    }
}

#[derive(Clone, Copy)]
pub struct EqBandParam {
    pub enabled: bool,
    pub filter_type: f32,
    pub freq: f32,
    pub gain: f32,
    pub q: f32,
}

pub struct WetEq4 {
    bands: [BandState; CONVERB_EQ_BANDS],
    initialized: bool,
}

impl WetEq4 {
    pub fn new() -> Self {
        Self {
            bands: [BandState::new(); CONVERB_EQ_BANDS],
            initialized: false,
        }
    }

    pub fn reset(&mut self) {
        for b in &mut self.bands {
            b.clear();
            b.coeffs = BiquadCoeffs::IDENTITY;
            b.target = BiquadCoeffs::IDENTITY;
        }
        self.initialized = false;
    }

    pub fn update_targets(
        &mut self,
        eq_enabled: bool,
        params: &[EqBandParam; CONVERB_EQ_BANDS],
        sample_rate: f32,
    ) {
        for (i, p) in params.iter().enumerate() {
            let target = if eq_enabled && p.enabled {
                BiquadCoeffs::compute(p.filter_type, p.freq, p.gain, p.q, sample_rate)
            } else {
                BiquadCoeffs::IDENTITY
            };
            self.bands[i].target = target;
            if !self.initialized {
                self.bands[i].coeffs = target;
            }
        }
        self.initialized = true;
    }

    #[inline(always)]
    pub fn process_sample(&mut self, mut l: f32, mut r: f32, smooth_c: f32) -> (f32, f32) {
        for b in &mut self.bands {
            (l, r) = b.step(l, r, smooth_c);
        }
        (l, r)
    }
}
