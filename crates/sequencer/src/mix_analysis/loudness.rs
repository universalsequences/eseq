//! ITU-R BS.1770 loudness, EBU Tech 3342 loudness range and true peak, as one
//! streaming stereo meter.
//!
//! The meter holds only fixed-size state and [`LoudnessMeter::process`] never
//! allocates, so an insert effect can run it on the audio thread as it is.
//! Gated values come from 0.1 LU histograms rather than a growing list of
//! blocks: that bounds the state for a meter left running for hours, at the
//! cost of quantising each gate threshold to a tenth of a LU.

/// Loudness of a channel-summed mean square, in LUFS.
pub fn lufs(energy: f64) -> f64 {
    if energy > 0.0 {
        -0.691 + 10.0 * energy.log10()
    } else {
        f64::NEG_INFINITY
    }
}

/// Decibels of a linear amplitude.
pub fn amplitude_db(amplitude: f64) -> f64 {
    if amplitude > 0.0 {
        20.0 * amplitude.log10()
    } else {
        f64::NEG_INFINITY
    }
}

/// Decibels of a mean square.
pub fn power_db(power: f64) -> f64 {
    if power > 0.0 {
        10.0 * power.log10()
    } else {
        f64::NEG_INFINITY
    }
}

#[derive(Clone, Copy, Default)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    #[inline]
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    /// Silence would otherwise leave the state decaying through denormals.
    fn flush_denormals(&mut self) {
        if self.z1.abs() < 1e-30 {
            self.z1 = 0.0;
        }
        if self.z2.abs() < 1e-30 {
            self.z2 = 0.0;
        }
    }
}

/// The K-weighting pre-filter (high shelf) and RLB high-pass, derived for
/// `sample_rate` from the analogue prototypes behind the 48 kHz coefficients
/// the standard tabulates.
fn k_weighting(sample_rate: f64) -> (Biquad, Biquad) {
    let shelf = {
        let k = (std::f64::consts::PI * 1681.974450955533 / sample_rate).tan();
        let q = 0.7071752369554196;
        let vh = 10f64.powf(3.999843853973347 / 20.0);
        let vb = vh.powf(0.4996667741545416);
        let a0 = 1.0 + k / q + k * k;
        Biquad {
            b0: (vh + vb * k / q + k * k) / a0,
            b1: 2.0 * (k * k - vh) / a0,
            b2: (vh - vb * k / q + k * k) / a0,
            a1: 2.0 * (k * k - 1.0) / a0,
            a2: (1.0 - k / q + k * k) / a0,
            ..Biquad::default()
        }
    };
    let high_pass = {
        let k = (std::f64::consts::PI * 38.13547087602444 / sample_rate).tan();
        let q = 0.5003270373238773;
        let a0 = 1.0 + k / q + k * k;
        Biquad {
            b0: 1.0,
            b1: -2.0,
            b2: 1.0,
            a1: 2.0 * (k * k - 1.0) / a0,
            a2: (1.0 - k / q + k * k) / a0,
            ..Biquad::default()
        }
    };
    (shelf, high_pass)
}

const HISTOGRAM_FLOOR_LUFS: f64 = -70.0;
const HISTOGRAM_BINS: usize = 750;

/// Block energies binned by loudness, 0.1 LU wide from the -70 LUFS absolute
/// gate up to +5 LUFS. Each bin keeps its energy sum, so a gated mean is
/// exact apart from where the gate falls inside a bin.
#[derive(Clone)]
struct Histogram {
    count: [u32; HISTOGRAM_BINS],
    energy: [f64; HISTOGRAM_BINS],
}

impl Histogram {
    fn new() -> Self {
        Self { count: [0; HISTOGRAM_BINS], energy: [0.0; HISTOGRAM_BINS] }
    }

    fn bin_of(loudness: f64) -> usize {
        (((loudness - HISTOGRAM_FLOOR_LUFS) * 10.0).max(0.0) as usize).min(HISTOGRAM_BINS - 1)
    }

    fn add(&mut self, energy: f64) {
        let loudness = lufs(energy);
        if loudness < HISTOGRAM_FLOOR_LUFS {
            return;
        }
        let bin = Self::bin_of(loudness);
        self.count[bin] = self.count[bin].saturating_add(1);
        self.energy[bin] += energy;
    }

    fn mean_from(&self, first_bin: usize) -> Option<f64> {
        let count: u64 = self.count[first_bin..].iter().map(|&count| count as u64).sum();
        let energy: f64 = self.energy[first_bin..].iter().sum();
        (count > 0).then(|| energy / count as f64)
    }

    /// The first bin kept by a gate `relative_lu` below the mean of everything
    /// over the absolute gate.
    fn relative_gate(&self, relative_lu: f64) -> Option<usize> {
        Some(Self::bin_of(lufs(self.mean_from(0)?) + relative_lu))
    }

    /// Mean energy of the blocks passing the absolute gate and then the
    /// relative gate.
    fn gated_mean(&self, relative_lu: f64) -> Option<f64> {
        self.mean_from(self.relative_gate(relative_lu)?)
    }

    /// The loudness below which `fraction` of the blocks from `first_bin` up lie.
    fn percentile(&self, first_bin: usize, fraction: f64) -> Option<f64> {
        let total: u64 = self.count[first_bin..].iter().map(|&count| count as u64).sum();
        if total == 0 {
            return None;
        }
        let rank = (fraction * (total - 1) as f64).round() as u64;
        let mut seen = 0u64;
        for bin in first_bin..HISTOGRAM_BINS {
            seen += self.count[bin] as u64;
            if seen > rank {
                return Some(HISTOGRAM_FLOOR_LUFS + (bin as f64 + 0.5) / 10.0);
            }
        }
        None
    }
}

const TRUE_PEAK_PHASES: usize = 4;
const TRUE_PEAK_TAPS: usize = 12;

/// 4x oversampled peak of one channel through a windowed-sinc polyphase
/// interpolator, as BS.1770 Annex 2 describes.
#[derive(Clone)]
struct TruePeak {
    coefficients: [[f32; TRUE_PEAK_TAPS]; TRUE_PEAK_PHASES],
    history: [f32; TRUE_PEAK_TAPS],
    at: usize,
    peak: f32,
}

impl TruePeak {
    fn new() -> Self {
        let length = TRUE_PEAK_PHASES * TRUE_PEAK_TAPS;
        let centre = (length - 1) as f64 / 2.0;
        let mut coefficients = [[0.0f32; TRUE_PEAK_TAPS]; TRUE_PEAK_PHASES];
        for (phase, taps) in coefficients.iter_mut().enumerate() {
            let mut sum = 0.0f64;
            let mut row = [0.0f64; TRUE_PEAK_TAPS];
            for (tap, value) in row.iter_mut().enumerate() {
                let n = (tap * TRUE_PEAK_PHASES + phase) as f64;
                let x = (n - centre) / TRUE_PEAK_PHASES as f64;
                let sinc = if x.abs() < 1e-12 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
                let window = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * (n + 0.5) / length as f64).cos();
                *value = sinc * window;
                sum += *value;
            }
            for (tap, value) in row.iter().enumerate() {
                taps[tap] = (value / sum) as f32;
            }
        }
        Self { coefficients, history: [0.0; TRUE_PEAK_TAPS], at: 0, peak: 0.0 }
    }

    #[inline]
    fn push(&mut self, sample: f32) {
        self.history[self.at] = sample;
        self.at = (self.at + 1) % TRUE_PEAK_TAPS;
        let mut peak = sample.abs();
        for taps in &self.coefficients {
            let mut acc = 0.0f32;
            // Tap 0 weighs the newest sample: the filter is symmetric across
            // phases, so the direction only mirrors which phase is which.
            for (tap, coefficient) in taps.iter().enumerate() {
                acc += coefficient * self.history[(self.at + TRUE_PEAK_TAPS - 1 - tap) % TRUE_PEAK_TAPS];
            }
            peak = peak.max(acc.abs());
        }
        self.peak = self.peak.max(peak);
    }
}

/// 100 ms sub-blocks kept: the 3 s short-term window.
const SUB_BLOCKS: usize = 30;
/// Sub-blocks in the 400 ms momentary window, which is also the gating block.
const MOMENTARY_SUB_BLOCKS: usize = 4;

/// A streaming stereo loudness meter.
#[derive(Clone)]
pub struct LoudnessMeter {
    shelf: [Biquad; 2],
    high_pass: [Biquad; 2],
    sub_len: usize,
    sub_fill: usize,
    sub_energy: f64,
    subs: [f64; SUB_BLOCKS],
    sub_count: u64,
    momentary_blocks: Histogram,
    short_term_blocks: Histogram,
    max_momentary: f64,
    max_short_term: f64,
    true_peak: [TruePeak; 2],
    sample_peak: f32,
    sum_squares: f64,
    sum_ll: f64,
    sum_rr: f64,
    sum_lr: f64,
    frames: u64,
}

impl LoudnessMeter {
    pub fn new(sample_rate: u32) -> Self {
        let (shelf, high_pass) = k_weighting(sample_rate.max(1) as f64);
        Self {
            shelf: [shelf; 2],
            high_pass: [high_pass; 2],
            sub_len: (sample_rate as usize / 10).max(1),
            sub_fill: 0,
            sub_energy: 0.0,
            subs: [0.0; SUB_BLOCKS],
            sub_count: 0,
            momentary_blocks: Histogram::new(),
            short_term_blocks: Histogram::new(),
            max_momentary: 0.0,
            max_short_term: 0.0,
            true_peak: [TruePeak::new(), TruePeak::new()],
            sample_peak: 0.0,
            sum_squares: 0.0,
            sum_ll: 0.0,
            sum_rr: 0.0,
            sum_lr: 0.0,
            frames: 0,
        }
    }

    /// Meter one block. `left` and `right` are read up to the shorter length.
    pub fn process(&mut self, left: &[f32], right: &[f32]) {
        for (&l, &r) in left.iter().zip(right) {
            self.true_peak[0].push(l);
            self.true_peak[1].push(r);
            self.sample_peak = self.sample_peak.max(l.abs()).max(r.abs());
            let (l, r) = (l as f64, r as f64);
            self.sum_ll += l * l;
            self.sum_rr += r * r;
            self.sum_lr += l * r;
            let kl = self.high_pass[0].run(self.shelf[0].run(l));
            let kr = self.high_pass[1].run(self.shelf[1].run(r));
            self.sub_energy += kl * kl + kr * kr;
            self.sub_fill += 1;
            if self.sub_fill == self.sub_len {
                self.finish_sub_block();
            }
        }
        self.frames += left.len().min(right.len()) as u64;
        self.sum_squares = self.sum_ll + self.sum_rr;
        for filter in self.shelf.iter_mut().chain(self.high_pass.iter_mut()) {
            filter.flush_denormals();
        }
    }

    fn finish_sub_block(&mut self) {
        self.subs[(self.sub_count % SUB_BLOCKS as u64) as usize] = self.sub_energy / self.sub_len as f64;
        self.sub_count += 1;
        self.sub_fill = 0;
        self.sub_energy = 0.0;
        if self.sub_count >= MOMENTARY_SUB_BLOCKS as u64 {
            let energy = self.window_energy(MOMENTARY_SUB_BLOCKS);
            self.momentary_blocks.add(energy);
            self.max_momentary = self.max_momentary.max(energy);
        }
        if self.sub_count >= SUB_BLOCKS as u64 {
            let energy = self.window_energy(SUB_BLOCKS);
            self.max_short_term = self.max_short_term.max(energy);
            // Loudness range reads 3 s blocks at a 1 s hop.
            if self.sub_count % 10 == 0 {
                self.short_term_blocks.add(energy);
            }
        }
    }

    /// Mean energy of the newest `count` sub-blocks, or of as many as exist.
    fn window_energy(&self, count: usize) -> f64 {
        let have = (self.sub_count.min(count as u64)) as usize;
        if have == 0 {
            return 0.0;
        }
        let newest = self.sub_count as usize;
        (1..=have).map(|back| self.subs[(newest - back) % SUB_BLOCKS]).sum::<f64>() / have as f64
    }

    /// Loudness of the last 400 ms.
    pub fn momentary(&self) -> f64 {
        lufs(self.window_energy(MOMENTARY_SUB_BLOCKS))
    }

    /// Loudness of the last 3 s.
    pub fn short_term(&self) -> f64 {
        lufs(self.window_energy(SUB_BLOCKS))
    }

    /// Whether a whole 3 s window has been metered.
    pub fn short_term_ready(&self) -> bool {
        self.sub_count >= SUB_BLOCKS as u64
    }

    /// Gated programme loudness since the meter was made or reset.
    pub fn integrated(&self) -> f64 {
        self.momentary_blocks.gated_mean(-10.0).map_or(f64::NEG_INFINITY, lufs)
    }

    /// Loudness range in LU: the spread between the 10th and 95th percentile
    /// of gated short-term loudness. Zero until there is enough material.
    pub fn loudness_range(&self) -> f64 {
        let blocks = &self.short_term_blocks;
        let Some(gate) = blocks.relative_gate(-20.0) else { return 0.0 };
        match (blocks.percentile(gate, 0.10), blocks.percentile(gate, 0.95)) {
            (Some(low), Some(high)) => (high - low).max(0.0),
            _ => 0.0,
        }
    }

    pub fn max_momentary(&self) -> f64 {
        lufs(self.max_momentary)
    }

    pub fn max_short_term(&self) -> f64 {
        lufs(self.max_short_term)
    }

    /// Highest inter-sample peak of either channel, in dBTP.
    pub fn true_peak_db(&self) -> f64 {
        amplitude_db(self.true_peak[0].peak.max(self.true_peak[1].peak) as f64)
    }

    pub fn sample_peak_db(&self) -> f64 {
        amplitude_db(self.sample_peak as f64)
    }

    /// Unweighted RMS over both channels, in dBFS.
    pub fn rms_db(&self) -> f64 {
        if self.frames == 0 {
            return f64::NEG_INFINITY;
        }
        power_db(self.sum_squares / (2.0 * self.frames as f64))
    }

    /// Sample peak over RMS, in dB.
    pub fn crest_db(&self) -> f64 {
        let (peak, rms) = (self.sample_peak_db(), self.rms_db());
        if peak.is_finite() && rms.is_finite() {
            peak - rms
        } else {
            0.0
        }
    }

    /// Left/right correlation: 1 mono, 0 unrelated, -1 out of phase.
    pub fn correlation(&self) -> f64 {
        let norm = (self.sum_ll * self.sum_rr).sqrt();
        if norm > 0.0 {
            self.sum_lr / norm
        } else {
            0.0
        }
    }

    pub fn frames(&self) -> u64 {
        self.frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn sine(hz: f64, db: f64, seconds: f64, phase: f64) -> Vec<f32> {
        let amplitude = 10f64.powf(db / 20.0);
        (0..(seconds * SR as f64) as usize)
            .map(|n| (amplitude * (2.0 * std::f64::consts::PI * hz * n as f64 / SR as f64 + phase).sin()) as f32)
            .collect()
    }

    #[test]
    fn a_stereo_1k_sine_at_minus_23_dbfs_reads_minus_23_lufs() {
        // EBU Tech 3341 test case 1.
        let tone = sine(1000.0, -23.0, 20.0, 0.0);
        let mut meter = LoudnessMeter::new(SR);
        meter.process(&tone, &tone);
        assert!((meter.integrated() + 23.0).abs() < 0.1, "integrated {}", meter.integrated());
        assert!((meter.momentary() + 23.0).abs() < 0.1, "momentary {}", meter.momentary());
        assert!((meter.short_term() + 23.0).abs() < 0.1, "short-term {}", meter.short_term());
        assert!((meter.correlation() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn one_channel_of_full_scale_997_hz_reads_minus_3_lkfs() {
        // The BS.1770 calibration point.
        let tone = sine(997.0, 0.0, 10.0, 0.0);
        let silence = vec![0.0f32; tone.len()];
        let mut meter = LoudnessMeter::new(SR);
        meter.process(&tone, &silence);
        assert!((meter.integrated() + 3.01).abs() < 0.1, "integrated {}", meter.integrated());
    }

    #[test]
    fn the_relative_gate_drops_quiet_passages() {
        // EBU Tech 3341 test case 3 in miniature: quiet, loud, quiet.
        let mut programme = sine(1000.0, -36.0, 5.0, 0.0);
        programme.extend(sine(1000.0, -23.0, 30.0, 0.0));
        programme.extend(sine(1000.0, -36.0, 5.0, 0.0));
        let mut meter = LoudnessMeter::new(SR);
        for block in programme.chunks(512) {
            meter.process(block, block);
        }
        assert!((meter.integrated() + 23.0).abs() < 0.1, "integrated {}", meter.integrated());
        assert!((meter.max_short_term() + 23.0).abs() < 0.1);
    }

    #[test]
    fn loudness_range_spans_the_quiet_and_loud_halves() {
        // EBU Tech 3342 test case 1: 20 s at -20 then 20 s at -30 is 10 LU.
        let mut programme = sine(1000.0, -20.0, 20.0, 0.0);
        programme.extend(sine(1000.0, -30.0, 20.0, 0.0));
        let mut meter = LoudnessMeter::new(SR);
        meter.process(&programme, &programme);
        assert!((meter.loudness_range() - 10.0).abs() < 1.0, "range {}", meter.loudness_range());
    }

    #[test]
    fn true_peak_finds_the_peak_between_samples() {
        // A quarter-rate sine sampled 45 degrees off its crests: every sample
        // is 3 dB under the waveform's peak.
        let tone = sine(SR as f64 / 4.0, 0.0, 1.0, std::f64::consts::FRAC_PI_4);
        let mut meter = LoudnessMeter::new(SR);
        meter.process(&tone, &tone);
        assert!((meter.sample_peak_db() + 3.01).abs() < 0.05, "sample peak {}", meter.sample_peak_db());
        assert!(meter.true_peak_db().abs() < 0.3, "true peak {}", meter.true_peak_db());
    }

    #[test]
    fn silence_reads_nothing_and_does_not_panic() {
        let silence = vec![0.0f32; SR as usize * 4];
        let mut meter = LoudnessMeter::new(SR);
        meter.process(&silence, &silence);
        assert_eq!(meter.integrated(), f64::NEG_INFINITY);
        assert_eq!(meter.loudness_range(), 0.0);
        assert_eq!(meter.crest_db(), 0.0);
    }
}
