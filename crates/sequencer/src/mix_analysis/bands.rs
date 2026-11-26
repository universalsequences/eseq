//! Long-term third-octave band energies of a stereo signal, split into mid
//! and side so a band's level and its width come from one pass.
//!
//! Frames are Hann-windowed at half overlap and their power is summed
//! straight into bands, so the state stays small however long the programme
//! is. Everything is allocated in [`BandAnalyzer::new`]; `process` does not
//! allocate. It does run one whole FFT pair on the call that completes a
//! frame, which an audio-thread caller has to budget for.

use std::sync::Arc;

use rustfft::num_complex::Complex;
use rustfft::{Fft, FftPlanner};

pub const BAND_COUNT: usize = 31;

/// Nominal third-octave centre frequencies, 20 Hz to 20 kHz.
pub const BAND_CENTRES_HZ: [f64; BAND_COUNT] = [
    20.0, 25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0, 500.0, 630.0, 800.0,
    1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0, 6300.0, 8000.0, 10000.0, 12500.0, 16000.0,
    20000.0,
];

/// The exact edges of band `index`: a sixth of an octave either side of
/// `1000 * 2^((index - 17) / 3)`.
pub fn band_edges_hz(index: usize) -> (f64, f64) {
    let centre = 1000.0 * 2f64.powf((index as f64 - 17.0) / 3.0);
    let half = 2f64.powf(1.0 / 6.0);
    (centre / half, centre * half)
}

/// Mean square of a Hann window.
const HANN_POWER: f64 = 0.375;

pub struct BandAnalyzer {
    fft: Arc<dyn Fft<f32>>,
    size: usize,
    window: Vec<f32>,
    mid: Vec<f32>,
    side: Vec<f32>,
    fill: usize,
    spectrum: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    /// The band each bin up to Nyquist adds to; `u8::MAX` for none.
    bin_band: Vec<u8>,
    mid_power: [f64; BAND_COUNT],
    side_power: [f64; BAND_COUNT],
    frames: u64,
}

impl BandAnalyzer {
    pub fn new(sample_rate: u32) -> Self {
        // About a third of a second: under 3 Hz a bin at 44.1 and 48 kHz, so
        // the 4.6 Hz wide 20 Hz band still owns a bin.
        let size = (sample_rate.max(8_000) as usize / 3).next_power_of_two();
        let fft = FftPlanner::<f32>::new().plan_fft_forward(size);
        let scratch = vec![Complex::default(); fft.get_inplace_scratch_len()];
        let window = (0..size)
            .map(|n| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / size as f64).cos()) as f32)
            .collect();
        let bin_hz = sample_rate as f64 / size as f64;
        let bin_band = (0..=size / 2)
            .map(|bin| {
                let hz = bin as f64 * bin_hz;
                (0..BAND_COUNT)
                    .find(|&band| {
                        let (low, high) = band_edges_hz(band);
                        hz >= low && hz < high
                    })
                    .map_or(u8::MAX, |band| band as u8)
            })
            .collect();
        Self {
            fft,
            size,
            window,
            mid: vec![0.0; size],
            side: vec![0.0; size],
            fill: 0,
            spectrum: vec![Complex::default(); size],
            scratch,
            bin_band,
            mid_power: [0.0; BAND_COUNT],
            side_power: [0.0; BAND_COUNT],
            frames: 0,
        }
    }

    /// Analyze one block. `left` and `right` are read up to the shorter length.
    pub fn process(&mut self, left: &[f32], right: &[f32]) {
        for (&l, &r) in left.iter().zip(right) {
            self.mid[self.fill] = 0.5 * (l + r);
            self.side[self.fill] = 0.5 * (l - r);
            self.fill += 1;
            if self.fill == self.size {
                self.analyze_frame();
                let hop = self.size / 2;
                self.mid.copy_within(hop.., 0);
                self.side.copy_within(hop.., 0);
                self.fill = self.size - hop;
            }
        }
    }

    /// Count a programme shorter than one frame, zero-padded, so it still
    /// reports a spectrum. Its levels read low by the padding.
    pub fn finish(&mut self) {
        if self.frames == 0 && self.fill > 0 {
            self.mid[self.fill..].fill(0.0);
            self.side[self.fill..].fill(0.0);
            self.analyze_frame();
            self.fill = 0;
        }
    }

    fn analyze_frame(&mut self) {
        for side in [false, true] {
            let source = if side { &self.side } else { &self.mid };
            for ((slot, &sample), &window) in self.spectrum.iter_mut().zip(source).zip(&self.window) {
                *slot = Complex::new(sample * window, 0.0);
            }
            self.fft.process_with_scratch(&mut self.spectrum, &mut self.scratch);
            let power = if side { &mut self.side_power } else { &mut self.mid_power };
            for (bin, &band) in self.bin_band.iter().enumerate() {
                if band != u8::MAX {
                    power[band as usize] += self.spectrum[bin].norm_sqr() as f64;
                }
            }
        }
        self.frames += 1;
    }

    /// Mean square of band `index` as (mid, side). Left plus right power in
    /// the band, the scale loudness is summed on, is twice their sum.
    pub fn band_power(&self, index: usize) -> (f64, f64) {
        if self.frames == 0 {
            return (0.0, 0.0);
        }
        // One-sided spectrum of a windowed frame back to a mean square.
        let scale = 2.0 / (self.size as f64 * self.size as f64 * HANN_POWER * self.frames as f64);
        (self.mid_power[index] * scale, self.side_power[index] * scale)
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn a_mono_sine_lands_in_its_band_at_its_power() {
        let tone = sine(50.0, 0.5, 4.0);
        let mut bands = BandAnalyzer::new(SR);
        bands.process(&tone, &tone);
        let (mid, side) = bands.band_power(band_of(50.0));
        // Mid of a mono signal is the signal: amplitude squared over two.
        assert!((mid - 0.125).abs() < 0.005, "mid {mid}");
        assert!(side < 1e-9, "side {side}");
        let (elsewhere, _) = bands.band_power(band_of(1000.0));
        assert!(elsewhere < mid * 1e-6, "leak {elsewhere}");
    }

    #[test]
    fn an_out_of_phase_sine_is_all_side() {
        let tone = sine(80.0, 0.5, 4.0);
        let inverted: Vec<f32> = tone.iter().map(|sample| -sample).collect();
        let mut bands = BandAnalyzer::new(SR);
        bands.process(&tone, &inverted);
        let (mid, side) = bands.band_power(band_of(80.0));
        assert!(mid < 1e-9, "mid {mid}");
        assert!((side - 0.125).abs() < 0.005, "side {side}");
    }

    #[test]
    fn blocks_of_any_size_give_the_same_spectrum() {
        let tone = sine(315.0, 0.25, 3.0);
        let mut whole = BandAnalyzer::new(SR);
        whole.process(&tone, &tone);
        let mut chunked = BandAnalyzer::new(SR);
        for block in tone.chunks(61) {
            chunked.process(block, block);
        }
        assert_eq!(whole.frames(), chunked.frames());
        assert_eq!(whole.band_power(band_of(315.0)), chunked.band_power(band_of(315.0)));
    }

    #[test]
    fn a_short_programme_still_reports_after_finish() {
        let tone = sine(1000.0, 0.5, 0.1);
        let mut bands = BandAnalyzer::new(SR);
        bands.process(&tone, &tone);
        assert_eq!(bands.frames(), 0);
        bands.finish();
        assert!(bands.band_power(band_of(1000.0)).0 > 0.0);
    }

    #[test]
    fn every_audible_band_owns_a_bin_at_common_rates() {
        for rate in [44_100, 48_000, 96_000] {
            let bands = BandAnalyzer::new(rate);
            for band in 0..BAND_COUNT - 1 {
                assert!(bands.bin_band.contains(&(band as u8)), "band {band} empty at {rate}");
            }
        }
    }
}
