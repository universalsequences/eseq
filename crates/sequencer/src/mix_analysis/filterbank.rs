//! A realtime third-octave band meter: the same 31 bands as
//! [`super::bands`], split into mid and side, from a bank of band-pass
//! filters instead of an FFT.
//!
//! Everything is inline, fixed-size state: no allocation, no frame boundary
//! where one block pays for a transform, so it can live in an audio node's
//! state and run every block. The price is selectivity. Each band is two
//! cascaded second-order band-passes: exact for a tone at the band centre,
//! but with gentle skirts, so a pure tone also shows about 9 dB down in the
//! bands either side and 25 dB down an octave away. Good for watching a
//! balance move; the offline FFT report stays the reference for numbers.

use super::bands::{band_edges_hz, BAND_COUNT};
use super::loudness::power_db;

#[derive(Clone, Copy, Default)]
struct BandPass {
    b0: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl BandPass {
    /// Unity gain at `hz`, with bandwidth set by `q`.
    fn new(hz: f64, q: f64, sample_rate: f64) -> Self {
        let omega = 2.0 * std::f64::consts::PI * hz / sample_rate;
        let alpha = omega.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self { b0: alpha / a0, a1: -2.0 * omega.cos() / a0, a2: (1.0 - alpha) / a0, z1: 0.0, z2: 0.0 }
    }

    #[inline]
    fn run(&mut self, x: f64) -> f64 {
        // b1 is zero and b2 is -b0 for a band-pass.
        let y = self.b0 * x + self.z1;
        self.z1 = -self.a1 * y + self.z2;
        self.z2 = -self.b0 * x - self.a2 * y;
        y
    }

    fn flush_denormals(&mut self) {
        if self.z1.abs() < 1e-25 {
            self.z1 = 0.0;
        }
        if self.z2.abs() < 1e-25 {
            self.z2 = 0.0;
        }
    }
}

/// The Q of each of two cascaded identical band-passes whose cascade is a
/// third of an octave wide at -3 dB.
const STAGE_Q: f64 = 4.318 * 0.6436;

#[derive(Clone)]
pub struct BandBank {
    /// Per band: [mid, side] x two cascaded stages.
    filters: [[[BandPass; 2]; 2]; BAND_COUNT],
    /// Smoothed mean square per band: [mid, side].
    energy: [[f64; 2]; BAND_COUNT],
    /// Bands whose centre the sample rate can carry.
    active: [bool; BAND_COUNT],
    smoothing: f64,
    sample_rate: f64,
}

impl BandBank {
    /// A bank at `sample_rate` whose readings settle over `seconds`.
    pub fn new(sample_rate: u32, seconds: f32) -> Self {
        let rate = sample_rate.max(8_000) as f64;
        let mut filters = [[[BandPass::default(); 2]; 2]; BAND_COUNT];
        let mut active = [false; BAND_COUNT];
        for band in 0..BAND_COUNT {
            let (low, high) = band_edges_hz(band);
            let centre = (low * high).sqrt();
            if centre < rate * 0.45 {
                active[band] = true;
                filters[band] = [[BandPass::new(centre, STAGE_Q, rate); 2]; 2];
            }
        }
        let mut bank = Self { filters, energy: [[0.0; 2]; BAND_COUNT], active, smoothing: 0.0, sample_rate: rate };
        bank.set_time(seconds);
        bank
    }

    /// How long a reading takes to settle on a new level, in seconds.
    pub fn set_time(&mut self, seconds: f32) {
        let seconds = (seconds as f64).clamp(0.05, 30.0);
        self.smoothing = 1.0 - (-1.0 / (seconds * self.sample_rate)).exp();
    }

    /// Meter one block. `left` and `right` are read up to the shorter length.
    pub fn process(&mut self, left: &[f32], right: &[f32]) {
        let smoothing = self.smoothing;
        for band in 0..BAND_COUNT {
            if !self.active[band] {
                continue;
            }
            let [mid_filters, side_filters] = &mut self.filters[band];
            let [mut mid_energy, mut side_energy] = self.energy[band];
            for (&l, &r) in left.iter().zip(right) {
                let (l, r) = (l as f64, r as f64);
                let mid = mid_filters[0].run(0.5 * (l + r));
                let mid = mid_filters[1].run(mid);
                let side = side_filters[0].run(0.5 * (l - r));
                let side = side_filters[1].run(side);
                mid_energy += smoothing * (mid * mid - mid_energy);
                side_energy += smoothing * (side * side - side_energy);
            }
            self.energy[band] = [mid_energy, side_energy];
            for filter in mid_filters.iter_mut().chain(side_filters.iter_mut()) {
                filter.flush_denormals();
            }
        }
    }

    /// Left plus right power of band `index`, in dB re full scale.
    pub fn band_db(&self, index: usize) -> f64 {
        let [mid, side] = self.energy[index];
        power_db(2.0 * (mid + side))
    }

    /// Left plus right power over bands `first..=last`, in dB re full scale.
    pub fn region_db(&self, first: usize, last: usize) -> f64 {
        power_db(2.0 * self.energy[first..=last].iter().map(|[mid, side]| mid + side).sum::<f64>())
    }

    /// Share of the power over bands `first..=last` that is side, 0..100.
    pub fn region_side_pct(&self, first: usize, last: usize) -> f64 {
        let mid: f64 = self.energy[first..=last].iter().map(|band| band[0]).sum();
        let side: f64 = self.energy[first..=last].iter().map(|band| band[1]).sum();
        if mid + side > 0.0 {
            100.0 * side / (mid + side)
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mix_analysis::BAND_CENTRES_HZ;

    const SR: u32 = 48_000;

    fn sine(hz: f64, amplitude: f64, seconds: f64) -> Vec<f32> {
        (0..(seconds * SR as f64) as usize)
            .map(|n| (amplitude * (2.0 * std::f64::consts::PI * hz * n as f64 / SR as f64).sin()) as f32)
            .collect()
    }

    fn band_of(hz: f64) -> usize {
        BAND_CENTRES_HZ.iter().position(|&centre| centre == hz).unwrap()
    }

    #[test]
    fn a_tone_reads_its_power_in_its_band_and_falls_off_around_it() {
        let tone = sine(1000.0, 0.5, 3.0);
        let mut bank = BandBank::new(SR, 0.3);
        for block in tone.chunks(128) {
            bank.process(block, block);
        }
        // A mono sine of amplitude 0.5 on both channels: 0.25 summed power.
        let centre = bank.band_db(band_of(1000.0));
        assert!((centre - power_db(0.25)).abs() < 0.3, "centre {centre}");
        assert!(bank.band_db(band_of(1250.0)) < centre - 6.0);
        assert!(bank.band_db(band_of(2000.0)) < centre - 20.0);
        assert!(bank.band_db(band_of(63.0)) < centre - 60.0);
        assert!(bank.region_side_pct(0, BAND_COUNT - 1) < 0.01);
    }

    #[test]
    fn low_end_out_of_phase_reads_as_side() {
        let tone = sine(50.0, 0.5, 4.0);
        let inverted: Vec<f32> = tone.iter().map(|sample| -sample).collect();
        let mut bank = BandBank::new(SR, 0.3);
        bank.process(&tone, &inverted);
        assert!(bank.region_side_pct(0, 4) > 99.0);
        assert!((bank.region_db(0, 4) - power_db(0.25)).abs() < 1.0, "{}", bank.region_db(0, 4));
    }

    #[test]
    fn readings_decay_in_silence_without_going_denormal() {
        let tone = sine(200.0, 0.5, 1.0);
        let mut bank = BandBank::new(SR, 0.1);
        bank.process(&tone, &tone);
        let loud = bank.band_db(band_of(200.0));
        let silence = vec![0.0f32; SR as usize * 4];
        for block in silence.chunks(256) {
            bank.process(block, block);
        }
        assert!(bank.band_db(band_of(200.0)) < loud - 100.0);
        for band in bank.filters.iter().flatten().flatten() {
            assert!(band.z1 == 0.0 || band.z1.abs() >= 1e-25);
        }
    }

    #[test]
    fn bands_above_what_the_rate_carries_stay_silent() {
        let noise: Vec<f32> = (0..16_000).map(|n| ((n * 7919) % 2001) as f32 / 1000.0 - 1.0).collect();
        let mut bank = BandBank::new(16_000, 0.1);
        bank.process(&noise, &noise);
        assert_eq!(bank.band_db(band_of(20_000.0)), f64::NEG_INFINITY);
        assert!(bank.band_db(band_of(1000.0)).is_finite());
    }
}
