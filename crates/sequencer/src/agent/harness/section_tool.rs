//! Asking the user which part of an audio file to work from. The agent can
//! pick a section by loudness, but only the user knows which part of a
//! reference they mean: the tool puts the file's waveform in the pane and
//! waits for them to drag a range over it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

use super::audio_tools::SUGGESTED_SECTION_S;
use super::{lock, Shared, ToolResult};
use crate::mix_analysis::analyze;

pub const ASK_SECTION_TOOL: &str = "ask_section";

/// A question waiting in the pane: the file, as a waveform, and the range
/// offered to start from.
#[derive(Clone, Debug)]
pub struct SectionQuestion {
    pub id: u64,
    pub path: PathBuf,
    pub prompt: String,
    pub sample_rate: u32,
    pub frames: usize,
    pub duration_s: f64,
    /// The file decoded to interleaved stereo, for the pane to draw and play.
    pub stereo: std::sync::Arc<Vec<f32>>,
    /// The range selected when the question opens: the loudest stretch.
    pub suggested: (f64, f64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SectionAnswer {
    /// Seconds from the start of the file.
    Range(f64, f64),
    /// The user left the choice to the agent.
    Skipped,
}

pub fn tools() -> Vec<Value> {
    vec![json!({
        "name": ASK_SECTION_TOOL,
        "description": "Ask the user which part of an audio file to work from: the pane shows them its \
            waveform with the loudest 30 s selected, they drag the range they mean and confirm. \
            Returns the range in seconds for analyze_audio and compare_audio, or that they left the \
            choice to you. It waits for the user, so use it when the section matters and is not \
            obvious (a reference whose verse and chorus differ), not for every file.",
        "input_schema": {
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "The audio file's path"},
                "question": {"type": "string", "description": "What to ask, in a few words, e.g. \"Which part of the reference should the mix match?\""}
            },
            "required": ["path"]
        }
    })]
}

/// The audio file at `path`, or the seconds `range` of it, as interleaved
/// stereo with its sample rate: for the pane to play what a tool measured.
pub fn decode_stereo_range(path: &Path, range: Option<(f64, f64)>) -> Result<(Vec<f32>, u32), String> {
    let decoded = crate::sample_import::decode_audio_file(path)?;
    let stereo = crate::instruments::sample_core::fold_to_stereo(&decoded.samples, decoded.channels.max(1) as usize);
    let frames = stereo.len() / 2;
    let rate = decoded.sample_rate as f64;
    let (from, to) = match range {
        Some((from, to)) => (((from.max(0.0) * rate) as usize).min(frames), ((to.max(0.0) * rate) as usize).min(frames)),
        None => (0, frames),
    };
    if to <= from {
        return Err("nothing to play in that range".to_string());
    }
    Ok((stereo[from * 2..to * 2].to_vec(), decoded.sample_rate))
}

pub(super) fn question_for(path: &Path, prompt: &str) -> Result<SectionQuestion, String> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let decoded = crate::sample_import::decode_audio_file(path)?;
    let stereo = crate::instruments::sample_core::fold_to_stereo(&decoded.samples, decoded.channels.max(1) as usize);
    let frames = stereo.len() / 2;
    if frames == 0 || decoded.sample_rate == 0 {
        return Err(format!("{} holds no audio", path.display()));
    }
    let duration_s = frames as f64 / decoded.sample_rate as f64;
    let suggested = analyze(&stereo, decoded.sample_rate, None)
        .ok()
        .and_then(|report| report.loudest_window(SUGGESTED_SECTION_S.min(duration_s)))
        .unwrap_or((0.0, duration_s));
    Ok(SectionQuestion {
        id: NEXT.fetch_add(1, Ordering::Relaxed),
        path: path.to_path_buf(),
        prompt: prompt.to_string(),
        sample_rate: decoded.sample_rate,
        frames,
        duration_s,
        stereo: std::sync::Arc::new(stereo),
        suggested,
    })
}

pub(super) fn call(shared: &Shared, input: &Value) -> ToolResult {
    let Some(path) = input["path"].as_str().filter(|path| !path.is_empty()) else {
        return ToolResult::error("`path` is required");
    };
    let prompt = input["question"].as_str().map(str::trim).filter(|prompt| !prompt.is_empty()).unwrap_or("Which part of this should I work from?");
    let question = match question_for(Path::new(path), prompt) {
        Ok(question) => question,
        Err(why) => return ToolResult::error(why),
    };
    let (id, duration) = (question.id, question.duration_s);
    *lock(&shared.answer) = None;
    *lock(&shared.question) = Some(question);
    lock(&shared.transcript).touch();
    let answer = loop {
        let answered = lock(&shared.answer).take();
        match answered {
            Some((answered, answer)) if answered == id => break Some(answer),
            _ => {}
        }
        if shared.cancel.load(Ordering::Relaxed) {
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    *lock(&shared.question) = None;
    lock(&shared.transcript).touch();
    match answer {
        None => ToolResult::error("Stopped."),
        Some(SectionAnswer::Skipped) => ToolResult::ok("The user left the choice to you: use the loudest section, or the whole file."),
        Some(SectionAnswer::Range(from, to)) => {
            let (from, to) = (from.min(to).clamp(0.0, duration), from.max(to).clamp(0.0, duration));
            let round = |seconds: f64| (seconds * 100.0).round() / 100.0;
            ToolResult::ok(json!({ "from_s": round(from), "to_s": round(to), "file_duration_s": round(duration) }).to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_draws_the_file_and_suggests_its_loudest_part() {
        let dir = std::env::temp_dir().join(format!("eseq-section-tool-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("reference.wav");
        let spec = hound::WavSpec { channels: 1, sample_rate: 8_000, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        // 40 s quiet, 40 s loud.
        for n in 0..640_000u32 {
            let amplitude = if n < 320_000 { 0.01 } else { 0.5 };
            writer.write_sample(amplitude * (n as f32 * 0.5).sin()).unwrap();
        }
        writer.finalize().unwrap();
        let question = question_for(&path, "Which part?").unwrap();
        assert_eq!(question.duration_s, 80.0);
        assert_eq!(question.stereo.len(), question.frames * 2, "mono is drawn and played as stereo");
        assert!(question.suggested.0 >= 39.0, "{:?}", question.suggested);
        assert_eq!(question.suggested.1 - question.suggested.0, 30.0);
        assert!(question_for(&dir.join("missing.wav"), "?").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
