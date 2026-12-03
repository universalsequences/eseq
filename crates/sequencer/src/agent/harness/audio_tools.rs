//! Tools that measure audio files for the agent, which cannot hear: loudness,
//! spectral balance and low-end width as numbers (see [`crate::mix_analysis`]).
//! They read a file and answer on the turn thread; the running app is not
//! involved.

use std::path::Path;

use serde_json::{json, Value};

use super::ToolResult;
use crate::mix_analysis::{analyze_file, compare, MixReport};

pub const ANALYZE_AUDIO_TOOL: &str = "analyze_audio";
pub const COMPARE_AUDIO_TOOL: &str = "compare_audio";

/// The most timeline points a result carries: enough to see a song's
/// sections without spending the context on one number a second.
const TIMELINE_POINTS: usize = 60;

/// How long a stretch `analyze_audio` suggests as a file's densest section.
pub(super) const SUGGESTED_SECTION_S: f64 = 30.0;

/// Whether `name` is one of these tools.
pub fn is_audio_tool(name: &str) -> bool {
    [ANALYZE_AUDIO_TOOL, COMPARE_AUDIO_TOOL].contains(&name)
}

/// The audio tools' Messages API definitions.
pub fn tools() -> Vec<Value> {
    vec![
        json!({
            "name": ANALYZE_AUDIO_TOOL,
            "description": "Measure an audio file (wav, aiff, flac, mp3), e.g. one the user attached: you \
                cannot hear it, this is how you know what is in it. Returns integrated loudness (LUFS), \
                loudness range, true peak, crest, stereo correlation, and the level of six regions (sub, \
                bass, low-mid, mid, high-mid, air) with `rel_db` (level with the overall loudness taken \
                out, comparable between files) and `side_pct` (how much of the region is stereo \
                difference; low end is usually near 0). `low_end` is how the 20-140 Hz range behaves in time, \
                which a spectrum cannot show: how many separate hits a second, how long a hit holds, \
                the notes the hits sit on, how even they are (`hit_level_spread_db`, \
                `loud_above_typical_db`) and how far the level falls between them \
                (`floor_below_peak_db`). `timeline` is short-term loudness over time and \
                `loudest_section` the densest 30 s: a song's sections differ, so measure the whole file \
                first, then measure again with `from_s`/`to_s` on the section that matters (ask the user \
                which when it is not obvious; otherwise use the loudest). `bands: true` adds 31 \
                third-octave bands for placing an EQ.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "The audio file's path"},
                    "from_s": {"type": "number", "description": "Start of the range to measure, in seconds; the start of the file when omitted"},
                    "to_s": {"type": "number", "description": "End of the range, in seconds; the end of the file when omitted"},
                    "bands": {"type": "boolean", "description": "Include the third-octave bands"}
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": COMPARE_AUDIO_TOOL,
            "description": "How a mix differs from a reference track, with the two brought to the same \
                loudness first: in `regions` and `bands`, a positive `delta_db` is what the mix has too \
                much of there and a negative one what it lacks. Each region also has `vs_mid_delta_db`, the same difference \
                anchored on the mids instead of on loudness: read that one for the low end, since a \
                bass-heavy mix drags the loudness anchor with it. A band marked `minor` is far under \
                the loudest band in both files: its delta is between two things that are barely there, \
                so leave it alone. `low_end` gives each side's low end in time (see analyze_audio): \
                when the regions agree but the hits, their length, pitch or evenness do not, the \
                difference is in the part or in dynamics, not in EQ. `loudness_delta_lu` is the plain \
                loudness gap; a mastered reference is louder than an unmastered mix and that alone is not a \
                balance fault. Each side takes its own time range, so compare like with like: the mix's \
                loud section against the reference's. Differences under about 1.5 dB are within what two \
                different songs show anyway.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "mix_path": {"type": "string", "description": "The mix being judged"},
                    "mix_from_s": {"type": "number"},
                    "mix_to_s": {"type": "number"},
                    "reference_path": {"type": "string", "description": "The track it should sound like"},
                    "reference_from_s": {"type": "number"},
                    "reference_to_s": {"type": "number"},
                    "bands": {"type": "boolean", "description": "Include the third-octave band deltas"}
                },
                "required": ["mix_path", "reference_path"]
            }
        }),
    ]
}

pub fn call(name: &str, input: &Value) -> ToolResult {
    let result = match name {
        ANALYZE_AUDIO_TOOL => analyze_tool(input),
        COMPARE_AUDIO_TOOL => compare_tool(input),
        _ => Err(format!("no audio tool named {name}")),
    };
    match result {
        Ok(value) => ToolResult::ok(value.to_string()),
        Err(why) => ToolResult::error(why),
    }
}

/// The range `from`..`to` names in `input`; an omitted end is open.
fn range_arg(input: &Value, from: &str, to: &str) -> Option<(f64, f64)> {
    let (from, to) = (input[from].as_f64(), input[to].as_f64());
    (from.is_some() || to.is_some()).then(|| (from.unwrap_or(0.0), to.unwrap_or(f64::MAX)))
}

fn measure(input: &Value, path: &str, from: &str, to: &str) -> Result<MixReport, String> {
    let path = input[path].as_str().filter(|path| !path.is_empty()).ok_or_else(|| format!("`{path}` is required"))?;
    analyze_file(Path::new(path), range_arg(input, from, to))
}

/// `points` thinned to at most [`TIMELINE_POINTS`], evenly.
fn thin<T: Clone>(points: &[T]) -> Vec<T> {
    let step = (points.len() + TIMELINE_POINTS - 1) / TIMELINE_POINTS;
    points.iter().step_by(step.max(1)).cloned().collect()
}

/// `report` as a tool result: its timeline thinned and columnar, the densest
/// section named, and the third-octave bands only when `bands` asks.
pub(super) fn report_value(report: &MixReport, bands: bool) -> Value {
    let timeline = thin(&report.timeline);
    let mut value = serde_json::to_value(report).unwrap_or(Value::Null);
    value["timeline"] = json!(timeline.iter().map(|point| json!([point.t_s, point.short_term_lufs])).collect::<Vec<_>>());
    value["timeline_columns"] = json!(["t_s", "short_term_lufs"]);
    if let Some((from, to)) = report.loudest_window(SUGGESTED_SECTION_S) {
        value["loudest_section"] = json!({ "from_s": from, "to_s": to });
    }
    if !bands {
        if let Some(fields) = value.as_object_mut() {
            fields.remove("bands");
        }
    }
    value
}

fn analyze_tool(input: &Value) -> Result<Value, String> {
    let report = measure(input, "path", "from_s", "to_s")?;
    Ok(report_value(&report, input["bands"].as_bool() == Some(true)))
}

fn compare_tool(input: &Value) -> Result<Value, String> {
    let mix = measure(input, "mix_path", "mix_from_s", "mix_to_s").map_err(|why| format!("mix: {why}"))?;
    let reference = measure(input, "reference_path", "reference_from_s", "reference_to_s")
        .map_err(|why| format!("reference: {why}"))?;
    let diff = compare(&mix, &reference)?;
    let mut value = serde_json::to_value(&diff).map_err(|error| error.to_string())?;
    value["mix"] = json!({ "from_s": mix.from_s, "to_s": mix.to_s, "integrated_lufs": mix.integrated_lufs });
    value["reference"] =
        json!({ "from_s": reference.from_s, "to_s": reference.to_s, "integrated_lufs": reference.integrated_lufs });
    value["low_end"] = json!({ "mix": mix.low_end, "reference": reference.low_end });
    if input["bands"].as_bool() != Some(true) {
        value.as_object_mut().expect("a diff is an object").remove("bands");
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    /// A stereo WAV of summed sines, each (hz, amplitude), in a fresh folder.
    fn write_wav(name: &str, sections: &[(&[(f64, f64)], f64)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("eseq-audio-tools-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let spec = hound::WavSpec { channels: 2, sample_rate: SR, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        let mut n = 0u64;
        for (parts, seconds) in sections {
            for _ in 0..(seconds * SR as f64) as usize {
                let sample: f64 = parts
                    .iter()
                    .map(|&(hz, amplitude)| amplitude * (2.0 * std::f64::consts::PI * hz * n as f64 / SR as f64).sin())
                    .sum();
                writer.write_sample(sample as f32).unwrap();
                writer.write_sample(sample as f32).unwrap();
                n += 1;
            }
        }
        writer.finalize().unwrap();
        path
    }

    fn text(result: &ToolResult) -> Value {
        serde_json::from_str(result.content[0]["text"].as_str().unwrap()).unwrap_or_else(|_| result.content[0]["text"].clone())
    }

    #[test]
    fn analyze_audio_measures_a_file_and_a_range_of_it() {
        let path = write_wav("sections.wav", &[(&[(1000.0, 0.01)], 20.0), (&[(1000.0, 0.1)], 40.0)]);
        let whole = call(ANALYZE_AUDIO_TOOL, &json!({ "path": path }));
        assert!(!whole.is_error);
        let whole = text(&whole);
        assert_eq!(whole["file_duration_s"], 60.0);
        assert!(whole.get("bands").is_none());
        assert_eq!(whole["groups"].as_array().unwrap().len(), 6);
        // One point a second would be 58: all fit.
        assert_eq!(whole["timeline"].as_array().unwrap().len(), 58);
        let from = whole["loudest_section"]["from_s"].as_f64().unwrap();
        assert!(from >= 20.0, "loudest section starts at {from}");

        let quiet = text(&call(ANALYZE_AUDIO_TOOL, &json!({ "path": path, "to_s": 20, "bands": true })));
        assert!((quiet["integrated_lufs"].as_f64().unwrap() + 40.0).abs() < 0.3);
        assert_eq!(quiet["bands"].as_array().unwrap().len(), 31);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn compare_audio_names_the_heavy_low_end() {
        let reference = write_wav("reference.wav", &[(&[(50.0, 0.02), (1000.0, 0.2)], 8.0)]);
        let mix = write_wav("mix.wav", &[(&[(50.0, 0.02), (1000.0, 0.1)], 8.0)]);
        let diff = text(&call(COMPARE_AUDIO_TOOL, &json!({ "mix_path": mix, "reference_path": reference })));
        let sub = diff["regions"].as_array().unwrap().iter().find(|region| region["name"] == "sub").unwrap();
        assert!((sub["delta_db"].as_f64().unwrap() - 6.0).abs() < 0.5, "{sub}");
        assert!((diff["loudness_delta_lu"].as_f64().unwrap() + 6.0).abs() < 0.5);
        assert!(diff.get("bands").is_none());
        // Both are steady drones: one hit each, on the same note.
        assert_eq!(diff["low_end"]["mix"]["hits"], 1);
        assert_eq!(diff["low_end"]["reference"]["pitches"][0]["hz"], 49.0);
        let _ = std::fs::remove_file(reference);
        let _ = std::fs::remove_file(mix);
    }

    #[test]
    fn a_long_timeline_is_thinned() {
        let points: Vec<usize> = (0..300).collect();
        let thinned = thin(&points);
        assert_eq!(thinned.len(), TIMELINE_POINTS);
        assert_eq!((thinned[0], thinned[1]), (0, 5));
        assert!(thin::<usize>(&[]).is_empty());
    }

    #[test]
    fn a_missing_file_or_path_is_an_error_the_agent_can_read() {
        assert!(call(ANALYZE_AUDIO_TOOL, &json!({})).is_error);
        let missing = call(COMPARE_AUDIO_TOOL, &json!({ "mix_path": "/nope/mix.wav", "reference_path": "/nope/ref.wav" }));
        assert!(missing.is_error);
        assert!(missing.content[0]["text"].as_str().unwrap().starts_with("mix: "));
    }
}
