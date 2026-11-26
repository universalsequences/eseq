//! A whole programme, or one time range of it, measured into a compact report
//! a model can read, and two reports compared at matched loudness.

use std::path::Path;

use serde::Serialize;

use super::bands::{band_edges_hz, BandAnalyzer, BAND_CENTRES_HZ, BAND_COUNT};
use super::loudness::{power_db, LoudnessMeter};
use super::low_end::{LowEnd, LowEndAnalyzer};

/// What silence reads as, so a report never carries a non-finite number.
const FLOOR_DB: f64 = -120.0;

/// The broad regions a mix decision is made in, as runs of third-octave
/// bands: (name, first band, last band).
const GROUPS: [(&str, usize, usize); 6] = [
    ("sub", 0, 4),
    ("bass", 5, 7),
    ("low-mid", 8, 11),
    ("mid", 12, 20),
    ("high-mid", 21, 25),
    ("air", 26, 30),
];

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Band {
    /// Nominal third-octave centre.
    pub hz: f64,
    /// Left plus right power in the band, dB re full scale.
    pub db: f64,
    /// Share of the band's power that is side (L-R), 0..100. Near zero is mono.
    pub side_pct: f64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Group {
    pub name: &'static str,
    pub lo_hz: f64,
    pub hi_hz: f64,
    pub db: f64,
    /// `db` less the integrated loudness: the region's level with the
    /// programme's overall loudness taken out, comparable across programmes.
    pub rel_db: f64,
    pub side_pct: f64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct TimelinePoint {
    /// Centre of the 3 s window, in seconds from the start of the file.
    pub t_s: f64,
    pub short_term_lufs: f64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct MixReport {
    pub sample_rate: u32,
    /// The range measured, in seconds from the start of the file.
    pub from_s: f64,
    pub to_s: f64,
    /// Length of the whole file, whatever range was measured.
    pub file_duration_s: f64,
    pub integrated_lufs: f64,
    pub loudness_range_lu: f64,
    pub max_momentary_lufs: f64,
    pub max_short_term_lufs: f64,
    pub true_peak_dbtp: f64,
    pub sample_peak_dbfs: f64,
    pub rms_dbfs: f64,
    pub crest_db: f64,
    pub correlation: f64,
    pub groups: Vec<Group>,
    pub bands: Vec<Band>,
    /// Short-term loudness once a second over the measured range: where the
    /// loud and quiet sections are.
    pub timeline: Vec<TimelinePoint>,
    /// How the low end behaves in time; absent when there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub low_end: Option<LowEnd>,
}

fn round(value: f64, places: i32) -> f64 {
    let scale = 10f64.powi(places);
    let value = if value.is_finite() { value } else { FLOOR_DB };
    (value.max(FLOOR_DB) * scale).round() / scale
}

fn side_pct(mid: f64, side: f64) -> f64 {
    if mid + side > 0.0 {
        round(100.0 * side / (mid + side), 1)
    } else {
        0.0
    }
}

/// Measure interleaved stereo `samples`, or the seconds `range` of them.
pub fn analyze(samples: &[f32], sample_rate: u32, range: Option<(f64, f64)>) -> Result<MixReport, String> {
    if sample_rate == 0 {
        return Err("audio has no sample rate".into());
    }
    let total_frames = samples.len() / 2;
    let rate = sample_rate as f64;
    let file_duration = total_frames as f64 / rate;
    let (from, to) = match range {
        Some((from, to)) => {
            if !(from.is_finite() && to.is_finite()) || to <= from {
                return Err(format!("range {from}..{to} s is empty"));
            }
            let first = ((from.max(0.0) * rate) as usize).min(total_frames);
            let last = ((to * rate).ceil() as usize).min(total_frames);
            (first, last)
        }
        None => (0, total_frames),
    };
    if to <= from {
        return Err(format!("no audio in that range: the file is {file_duration:.2} s long"));
    }

    let mut meter = LoudnessMeter::new(sample_rate);
    let mut bands = BandAnalyzer::new(sample_rate);
    let mut low_end = LowEndAnalyzer::new(sample_rate);
    let mut timeline = Vec::new();
    let second = sample_rate as usize;
    let mut left = vec![0.0f32; second];
    let mut right = vec![0.0f32; second];
    let mut done = from;
    for chunk in samples[from * 2..to * 2].chunks(second * 2) {
        let frames = chunk.len() / 2;
        for (frame, pair) in chunk.chunks_exact(2).enumerate() {
            left[frame] = pair[0];
            right[frame] = pair[1];
        }
        meter.process(&left[..frames], &right[..frames]);
        bands.process(&left[..frames], &right[..frames]);
        low_end.process(&left[..frames], &right[..frames]);
        done += frames;
        if meter.short_term_ready() {
            timeline.push(TimelinePoint {
                t_s: round(done as f64 / rate - 1.5, 2),
                short_term_lufs: round(meter.short_term(), 1),
            });
        }
    }
    Ok(build_report(
        &meter,
        &mut bands,
        sample_rate,
        (from as f64 / rate, to as f64 / rate),
        file_duration,
        timeline,
        low_end.finish(),
    ))
}

/// The report of what `meter` and `bands` have heard: `range` is the stretch
/// of the programme they were fed, in seconds.
pub fn build_report(
    meter: &LoudnessMeter,
    bands: &mut BandAnalyzer,
    sample_rate: u32,
    range: (f64, f64),
    file_duration: f64,
    timeline: Vec<TimelinePoint>,
    low_end: Option<LowEnd>,
) -> MixReport {
    bands.finish();

    let integrated = meter.integrated();
    let powers: Vec<(f64, f64)> = (0..BAND_COUNT).map(|band| bands.band_power(band)).collect();
    let band_rows = powers
        .iter()
        .enumerate()
        .map(|(band, &(mid, side))| Band {
            hz: BAND_CENTRES_HZ[band],
            db: round(power_db(2.0 * (mid + side)), 1),
            side_pct: side_pct(mid, side),
        })
        .collect();
    let groups = GROUPS
        .iter()
        .map(|&(name, first, last)| {
            let mid: f64 = powers[first..=last].iter().map(|power| power.0).sum();
            let side: f64 = powers[first..=last].iter().map(|power| power.1).sum();
            let db = power_db(2.0 * (mid + side));
            Group {
                name,
                lo_hz: round(band_edges_hz(first).0, 0),
                hi_hz: round(band_edges_hz(last).1, 0),
                db: round(db, 1),
                rel_db: if db.is_finite() && integrated.is_finite() { round(db - integrated, 1) } else { FLOOR_DB },
                side_pct: side_pct(mid, side),
            }
        })
        .collect();

    MixReport {
        sample_rate,
        from_s: round(range.0, 3),
        to_s: round(range.1, 3),
        file_duration_s: round(file_duration, 3),
        integrated_lufs: round(integrated, 1),
        loudness_range_lu: round(meter.loudness_range(), 1),
        max_momentary_lufs: round(meter.max_momentary(), 1),
        max_short_term_lufs: round(meter.max_short_term(), 1),
        true_peak_dbtp: round(meter.true_peak_db(), 1),
        sample_peak_dbfs: round(meter.sample_peak_db(), 1),
        rms_dbfs: round(meter.rms_db(), 1),
        crest_db: round(meter.crest_db(), 1),
        correlation: round(meter.correlation(), 2),
        groups,
        bands: band_rows,
        timeline,
        low_end,
    }
}

/// Decode the audio file at `path` (wav, aiff, flac, mp3) and measure it, or
/// the seconds `range` of it.
pub fn analyze_file(path: &Path, range: Option<(f64, f64)>) -> Result<MixReport, String> {
    let decoded = crate::sample_import::decode_audio_file(path)?;
    let stereo = crate::instruments::sample_core::fold_to_stereo(&decoded.samples, decoded.channels.max(1) as usize);
    analyze(&stereo, decoded.sample_rate, range)
}

impl MixReport {
    /// The `seconds`-long stretch with the highest loudness, as a range to
    /// measure again: a programme's densest section without anyone naming it.
    /// None when the report covers less than that.
    pub fn loudest_window(&self, seconds: f64) -> Option<(f64, f64)> {
        let span = (seconds.round() as usize).max(1);
        if self.timeline.len() < span {
            return None;
        }
        let energy: Vec<f64> =
            self.timeline.iter().map(|point| 10f64.powf((point.short_term_lufs + 0.691) / 10.0)).collect();
        let (start, _) = energy
            .windows(span)
            .map(|window| window.iter().sum::<f64>())
            .enumerate()
            .fold((0, f64::MIN), |best, (start, sum)| if sum > best.1 { (start, sum) } else { best });
        // Each point is the centre of a 3 s window at a 1 s hop.
        let from = (self.timeline[start].t_s - 0.5).max(self.from_s);
        Some((from, (from + seconds).min(self.to_s)))
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct RegionDelta {
    pub name: &'static str,
    pub lo_hz: f64,
    pub hi_hz: f64,
    /// Positive: the mix has more here than the reference at the same loudness.
    pub delta_db: f64,
    /// The same difference with each programme's mid region as the anchor
    /// instead of its loudness: how the region sits against the mids. When
    /// the low end is most of a mix's loudness, `delta_db` moves little as
    /// the low end changes and this is the number to read.
    pub vs_mid_delta_db: f64,
    pub mix_side_pct: f64,
    pub reference_side_pct: f64,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct BandDelta {
    pub hz: f64,
    pub delta_db: f64,
    /// How far this band sits under the mix's loudest band.
    pub mix_below_peak_db: f64,
    /// Far under the loudest band in both programmes: a large delta here
    /// is between two things that are barely there, and not worth an EQ.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub minor: bool,
}

/// How a mix differs from a reference, with the two brought to the same
/// integrated loudness first: positive numbers are what the mix has too much
/// of. A reference is usually mastered and the mix is not, so the loudness
/// gap itself is reported apart and is not a fault of the balance.
///
/// Integrated loudness is the anchor, and K-weighting hears little below
/// 100 Hz, so a mix whose only fault is heavy lows shows as a positive low
/// end with the rest near zero. A band that carries a large part of the
/// loudness shifts the anchor instead: one very hot midrange region reads as
/// a smaller excess there plus a small deficit everywhere else. A mix that is
/// nearly all low end does the same from below, which is what each region's
/// `vs_mid_delta_db` is for.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct MixDiff {
    /// Mix minus reference integrated loudness.
    pub loudness_delta_lu: f64,
    pub crest_delta_db: f64,
    pub loudness_range_delta_lu: f64,
    pub regions: Vec<RegionDelta>,
    pub bands: Vec<BandDelta>,
}

/// A band this far under the loudest band, in both programmes, is minor.
const MINOR_BELOW_PEAK_DB: f64 = 24.0;

/// The region every other is weighed against in `vs_mid_delta_db`.
const MID_REGION: &str = "mid";

/// Levels under this in both programmes are noise floor, not balance.
const COMPARE_FLOOR_DB: f64 = -90.0;

fn matched_delta(mix_db: f64, mix_lufs: f64, reference_db: f64, reference_lufs: f64) -> f64 {
    if mix_db < COMPARE_FLOOR_DB && reference_db < COMPARE_FLOOR_DB {
        return 0.0;
    }
    round((mix_db.max(COMPARE_FLOOR_DB) - mix_lufs) - (reference_db.max(COMPARE_FLOOR_DB) - reference_lufs), 1)
}

pub fn compare(mix: &MixReport, reference: &MixReport) -> Result<MixDiff, String> {
    for (name, report) in [("mix", mix), ("reference", reference)] {
        if report.integrated_lufs <= FLOOR_DB {
            return Err(format!("the {name} is silent over the measured range"));
        }
    }
    let (mix_lufs, reference_lufs) = (mix.integrated_lufs, reference.integrated_lufs);
    let mid_of = |report: &MixReport| report.groups.iter().find(|group| group.name == MID_REGION).map_or(FLOOR_DB, |group| group.db);
    let (mix_mid, reference_mid) = (mid_of(mix), mid_of(reference));
    let loudest = |report: &MixReport| report.bands.iter().map(|band| band.db).fold(FLOOR_DB, f64::max);
    let (mix_top, reference_top) = (loudest(mix), loudest(reference));
    Ok(MixDiff {
        loudness_delta_lu: round(mix_lufs - reference_lufs, 1),
        crest_delta_db: round(mix.crest_db - reference.crest_db, 1),
        loudness_range_delta_lu: round(mix.loudness_range_lu - reference.loudness_range_lu, 1),
        regions: mix
            .groups
            .iter()
            .zip(&reference.groups)
            .map(|(ours, theirs)| RegionDelta {
                name: ours.name,
                lo_hz: ours.lo_hz,
                hi_hz: ours.hi_hz,
                delta_db: matched_delta(ours.db, mix_lufs, theirs.db, reference_lufs),
                vs_mid_delta_db: matched_delta(ours.db, mix_mid, theirs.db, reference_mid),
                mix_side_pct: ours.side_pct,
                reference_side_pct: theirs.side_pct,
            })
            .collect(),
        bands: mix
            .bands
            .iter()
            .zip(&reference.bands)
            .map(|(ours, theirs)| BandDelta {
                hz: ours.hz,
                delta_db: matched_delta(ours.db, mix_lufs, theirs.db, reference_lufs),
                mix_below_peak_db: round(mix_top - ours.db, 1),
                minor: mix_top - ours.db > MINOR_BELOW_PEAK_DB && reference_top - theirs.db > MINOR_BELOW_PEAK_DB,
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    /// Interleaved stereo of summed sines, each (hz, amplitude), mono.
    fn mix_of(parts: &[(f64, f64)], seconds: f64) -> Vec<f32> {
        (0..(seconds * SR as f64) as usize)
            .flat_map(|n| {
                let sample: f64 = parts
                    .iter()
                    .map(|&(hz, amplitude)| amplitude * (2.0 * std::f64::consts::PI * hz * n as f64 / SR as f64).sin())
                    .sum();
                [sample as f32, sample as f32]
            })
            .collect()
    }

    fn region<'a>(diff: &'a MixDiff, name: &str) -> &'a RegionDelta {
        diff.regions.iter().find(|region| region.name == name).unwrap()
    }

    #[test]
    fn a_report_reads_loudness_peak_and_where_the_energy_is() {
        let report = analyze(&mix_of(&[(1000.0, 0.1)], 10.0), SR, None).unwrap();
        assert!((report.integrated_lufs + 20.0).abs() < 0.2, "{}", report.integrated_lufs);
        assert!((report.sample_peak_dbfs + 20.0).abs() < 0.1);
        assert!((report.crest_db - 3.0).abs() < 0.1);
        assert_eq!(report.correlation, 1.0);
        assert_eq!(report.file_duration_s, 10.0);
        let loudest = report.groups.iter().max_by(|a, b| a.db.total_cmp(&b.db)).unwrap();
        assert_eq!(loudest.name, "mid");
        assert_eq!(loudest.side_pct, 0.0);
        assert_eq!(report.bands.len(), BAND_COUNT);
        // One point a second once the first 3 s window is full.
        assert_eq!(report.timeline.len(), 8);
        assert_eq!(report.timeline[0].t_s, 1.5);
        // Serialises with no nulls: silence in a band is the floor, not NaN.
        assert!(!serde_json::to_string(&report).unwrap().contains("null"));
    }

    #[test]
    fn the_regions_tile_the_bands() {
        assert_eq!(GROUPS[0].1, 0);
        assert_eq!(GROUPS[GROUPS.len() - 1].2, BAND_COUNT - 1);
        for pair in GROUPS.windows(2) {
            assert_eq!(pair[0].2 + 1, pair[1].1);
        }
    }

    #[test]
    fn a_range_measures_only_that_part_of_the_file() {
        let mut audio = mix_of(&[(1000.0, 0.01)], 10.0);
        audio.extend(mix_of(&[(1000.0, 0.1)], 10.0));
        let quiet = analyze(&audio, SR, Some((0.0, 10.0))).unwrap();
        let loud = analyze(&audio, SR, Some((10.0, 20.0))).unwrap();
        assert!((quiet.integrated_lufs + 40.0).abs() < 0.2, "{}", quiet.integrated_lufs);
        assert!((loud.integrated_lufs + 20.0).abs() < 0.2, "{}", loud.integrated_lufs);
        assert_eq!((loud.from_s, loud.to_s, loud.file_duration_s), (10.0, 20.0, 20.0));
        // Timeline times are file times, not times within the range.
        assert_eq!(loud.timeline[0].t_s, 11.5);
        assert!(analyze(&audio, SR, Some((30.0, 40.0))).is_err());
        assert!(analyze(&audio, SR, Some((5.0, 5.0))).is_err());
    }

    #[test]
    fn the_loudest_window_finds_the_loud_section() {
        let mut audio = mix_of(&[(1000.0, 0.01)], 20.0);
        audio.extend(mix_of(&[(1000.0, 0.1)], 10.0));
        audio.extend(mix_of(&[(1000.0, 0.01)], 20.0));
        let report = analyze(&audio, SR, None).unwrap();
        let (from, to) = report.loudest_window(8.0).unwrap();
        assert!(from >= 20.0 && to <= 30.5, "{from}..{to}");
        assert_eq!(to - from, 8.0);
        assert_eq!(report.loudest_window(600.0), None);
    }

    #[test]
    fn a_heavier_low_end_shows_as_a_positive_delta_at_matched_loudness() {
        let reference = analyze(&mix_of(&[(50.0, 0.02), (1000.0, 0.2)], 10.0), SR, None).unwrap();
        // The same balance with the sub 6 dB hotter, and the whole mix 9 dB
        // quieter as an unmastered project would be.
        let mix = analyze(&mix_of(&[(50.0, 0.04 * 0.355), (1000.0, 0.2 * 0.355)], 10.0), SR, None).unwrap();
        let diff = compare(&mix, &reference).unwrap();
        assert!((diff.loudness_delta_lu + 9.0).abs() < 0.3, "{}", diff.loudness_delta_lu);
        assert!((region(&diff, "sub").delta_db - 6.0).abs() < 0.4, "{}", region(&diff, "sub").delta_db);
        assert!(region(&diff, "mid").delta_db.abs() < 0.3, "{}", region(&diff, "mid").delta_db);
        let band_50 = diff.bands.iter().find(|band| band.hz == 50.0).unwrap();
        assert!((band_50.delta_db - 6.0).abs() < 0.4);
        // Regions with nothing in either programme are not a difference.
        assert_eq!(region(&diff, "air").delta_db, 0.0);
    }

    #[test]
    fn a_band_barely_there_in_both_is_marked_minor() {
        let reference = analyze(&mix_of(&[(25.0, 0.0005), (50.0, 0.3), (1000.0, 0.1)], 10.0), SR, None).unwrap();
        // Ten dB more of something 46 dB under the kick is still nothing.
        let mix = analyze(&mix_of(&[(25.0, 0.0016), (50.0, 0.3), (1000.0, 0.1)], 10.0), SR, None).unwrap();
        let diff = compare(&mix, &reference).unwrap();
        let band = |hz: f64| diff.bands.iter().find(|band| band.hz == hz).unwrap();
        assert!(band(25.0).delta_db > 8.0, "{}", band(25.0).delta_db);
        assert!(band(25.0).minor);
        assert!(band(25.0).mix_below_peak_db > 40.0);
        assert!(!band(50.0).minor);
        assert_eq!(band(50.0).mix_below_peak_db, 0.0);
    }

    #[test]
    fn a_region_is_also_weighed_against_the_mids() {
        // Low end 6 dB hotter against the same mids, in a mix it dominates.
        let reference = analyze(&mix_of(&[(50.0, 0.2), (1000.0, 0.02)], 10.0), SR, None).unwrap();
        let mix = analyze(&mix_of(&[(50.0, 0.4), (1000.0, 0.02)], 10.0), SR, None).unwrap();
        let diff = compare(&mix, &reference).unwrap();
        assert!((region(&diff, "sub").vs_mid_delta_db - 6.0).abs() < 0.3, "{}", region(&diff, "sub").vs_mid_delta_db);
        assert_eq!(region(&diff, "mid").vs_mid_delta_db, 0.0);
        // The low end carries the loudness, so the loudness anchor hides most of it.
        assert!(region(&diff, "sub").delta_db < 3.0, "{}", region(&diff, "sub").delta_db);
    }

    #[test]
    fn a_report_carries_the_low_end_in_time_only_when_there_is_one() {
        let bass = analyze(&mix_of(&[(55.0, 0.3)], 6.0), SR, None).unwrap();
        assert_eq!(bass.low_end.as_ref().map(|low| low.hits), Some(1));
        let none = analyze(&mix_of(&[(1000.0, 0.3)], 6.0), SR, None).unwrap();
        assert_eq!(none.low_end, None);
        assert!(!serde_json::to_string(&none).unwrap().contains("low_end"));
    }

    #[test]
    fn wide_low_end_is_reported_against_a_mono_reference() {
        let reference = analyze(&mix_of(&[(60.0, 0.2)], 6.0), SR, None).unwrap();
        // Left only: half the power is side.
        let wide: Vec<f32> =
            mix_of(&[(60.0, 0.2)], 6.0).chunks_exact(2).flat_map(|pair| [pair[0], 0.0]).collect();
        let mix = analyze(&wide, SR, None).unwrap();
        let diff = compare(&mix, &reference).unwrap();
        let bass = region(&diff, "bass");
        assert_eq!(bass.reference_side_pct, 0.0);
        assert!((bass.mix_side_pct - 50.0).abs() < 1.0, "{}", bass.mix_side_pct);
    }

    #[test]
    fn comparing_against_silence_is_an_error() {
        let silence = analyze(&vec![0.0f32; SR as usize * 8], SR, None).unwrap();
        let tone = analyze(&mix_of(&[(1000.0, 0.1)], 8.0), SR, None).unwrap();
        assert_eq!(silence.integrated_lufs, FLOOR_DB);
        assert!(compare(&tone, &silence).is_err());
    }
}
