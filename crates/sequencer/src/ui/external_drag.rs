//! Prepare local audio files for native OS drag-and-drop out of `metal_seq`
//! into external apps (Ableton Live, Finder, Logic, etc.).
//!
//! Sample-library entries live in a content-addressed store under
//! `samples/<sha256>.<wav|flac>`, and factory/package samples live inside the
//! read-only content tree. Handing those paths straight to a DAW would both show
//! raw SHA-256 hashes as clip names and let DAWs such as Ableton Live drop
//! `.asd` analysis sidecars inside `samples/` or the git checkout. Staging a
//! named copy under `app_paths::drag_exports_dir()` avoids both problems while
//! staying persistent so saved DAW sets keep resolving the file.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use eseqlisp::vm::Value;
use sha2::{Digest, Sha256};

const MAX_STEM_CHARS: usize = 120;
const KEY_HEX_LEN: usize = 16;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Resolve a `:drag-type "sample"` widget payload to a readable, persistent
/// staged file ready for OS file drag-and-drop.
pub(crate) fn prepare_sample_drag_file(payload: &Value) -> Result<PathBuf, String> {
    let raw_path = extract_sample_path(payload)
        .ok_or_else(|| "This sample has no file path to drag".to_string())?;
    let resolved = sequencer::app_paths::resolve_sample_ref(Path::new(&raw_path));
    let preferred_name = extract_sample_display_name(payload)
        .or_else(|| sequencer::sample_db::display_title_for_sample_path(&resolved));
    stage_sample_file_in(
        &resolved,
        preferred_name.as_deref(),
        &sequencer::app_paths::drag_exports_dir(),
    )
}

fn map_non_empty_string(payload: &Value, key: &str) -> Option<String> {
    let Value::Map(map) = payload else {
        return None;
    };
    let value = map.get(key)?;
    match &*value.borrow() {
        Value::String(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        _ => None,
    }
}

fn extract_sample_path(payload: &Value) -> Option<String> {
    match payload {
        Value::String(path) => {
            let trimmed = path.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        Value::Map(_) => map_non_empty_string(payload, "path"),
        _ => None,
    }
}

fn extract_sample_display_name(payload: &Value) -> Option<String> {
    map_non_empty_string(payload, "label").or_else(|| map_non_empty_string(payload, "title"))
}

const STRIP_AUDIO_EXTENSIONS: &[&str] = &["wav", "flac", "aif", "aiff", "mp3", "m4a", "ogg"];

fn sanitize_filename_stem(raw: &str, actual_extension: Option<&str>) -> String {
    let mut trimmed = raw.trim();
    if let Some((prefix, suffix)) = trimmed.rsplit_once('.') {
        if !prefix.trim().is_empty()
            && (actual_extension.is_some_and(|ext| suffix.eq_ignore_ascii_case(ext))
                || STRIP_AUDIO_EXTENSIONS
                    .iter()
                    .any(|known| suffix.eq_ignore_ascii_case(known)))
        {
            trimmed = prefix.trim();
        }
    }

    let mut cleaned = String::with_capacity(trimmed.len().min(MAX_STEM_CHARS));
    let mut prev_space = false;
    for ch in trimmed.chars() {
        let forbidden = ch.is_control()
            || matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|');
        let mapped = if forbidden || ch.is_whitespace() { ' ' } else { ch };
        if mapped == ' ' {
            if !prev_space && !cleaned.is_empty() {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(mapped);
            prev_space = false;
        }
    }

    let trimmed = cleaned.trim_matches(|ch: char| ch == ' ' || ch == '.');
    let truncated: String = trimmed.chars().take(MAX_STEM_CHARS).collect();
    let final_stem = truncated.trim_matches(|ch: char| ch == ' ' || ch == '.');
    if final_stem.is_empty() {
        "sample".to_string()
    } else {
        final_stem.to_string()
    }
}

fn staging_bucket_key(source_path: &Path) -> (String, bool) {
    if let Some(stem) = source_path.file_stem().and_then(|s| s.to_str()) {
        if sequencer::sample_db::is_content_hash(stem) {
            return (stem[..KEY_HEX_LEN].to_string(), true);
        }
    }
    let identity = fs::canonicalize(source_path).unwrap_or_else(|_| source_path.to_path_buf());
    let digest = Sha256::digest(identity.to_string_lossy().as_bytes());
    let mut hex = String::with_capacity(KEY_HEX_LEN);
    for byte in &digest[..KEY_HEX_LEN / 2] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    (hex, false)
}

fn staged_copy_is_fresh(
    source_meta: &fs::Metadata,
    staged_path: &Path,
    content_addressed: bool,
) -> bool {
    let Ok(staged_meta) = fs::metadata(staged_path) else {
        return false;
    };
    if !staged_meta.is_file() || staged_meta.len() != source_meta.len() {
        return false;
    }
    if content_addressed {
        return true;
    }
    match (source_meta.modified().ok(), staged_meta.modified().ok()) {
        (Some(src), Some(dst)) => dst >= src,
        _ => false,
    }
}

fn stage_sample_file_in(
    source_path: &Path,
    preferred_name: Option<&str>,
    drag_exports_root: &Path,
) -> Result<PathBuf, String> {
    let source_meta = fs::metadata(source_path).map_err(|_| {
        format!(
            "Sample file is unavailable: {}",
            source_path.display()
        )
    })?;
    if !source_meta.is_file() {
        return Err(format!(
            "Sample path is not a file: {}",
            source_path.display()
        ));
    }

    let extension = source_path
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| !ext.is_empty());
    let fallback_stem = source_path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("sample");
    let stem = sanitize_filename_stem(preferred_name.unwrap_or(fallback_stem), extension);
    let file_name = match extension {
        Some(ext) => format!("{stem}.{ext}"),
        None => stem,
    };

    let (bucket_key, content_addressed) = staging_bucket_key(source_path);
    let bucket_dir = drag_exports_root.join(bucket_key);
    let staged_path = bucket_dir.join(file_name);

    if staged_copy_is_fresh(&source_meta, &staged_path, content_addressed) {
        return Ok(staged_path);
    }

    fs::create_dir_all(&bucket_dir).map_err(|error| {
        format!(
            "Could not create drag export directory {}: {error}",
            bucket_dir.display()
        )
    })?;

    let nonce = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp_path = bucket_dir.join(format!(".staging-{}-{nonce}.tmp", std::process::id()));
    if let Err(error) = fs::copy(source_path, &temp_path) {
        let _ = fs::remove_file(&temp_path);
        return Err(format!(
            "Could not stage sample {}: {error}",
            source_path.display()
        ));
    }
    if let Err(error) = fs::rename(&temp_path, &staged_path) {
        let _ = fs::remove_file(&temp_path);
        return Err(format!(
            "Could not finalize staged sample {}: {error}",
            staged_path.display()
        ));
    }

    // Touch mtime on non-content-addressed files so freshness compares cleanly
    // even on filesystems with coarse timestamp granularity.
    let _ = SystemTime::now();
    Ok(staged_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    fn make_payload(pairs: &[(&str, &str)]) -> Value {
        let mut map = HashMap::new();
        for (k, v) in pairs {
            map.insert(
                (*k).to_string(),
                Rc::new(RefCell::new(Value::String((*v).to_string()))),
            );
        }
        Value::Map(map)
    }

    #[test]
    fn stages_content_addressed_flac_with_title_and_true_extension() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("samples");
        let exports = tmp.path().join("drag-exports");
        fs::create_dir_all(&store).unwrap();

        let hash = "a".repeat(64);
        let source = store.join(format!("{hash}.flac"));
        fs::write(&source, b"fLaC-demo-audio-bytes").unwrap();

        let staged = stage_sample_file_in(&source, Some("Amen Break.wav"), &exports).unwrap();
        assert_eq!(staged.file_name().unwrap(), "Amen Break.flac");
        assert_eq!(fs::read(&staged).unwrap(), b"fLaC-demo-audio-bytes");

        // When the title already ends with the actual extension, do not duplicate it.
        let staged_dedup = stage_sample_file_in(&source, Some("Amen Break.FLAC"), &exports).unwrap();
        assert_eq!(staged_dedup.file_name().unwrap(), "Amen Break.flac");
        assert_eq!(staged_dedup.parent().unwrap().file_name().unwrap(), &hash[..16]);
    }

    #[test]
    fn stages_wav_without_duplicate_extension_and_sanitizes_unsafe_chars() {
        let tmp = tempfile::tempdir().unwrap();
        let exports = tmp.path().join("drag-exports");
        let hash = "b".repeat(64);
        let source = tmp.path().join(format!("{hash}.wav"));
        fs::write(&source, b"RIFF-wave").unwrap();

        let staged = stage_sample_file_in(
            &source,
            Some("  ..Breaks / 140: BPM?* \"Hard\" .wav  "),
            &exports,
        )
        .unwrap();
        assert_eq!(staged.file_name().unwrap(), "Breaks 140 BPM Hard.wav");
        assert_eq!(fs::read(&staged).unwrap(), b"RIFF-wave");
    }

    #[test]
    fn identical_titles_from_different_sources_do_not_collide() {
        let tmp = tempfile::tempdir().unwrap();
        let exports = tmp.path().join("drag-exports");
        let dir_a = tmp.path().join("pack-a");
        let dir_b = tmp.path().join("pack-b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();
        let src_a = dir_a.join("kick.wav");
        let src_b = dir_b.join("kick.wav");
        fs::write(&src_a, b"kick-a").unwrap();
        fs::write(&src_b, b"kick-b-longer").unwrap();

        let staged_a = stage_sample_file_in(&src_a, Some("Kick"), &exports).unwrap();
        let staged_b = stage_sample_file_in(&src_b, Some("Kick"), &exports).unwrap();
        assert_ne!(staged_a, staged_b);
        assert_eq!(staged_a.file_name().unwrap(), "Kick.wav");
        assert_eq!(staged_b.file_name().unwrap(), "Kick.wav");
        assert_eq!(fs::read(&staged_a).unwrap(), b"kick-a");
        assert_eq!(fs::read(&staged_b).unwrap(), b"kick-b-longer");
    }

    #[test]
    fn rejects_missing_sample_file() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing.wav");
        let err = stage_sample_file_in(&missing, Some("Ghost"), &tmp.path().join("exports"))
            .unwrap_err();
        assert!(err.contains("unavailable"));
    }

    #[test]
    fn extracts_label_or_title_and_path_from_sample_payloads() {
        let browser_payload = make_payload(&[("path", "samples/abc.wav"), ("label", "808 Kick")]);
        assert_eq!(extract_sample_path(&browser_payload).as_deref(), Some("samples/abc.wav"));
        assert_eq!(extract_sample_display_name(&browser_payload).as_deref(), Some("808 Kick"));

        let spores_payload = make_payload(&[("path", "samples/def.wav"), ("title", "Snare 04")]);
        assert_eq!(extract_sample_display_name(&spores_payload).as_deref(), Some("Snare 04"));
    }
}
