//! How the low end behaves in time: how often it hits, how long each hit
//! holds, what pitch it sits on and how even its level is. Two mixes can
//! carry the same low-end energy and one sound controlled, the other
//! rumbling; a spectrum cannot tell them apart and this can.
//!
//! Streaming, but it grows two vectors as it goes: for offline measurement,
//! not a live audio thread.

use serde::Serialize;

/// The band measured, in Hz: sub and bass fundamentals.
pub const LOW_HZ: f64 = 20.0;
pub const HIGH_HZ: f64 = 140.0;

/// Envelope points a second.
const POINTS_PER_SECOND: f64 = 1000.0;
/// Points the envelope is averaged over (20 ms).
const SMOOTH_POINTS: usize = 20;
/// A low end whose loudest moment is under this is not there.
const SILENT_DB: f64 = -70.0;
/// A hit starts when the level comes within this of the loudest moment...
const ONSET_BELOW_PEAK_DB: f64 = 12.0;
/// ...having first fallen this far under it.
const REARM_BELOW_PEAK_DB: f64 = 18.0;
/// A hit holds for as long as it stays within this of its own peak.
const HOLD_DB: f64 = 6.0;
/// The measured span ends when the level last sat within this of the peak:
/// a render's tail of silence is not part of the low end's behaviour.
const SPAN_DB: f64 = 20.0;
const MAX_PITCHES: usize = 6;
/// Low end that lasts less than this in all (200 ms) is a click, not a low end.
const MIN_SPAN_POINTS: usize = 200;

#[derive(Clone, Copy)]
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
    /// One second-order section of a Butterworth low- or high-pass.
    fn butterworth(sample_rate: f64, hz: f64, q: f64, highpass: bool) -> Self {
        let w = 2.0 * std::f64::consts::PI * hz / sample_rate;
        let (sin, cos) = w.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        let (b0, b1) = if highpass { ((1.0 + cos) / 2.0, -(1.0 + cos)) } else { ((1.0 - cos) / 2.0, 1.0 - cos) };
        Self { b0: b0 / a0, b1: b1 / a0, b2: b0 / a0, a1: -2.0 * cos / a0, a2: (1.0 - alpha) / a0, z1: 0.0, z2: 0.0 }
    }

    #[inline]
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// The Qs of a fourth-order Butterworth's two sections.
const BUTTERWORTH_QS: [f64; 2] = [0.541_196_1, 1.306_563];

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Pitch {
    /// The nearest note's frequency.
    pub hz: f64,
    /// How many hits sat on it.
    pub hits: usize,
}

/// The low end (20-140 Hz) of a programme in time. Levels are relative to
/// its own loudest moment, so two programmes compare whatever their loudness.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct LowEnd {
    /// Separate low-end hits: the level fell 18 dB and came back.
    pub hits: usize,
    pub hits_per_s: f64,
    /// How long a hit stays within 6 dB of its own peak, in ms.
    pub hold_ms_median: f64,
    pub hold_ms_shortest: f64,
    pub hold_ms_longest: f64,
    /// Between the quiet tenth and the loud tenth of hit peaks: how even
    /// the hits are with each other.
    pub hit_level_spread_db: f64,
    /// The notes the hits settle on, most common first: each hit's pitch
    /// once its attack sweep is over.
    pub pitches: Vec<Pitch>,
    /// How far under the loudest moment the level usually is.
    pub typical_below_peak_db: f64,
    /// Loud moments over the usual level: small is an even, levelled low end.
    pub loud_above_typical_db: f64,
    /// How far the quietest moments fall under the loudest: large means the
    /// gaps between hits clear, small that something always rings or the
    /// hits run into each other.
    pub floor_below_peak_db: f64,
    /// Share of the time spent within 6 dB of the loudest moment.
    pub near_peak_pct: f64,
}

pub struct LowEndAnalyzer {
    sample_rate: f64,
    highpass: [Biquad; 2],
    lowpass: [Biquad; 2],
    hop: usize,
    sum: f64,
    filled: usize,
    /// Mean square of each hop.
    envelope: Vec<f32>,
    previous: f64,
    frame: u64,
    /// Times, in seconds, the band-passed signal crossed zero going up.
    crossings: Vec<f64>,
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f64 * fraction).round() as usize]
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

impl LowEndAnalyzer {
    pub fn new(sample_rate: u32) -> Self {
        let rate = sample_rate.max(1) as f64;
        Self {
            sample_rate: rate,
            highpass: BUTTERWORTH_QS.map(|q| Biquad::butterworth(rate, LOW_HZ, q, true)),
            lowpass: BUTTERWORTH_QS.map(|q| Biquad::butterworth(rate, HIGH_HZ, q, false)),
            hop: ((rate / POINTS_PER_SECOND).round() as usize).max(1),
            sum: 0.0,
            filled: 0,
            envelope: Vec::new(),
            previous: 0.0,
            frame: 0,
            crossings: Vec::new(),
        }
    }

    pub fn process(&mut self, left: &[f32], right: &[f32]) {
        for (&l, &r) in left.iter().zip(right) {
            let mut y = 0.5 * (l as f64 + r as f64);
            for section in self.highpass.iter_mut().chain(self.lowpass.iter_mut()) {
                y = section.run(y);
            }
            if self.previous <= 0.0 && y > 0.0 {
                let between = -self.previous / (y - self.previous);
                self.crossings.push((self.frame as f64 - 1.0 + between) / self.sample_rate);
            }
            self.previous = y;
            self.frame += 1;
            self.sum += y * y;
            self.filled += 1;
            if self.filled == self.hop {
                self.envelope.push((self.sum / self.hop as f64) as f32);
                self.sum = 0.0;
                self.filled = 0;
            }
        }
    }

    /// The pitch a hit settles on between `from` and `to` seconds, from its
    /// zero crossings (short hits have too few cycles for a spectrum to
    /// resolve). A kick starts with a fast downward sweep, so the pitch is
    /// read from the later half of the cycles: averaged over the whole hit, a
    /// 55 Hz kick reads as 100 Hz.
    fn pitch(&self, from: f64, to: f64) -> Option<f64> {
        let first = self.crossings.partition_point(|&time| time < from);
        let last = self.crossings.partition_point(|&time| time <= to);
        let inside = &self.crossings[first..last];
        if inside.len() < 3 {
            return None;
        }
        let mut periods: Vec<f64> = inside.windows(2).map(|pair| pair[1] - pair[0]).collect();
        let settled = periods.split_off(periods.len() / 2);
        let mut settled = settled;
        settled.sort_by(f64::total_cmp);
        let period = settled[settled.len() / 2];
        Some(1.0 / period).filter(|hz| (LOW_HZ..=HIGH_HZ * 1.2).contains(hz))
    }

    /// What was heard, or None when there is no low end to speak of.
    pub fn finish(&self) -> Option<LowEnd> {
        let point_s = self.hop as f64 / self.sample_rate;
        // Smooth, then to dB.
        let mut level = Vec::with_capacity(self.envelope.len());
        let mut running = 0.0f64;
        for (index, &power) in self.envelope.iter().enumerate() {
            running += power as f64;
            if index >= SMOOTH_POINTS {
                running -= self.envelope[index - SMOOTH_POINTS] as f64;
            }
            let mean = (running / SMOOTH_POINTS.min(index + 1) as f64).max(1e-14);
            level.push(10.0 * mean.log10());
        }
        let peak = level.iter().copied().fold(f64::MIN, f64::max);
        if level.len() < SMOOTH_POINTS * 10 || peak < SILENT_DB {
            return None;
        }

        // Hits: onsets with hysteresis, over the whole programme.
        let mut onsets = Vec::new();
        let mut armed = true;
        for (index, &db) in level.iter().enumerate() {
            if armed && db > peak - ONSET_BELOW_PEAK_DB {
                onsets.push(index);
                armed = false;
            } else if db < peak - REARM_BELOW_PEAK_DB {
                armed = true;
            }
        }
        let first = *onsets.first()?;
        let end = level.iter().rposition(|&db| db > peak - SPAN_DB).map_or(level.len(), |last| last + 1);
        let span = &level[first.min(end)..end];
        // A click's splash into the band is over in a few tens of ms.
        if span.len() < MIN_SPAN_POINTS {
            return None;
        }

        let (mut holds, mut peaks) = (Vec::new(), Vec::new());
        let mut notes: Vec<(i32, usize)> = Vec::new();
        for (number, &onset) in onsets.iter().enumerate() {
            let until = onsets.get(number + 1).copied().unwrap_or(end).max(onset + 1).min(level.len());
            let hit = &level[onset..until];
            let hit_peak = hit.iter().copied().fold(f64::MIN, f64::max);
            let hold_points = hit.iter().filter(|&&db| db > hit_peak - HOLD_DB).count();
            holds.push(hold_points as f64 * point_s * 1000.0);
            peaks.push(hit_peak - peak);
            // Skip the attack's click, and stop short of the hit's end, where
            // the smoothed level still holds but the filters are ringing out.
            let from = onset as f64 * point_s + 0.01;
            let held = (hold_points.saturating_sub(2 * SMOOTH_POINTS)) as f64 * point_s;
            if let Some(hz) = self.pitch(from, from + held.max(0.04)) {
                let note = (12.0 * (hz / 440.0).log2()).round() as i32;
                match notes.iter_mut().find(|(known, _)| *known == note) {
                    Some((_, count)) => *count += 1,
                    None => notes.push((note, 1)),
                }
            }
        }
        holds.sort_by(f64::total_cmp);
        peaks.sort_by(f64::total_cmp);
        notes.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

        let mut sorted = span.to_vec();
        sorted.sort_by(f64::total_cmp);
        let typical = percentile(&sorted, 0.5);
        let near = span.iter().filter(|&&db| db > peak - HOLD_DB).count();
        Some(LowEnd {
            hits: onsets.len(),
            hits_per_s: round1(onsets.len() as f64 / (span.len() as f64 * point_s)),
            hold_ms_median: percentile(&holds, 0.5).round(),
            hold_ms_shortest: holds[0].round(),
            hold_ms_longest: holds[holds.len() - 1].round(),
            hit_level_spread_db: round1(percentile(&peaks, 0.9) - percentile(&peaks, 0.1)),
            pitches: notes
                .iter()
                .take(MAX_PITCHES)
                .map(|&(note, hits)| Pitch { hz: round1(440.0 * 2f64.powf(note as f64 / 12.0)), hits })
                .collect(),
            typical_below_peak_db: round1(peak - typical),
            loud_above_typical_db: round1(percentile(&sorted, 0.95) - typical),
            floor_below_peak_db: round1(peak - percentile(&sorted, 0.05)),
            near_peak_pct: (100.0 * near as f64 / span.len() as f64).round(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    /// Bursts of a sine, each (hz, amplitude, seconds on, seconds off), with
    /// a short fade so an edge is not a click.
    fn bursts(parts: &[(f64, f64, f64, f64)], repeats: usize) -> Vec<f32> {
        let mut out = Vec::new();
        for _ in 0..repeats {
            for &(hz, amplitude, on, off) in parts {
                let frames = (on * SR as f64) as usize;
                let fade = (0.005 * SR as f64) as usize;
                for n in 0..frames {
                    let edge = (n.min(frames - 1 - n) as f64 / fade as f64).min(1.0);
                    out.push((amplitude * edge * (2.0 * std::f64::consts::PI * hz * n as f64 / SR as f64).sin()) as f32);
                }
                out.extend(std::iter::repeat(0.0).take((off * SR as f64) as usize));
            }
        }
        out
    }

    fn measure(mono: &[f32]) -> Option<LowEnd> {
        let mut analyzer = LowEndAnalyzer::new(SR);
        analyzer.process(mono, mono);
        analyzer.finish()
    }

    #[test]
    fn sparse_even_notes_on_one_pitch_read_as_such() {
        let low = measure(&bursts(&[(55.0, 0.5, 0.6, 0.4)], 8)).unwrap();
        assert_eq!(low.hits, 8);
        assert!((low.hits_per_s - 1.0).abs() < 0.15, "{}", low.hits_per_s);
        assert!((low.hold_ms_median - 600.0).abs() < 40.0, "{}", low.hold_ms_median);
        assert!(low.hit_level_spread_db < 0.5);
        assert_eq!(low.pitches, vec![Pitch { hz: 55.0, hits: 8 }]);
        // The gaps clear and the level is flat while it plays.
        assert!(low.floor_below_peak_db > 40.0, "{}", low.floor_below_peak_db);
        assert!(low.loud_above_typical_db < 1.0, "{}", low.loud_above_typical_db);
    }

    #[test]
    fn a_busy_line_of_short_hits_on_moving_pitches_reads_differently() {
        let low = measure(&bursts(&[(55.0, 0.5, 0.1, 0.11), (55.0, 0.5, 0.1, 0.11), (65.4, 0.35, 0.17, 0.04)], 12)).unwrap();
        assert_eq!(low.hits, 36);
        assert!(low.hits_per_s > 4.0, "{}", low.hits_per_s);
        assert!((low.hold_ms_median - 100.0).abs() < 25.0, "{}", low.hold_ms_median);
        assert!(low.hold_ms_longest > 150.0);
        assert_eq!(low.pitches.len(), 2);
        assert_eq!((low.pitches[0].hz, low.pitches[0].hits), (55.0, 24));
        assert_eq!((low.pitches[1].hz, low.pitches[1].hits), (65.4, 12));
        assert!(low.hit_level_spread_db > 2.0, "{}", low.hit_level_spread_db);
    }

    #[test]
    fn a_kick_reads_as_the_pitch_it_settles_on_not_its_sweep() {
        // Each hit falls from 220 Hz to 55 Hz in its first 30 ms, then holds.
        let mut kick = Vec::new();
        for _ in 0..8 {
            let mut phase = 0.0f64;
            for n in 0..(0.2 * SR as f64) as usize {
                let t = n as f64 / SR as f64;
                let hz = 55.0 + 165.0 * (-t / 0.008).exp();
                phase += 2.0 * std::f64::consts::PI * hz / SR as f64;
                let fade = ((0.2 - t) / 0.01).clamp(0.0, 1.0).min(t / 0.001).min(1.0);
                kick.push((0.6 * fade * phase.sin()) as f32);
            }
            kick.extend(std::iter::repeat(0.0).take((0.3 * SR as f64) as usize));
        }
        let low = measure(&kick).unwrap();
        assert_eq!(low.hits, 8);
        assert_eq!(low.pitches, vec![Pitch { hz: 55.0, hits: 8 }], "{:?}", low.pitches);
    }

    #[test]
    fn trailing_silence_does_not_count_as_the_floor() {
        // A drone that never drops, then a render's silent tail.
        let mut drone = bursts(&[(50.0, 0.5, 6.0, 0.0)], 1);
        drone.extend(std::iter::repeat(0.0).take(SR as usize * 2));
        let low = measure(&drone).unwrap();
        assert_eq!(low.hits, 1);
        assert!(low.floor_below_peak_db < 3.0, "{}", low.floor_below_peak_db);
        assert!(low.near_peak_pct > 95.0);
    }

    #[test]
    fn no_low_end_is_none() {
        assert_eq!(measure(&bursts(&[(2000.0, 0.5, 0.5, 0.5)], 6)), None);
        assert_eq!(measure(&vec![0.0; SR as usize * 3]), None);
    }
}
