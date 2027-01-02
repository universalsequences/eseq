use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use crate::sample_db::store::{self, StoreFormat};
use crate::sample_db::SampleDb;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StagedSampleStatus {
    Ready,
    Duplicate,
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedSample {
    pub source_path: PathBuf,
    pub hash: Option<String>,
    pub title: String,
    pub tags: Vec<String>,
    pub status: StagedSampleStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportSummary {
    pub imported: usize,
    pub duplicates: usize,
    pub failed: usize,
}

pub(crate) struct DecodedAudio {
    pub(crate) sample_rate: u32,
    pub(crate) channels: u16,
    pub(crate) samples: Vec<f32>,
}

const AUDIO_EXTENSIONS: &[&str] = &["wav", "aif", "aiff", "mp3", "flac"];
static STORE_TEMP_ID: AtomicU64 = AtomicU64::new(0);

pub fn stage_paths(paths: &[PathBuf], db: &SampleDb) -> Vec<StagedSample> {
    let mut files = collect_audio_files(paths);
    files.sort();
    files.dedup();
    files
        .into_iter()
        .map(|path| {
            let tags = path_derived_tags(&path, paths);
            stage_file(path, tags, db)
        })
        .collect()
}

pub fn collect_audio_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for path in paths {
        collect_audio_path(path, &mut out);
    }
    out
}

pub fn import_staged_samples(
    staged: &[StagedSample],
    batch_tags: &[String],
    sample_dir: &Path,
    db: &mut SampleDb,
) -> ImportSummary {
    let mut summary = ImportSummary {
        imported: 0,
        duplicates: 0,
        failed: 0,
    };
    let _ = fs::create_dir_all(sample_dir);
    for sample in staged {
        match &sample.status {
            StagedSampleStatus::Duplicate => {
                summary.duplicates += 1;
                continue;
            }
            StagedSampleStatus::Error(_) => {
                summary.failed += 1;
                continue;
            }
            StagedSampleStatus::Ready => {}
        }
        let Some(hash) = &sample.hash else {
            summary.failed += 1;
            continue;
        };
        match import_one(sample, hash, batch_tags, sample_dir, db) {
            Ok(true) => summary.imported += 1,
            Ok(false) => summary.duplicates += 1,
            Err(error) => {
                eprintln!(
                    "sample import failed for {}: {error}",
                    sample.source_path.display()
                );
                summary.failed += 1;
            }
        }
    }
    summary
}

fn import_one(
    sample: &StagedSample,
    hash: &str,
    batch_tags: &[String],
    sample_dir: &Path,
    db: &mut SampleDb,
) -> Result<bool, String> {
    if db
        .contains_sample(hash)
        .map_err(|error| format!("failed to query duplicate sample: {error}"))?
    {
        return Ok(false);
    }
    let dest = transcode_to_store(&sample.source_path, hash, sample_dir)?;
    let mut tags = batch_tags.to_vec();
    tags.extend(sample.tags.clone());
    tags = normalize_tags(&tags);
    let inserted = db
        .insert_sample_with_tags(hash, Some(&sample.title), &tags)
        .map_err(|error| {
            let _ = fs::remove_file(&dest);
            format!("failed to insert sample row: {error}")
        })?;
    if !inserted {
        let _ = fs::remove_file(&dest);
        return Ok(false);
    }
    Ok(true)
}

fn collect_audio_path(path: &Path, out: &mut Vec<PathBuf>) {
    if is_hidden_path(path) {
        return;
    }
    if path.is_file() {
        if is_supported_audio_file(path) {
            out.push(path.to_path_buf());
        }
        return;
    }
    if !path.is_dir() {
        return;
    }
    let Ok(entries) = fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        collect_audio_path(&entry.path(), out);
    }
}

pub(crate) fn is_hidden_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with('.'))
}

pub(crate) fn is_supported_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            let ext = ext.to_ascii_lowercase();
            AUDIO_EXTENSIONS.contains(&ext.as_str())
        })
        .unwrap_or(false)
}

fn stage_file(path: PathBuf, tags: Vec<String>, db: &SampleDb) -> StagedSample {
    let title = default_title_for_path(&path);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) => {
            return StagedSample {
                source_path: path,
                hash: None,
                title,
                tags,
                status: StagedSampleStatus::Error(format!("read failed: {error}")),
            };
        }
    };
    let hash = hex_sha256(&bytes);
    let status = match db.contains_sample(&hash) {
        Ok(true) => StagedSampleStatus::Duplicate,
        Ok(false) => match decode_audio_file(&path) {
            Ok(_) => StagedSampleStatus::Ready,
            Err(error) => StagedSampleStatus::Error(error),
        },
        Err(error) => StagedSampleStatus::Error(format!("db query failed: {error}")),
    };
    StagedSample {
        source_path: path,
        hash: Some(hash),
        title,
        tags,
        status,
    }
}

fn path_derived_tags(path: &Path, roots: &[PathBuf]) -> Vec<String> {
    let root = roots
        .iter()
        .filter(|root| root.is_dir() && path.starts_with(root))
        .max_by_key(|root| root.components().count());
    let Some(root) = root else {
        return Vec::new();
    };
    let Ok(relative) = path.strip_prefix(root) else {
        return Vec::new();
    };
    let Some(parent) = relative.parent() else {
        return Vec::new();
    };
    normalize_tags(
        &parent
            .components()
            .filter_map(|component| component.as_os_str().to_str().map(str::to_string))
            .collect::<Vec<_>>(),
    )
}

/// A clip rendered inside the app (a resample) that lands in the library.
pub struct ImportedPcm {
    /// `<sample_dir>/<hash>.wav` (or `.flac` past the store's length
    /// threshold), the file tracks should reference.
    pub path: PathBuf,
    pub hash: String,
    /// False when identical audio was already in the library; its existing
    /// title and tags are kept.
    pub inserted: bool,
}

/// Store interleaved PCM as a library sample with a title and tags. The hash
/// is of the stored WAV's bytes, like any other store entry.
pub fn import_pcm_sample(
    samples: Vec<f32>,
    sample_rate: u32,
    channels: u16,
    title: &str,
    tags: &[String],
    sample_dir: &Path,
    db: &mut SampleDb,
) -> Result<ImportedPcm, String> {
    store_pcm(samples, sample_rate, channels, sample_dir, |hash| {
        db.insert_sample_with_tags(hash, Some(title), &normalize_tags(tags))
    })
}

/// Store generated PCM (a clip sculpting slice, clip/group resample, etc.) as
/// a first-class derived sample (`sample_derivations.method = method`),
/// keeping it out of the main Library list and placing it in its dedicated
/// browser category (`Slices`, `Resamples`).
#[allow(clippy::too_many_arguments)]
pub fn import_derived_pcm_sample(
    samples: Vec<f32>,
    sample_rate: u32,
    channels: u16,
    title: &str,
    tags: &[String],
    method: &str,
    parent_hash: Option<&str>,
    parent_title: Option<&str>,
    sample_dir: &Path,
    db: &mut SampleDb,
) -> Result<ImportedPcm, String> {
    store_pcm(samples, sample_rate, channels, sample_dir, |hash| {
        db.insert_derived_sample(
            hash,
            Some(title),
            &normalize_tags(tags),
            method,
            parent_hash,
            parent_title,
        )
    })
}

/// Write interleaved PCM into the store under its content hash and add its
/// library row with `insert` (false when the audio was already there).
fn store_pcm(
    samples: Vec<f32>,
    sample_rate: u32,
    channels: u16,
    sample_dir: &Path,
    insert: impl FnOnce(&str) -> rusqlite::Result<bool>,
) -> Result<ImportedPcm, String> {
    if samples.is_empty() || channels == 0 || sample_rate == 0 {
        return Err("The clip is empty".into());
    }
    fs::create_dir_all(sample_dir)
        .map_err(|error| format!("failed to create {}: {error}", sample_dir.display()))?;
    let tmp = sample_dir.join(format!(
        "pcm.wav.tmp-{}-{}",
        std::process::id(),
        STORE_TEMP_ID.fetch_add(1, Ordering::Relaxed),
    ));
    let audio = DecodedAudio { sample_rate, channels, samples };
    write_wav(&tmp, &audio)?;
    let samples = audio.samples;
    let bytes = fs::read(&tmp).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        format!("failed to read {}: {error}", tmp.display())
    })?;
    let hash = hex_sha256(&bytes);
    let path = match store::stored_sample_path(sample_dir, &hash) {
        Some(path) => {
            let _ = fs::remove_file(&tmp);
            path
        }
        None => {
            let frames = samples.len() / usize::from(channels);
            let (ext, bits) = StoreFormat::Auto.resolve(frames, sample_rate);
            let path = sample_dir.join(format!("{hash}.{ext}"));
            let moved = if ext == "wav" {
                fs::rename(&tmp, &path).map_err(|error| error.to_string())
            } else {
                let written = store::write_flac(&path, sample_rate, channels, &samples, bits);
                let _ = fs::remove_file(&tmp);
                written
            };
            moved.map_err(|error| {
                let _ = fs::remove_file(&tmp);
                format!("failed to store {}: {error}", path.display())
            })?;
            path
        }
    };
    let inserted = insert(&hash).map_err(|error| format!("failed to insert sample row: {error}"))?;
    Ok(ImportedPcm { path, hash, inserted })
}

/// Cut `[start_seconds, end_seconds)` out of the sample at `parent` and store
/// it as a library sample that remembers where it came from (a region).
pub fn import_region_sample(
    parent: &Path,
    start_seconds: f64,
    end_seconds: f64,
    title: &str,
    tags: &[String],
    sample_dir: &Path,
    db: &mut SampleDb,
) -> Result<ImportedPcm, String> {
    if !start_seconds.is_finite() || !end_seconds.is_finite() {
        return Err("Choose a region inside the sample".into());
    }
    let decoded = decode_audio_file(parent)?;
    let channels = usize::from(decoded.channels.max(1));
    let frames = (decoded.samples.len() / channels) as u64;
    let rate = f64::from(decoded.sample_rate.max(1));
    let frame_at = |seconds: f64| ((seconds.max(0.0) * rate).round() as u64).min(frames);
    let (from, to) = (frame_at(start_seconds.min(end_seconds)), frame_at(start_seconds.max(end_seconds)));
    if to <= from {
        return Err("Choose a non-empty region inside the sample".into());
    }
    let parent_text = parent.to_string_lossy();
    let parent_hash = crate::analysis::sample_path_hash(&parent_text)
        .ok_or("The sample has no path to remember")?;
    let parent_title = db
        .title_for_hash(&parent_hash)
        .ok()
        .flatten()
        .or_else(|| Some(default_title_for_path(parent)));
    let region = crate::sample_db::RegionOrigin {
        parent_hash,
        parent_title,
        start_frame: from,
        end_frame: to,
        sample_rate: decoded.sample_rate,
    };
    let samples = decoded.samples[from as usize * channels..to as usize * channels].to_vec();
    store_pcm(samples, decoded.sample_rate, decoded.channels, sample_dir, |hash| {
        db.insert_region_sample(hash, Some(title), &normalize_tags(tags), &region)
    })
}

pub fn transcode_to_store(source: &Path, hash: &str, sample_dir: &Path) -> Result<PathBuf, String> {
    transcode_to_store_as(source, hash, sample_dir, StoreFormat::Auto)
}

/// [`transcode_to_store`] in an explicit format: stems are always FLAC
/// (spores-spec §3.6). An entry already stored under `hash`, in any format,
/// is kept.
pub fn transcode_to_store_as(
    source: &Path,
    hash: &str,
    sample_dir: &Path,
    format: StoreFormat,
) -> Result<PathBuf, String> {
    fs::create_dir_all(sample_dir)
        .map_err(|error| format!("failed to create {}: {error}", sample_dir.display()))?;
    if let Some(existing) = store::stored_sample_path(sample_dir, hash) {
        return Ok(existing);
    }
    let decoded = decode_audio_file(source)?;
    let frames = decoded.samples.len() / usize::from(decoded.channels.max(1));
    let (ext, bits) = format.resolve(frames, decoded.sample_rate);
    let dest = sample_dir.join(format!("{hash}.{ext}"));
    let tmp = sample_dir.join(format!(
        "{hash}.{ext}.tmp-{}-{}",
        std::process::id(),
        STORE_TEMP_ID.fetch_add(1, Ordering::Relaxed),
    ));
    if ext == "wav" {
        write_wav(&tmp, &decoded)?;
    } else {
        store::write_flac(&tmp, decoded.sample_rate, decoded.channels, &decoded.samples, bits)
            .inspect_err(|_| {
                let _ = fs::remove_file(&tmp);
            })?;
    }
    fs::rename(&tmp, &dest).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        format!(
            "failed to move {} to {}: {error}",
            tmp.display(),
            dest.display()
        )
    })?;
    Ok(dest)
}

pub fn normalize_tags(tags: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tag in tags {
        let tag = tag.trim();
        if tag.is_empty() {
            continue;
        }
        let key = tag.to_lowercase();
        if seen.insert(key) {
            out.push(tag.to_string());
        }
    }
    out
}

pub fn default_title_for_path(path: &Path) -> String {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .map(|stem| stem.replace(['_', '-'], " "))
        .map(|title| title.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| "Untitled sample".to_string())
}

pub(crate) fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub(crate) fn decode_audio_file(path: &Path) -> Result<DecodedAudio, String> {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    // WAV, and FLAC (the store's own and the stem tool's), decode in
    // eseqlisp's loader; FLAC falls back to symphonia if that refuses it.
    if ext == "wav" || ext == "flac" {
        match eseqlisp::audio::sample::load_wav_file(path) {
            Ok(decoded) => {
                return Ok(DecodedAudio {
                    sample_rate: decoded.sample_rate,
                    channels: decoded.channels,
                    samples: decoded.samples,
                })
            }
            Err(error) if ext == "wav" => return Err(error),
            Err(_) => {}
        }
    }
    decode_with_symphonia(path)
}

fn decode_with_symphonia(path: &Path) -> Result<DecodedAudio, String> {
    use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
    use symphonia::core::errors::Error as SymphoniaError;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;
    use symphonia::default::{get_codecs, get_probe};

    let file = fs::File::open(path)
        .map_err(|error| format!("failed to open {}: {error}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
        hint.with_extension(ext);
    }
    let probed = get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|error| format!("failed to probe {}: {error}", path.display()))?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|track| track.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or_else(|| "no supported audio track".to_string())?;
    let track_id = track.id;
    let sample_rate = track
        .codec_params
        .sample_rate
        .ok_or_else(|| "audio track has no sample rate".to_string())?;
    let channels = track
        .codec_params
        .channels
        .ok_or_else(|| "audio track has no channel layout".to_string())?
        .count() as u16;
    let mut decoder = get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|error| format!("failed to create decoder: {error}"))?;
    let mut samples = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(error))
                if error.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break
            }
            Err(SymphoniaError::ResetRequired) => {
                return Err("decoder reset required".to_string());
            }
            Err(error) => return Err(format!("failed to read packet: {error}")),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(error) => return Err(format!("failed to decode packet: {error}")),
        };
        append_interleaved_f32(&decoded, &mut samples);
    }
    if samples.is_empty() {
        return Err("decoded audio was empty".to_string());
    }
    let expected_channels = channels.max(1) as usize;
    let remainder = samples.len() % expected_channels;
    if remainder != 0 {
        samples.truncate(samples.len() - remainder);
    }
    Ok(DecodedAudio {
        sample_rate,
        channels: channels.max(1),
        samples,
    })
}

fn append_interleaved_f32(
    decoded: &symphonia::core::audio::AudioBufferRef<'_>,
    out: &mut Vec<f32>,
) {
    use symphonia::core::audio::AudioBufferRef;
    use symphonia::core::conv::FromSample;

    match decoded {
        AudioBufferRef::F32(buf) => append_planar(buf, out, |sample| sample),
        AudioBufferRef::F64(buf) => append_planar(buf, out, |sample| sample as f32),
        AudioBufferRef::U8(buf) => append_planar(buf, out, f32::from_sample),
        AudioBufferRef::U16(buf) => append_planar(buf, out, f32::from_sample),
        AudioBufferRef::U24(buf) => append_planar(buf, out, f32::from_sample),
        AudioBufferRef::U32(buf) => append_planar(buf, out, f32::from_sample),
        AudioBufferRef::S8(buf) => append_planar(buf, out, f32::from_sample),
        AudioBufferRef::S16(buf) => append_planar(buf, out, f32::from_sample),
        AudioBufferRef::S24(buf) => append_planar(buf, out, f32::from_sample),
        AudioBufferRef::S32(buf) => append_planar(buf, out, f32::from_sample),
    }
}

fn append_planar<S, F>(buf: &symphonia::core::audio::AudioBuffer<S>, out: &mut Vec<f32>, convert: F)
where
    S: symphonia::core::sample::Sample,
    F: Fn(S) -> f32,
{
    use symphonia::core::audio::Signal;

    let channels = buf.spec().channels.count();
    let frames = buf.frames();
    out.reserve(channels * frames);
    for frame in 0..frames {
        for channel in 0..channels {
            out.push(convert(buf.chan(channel)[frame]));
        }
    }
}

fn write_wav(path: &Path, decoded: &DecodedAudio) -> Result<(), String> {
    let spec = hound::WavSpec {
        channels: decoded.channels,
        sample_rate: decoded.sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)
        .map_err(|error| format!("failed to create {}: {error}", path.display()))?;
    for sample in &decoded.samples {
        let scaled = (sample.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
        writer
            .write_sample(scaled)
            .map_err(|error| format!("failed to write {}: {error}", path.display()))?;
    }
    writer
        .finalize()
        .map_err(|error| format!("failed to finalize {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn unique_temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "eseq-sample-import-{name}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_test_wav(path: &Path) {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 44_100,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(path, spec).unwrap();
        writer.write_sample(0i16).unwrap();
        writer.write_sample(1200i16).unwrap();
        writer.finalize().unwrap();
    }

    #[test]
    fn import_region_sample_cuts_the_range_and_remembers_its_parent() {
        let dir = unique_temp_dir("region");
        let store = dir.join("samples");
        let samples: Vec<f32> = (0..1000).map(|i| i as f32 / 1000.0).collect();
        let parent_hash = "a".repeat(64);
        let parent = store.join(format!("{parent_hash}.wav"));
        fs::create_dir_all(&store).unwrap();
        write_wav(&parent, &DecodedAudio { sample_rate: 1000, channels: 1, samples }).unwrap();
        let mut db = SampleDb::open_in_memory().unwrap();
        db.insert_sample_with_tags(&parent_hash, Some("Think Break"), &[]).unwrap();

        let stored = import_region_sample(
            &parent, 0.25, 0.5, "snare+hats", &["snare".to_string()], &store, &mut db,
        )
        .unwrap();

        assert!(stored.inserted);
        let cut = decode_audio_file(&stored.path).unwrap();
        assert_eq!(cut.samples.len(), 250);
        assert!((cut.samples[0] - 0.25).abs() < 1e-3, "starts at frame 250");
        let info = db.region_for(&stored.hash).unwrap().expect("region recorded");
        assert_eq!(info.origin.parent_hash, parent_hash);
        assert_eq!((info.origin.start_frame, info.origin.end_frame), (250, 500));
        assert_eq!(info.parent_title.as_deref(), Some("Think Break"));
        assert!(info.parent_in_library);
        assert_eq!(db.regions_of(&parent_hash).unwrap().len(), 1);
        assert_eq!(db.tags_for(&stored.hash).unwrap(), vec!["snare"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn import_region_sample_rejects_an_empty_range() {
        let dir = unique_temp_dir("region-empty");
        let parent = dir.join("break.wav");
        write_wav(&parent, &DecodedAudio { sample_rate: 1000, channels: 1, samples: vec![0.1; 100] })
            .unwrap();
        let mut db = SampleDb::open_in_memory().unwrap();
        assert!(import_region_sample(&parent, 0.5, 0.5, "x", &[], &dir, &mut db).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn collect_audio_files_recurses_and_ignores_hidden_and_unsupported() {
        let dir = unique_temp_dir("collect");
        let nested = dir.join("nested");
        let hidden = dir.join(".hidden");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir_all(&hidden).unwrap();
        fs::write(dir.join("root.wav"), b"not decoded here").unwrap();
        fs::write(nested.join("bass.flac"), b"not decoded here").unwrap();
        fs::write(nested.join("notes.txt"), b"ignore").unwrap();
        fs::write(hidden.join("secret.wav"), b"ignore").unwrap();

        let mut files = collect_audio_files(&[dir.clone()]);
        files.sort();
        assert_eq!(files, vec![nested.join("bass.flac"), dir.join("root.wav")]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn import_wav_creates_canonical_file_db_row_title_and_tags() {
        let dir = unique_temp_dir("import");
        let source = dir.join("Deep_Kick.wav");
        write_test_wav(&source);
        let mut db = SampleDb::open_in_memory().unwrap();
        let staged = stage_paths(&[source], &db);
        assert_eq!(staged.len(), 1);
        assert!(matches!(staged[0].status, StagedSampleStatus::Ready));

        let summary = import_staged_samples(
            &staged,
            &["drum".to_string(), "kick".to_string()],
            &dir.join("samples"),
            &mut db,
        );
        assert_eq!(summary.imported, 1);
        let hash = staged[0].hash.as_ref().unwrap();
        assert!(dir.join("samples").join(format!("{hash}.wav")).is_file());
        assert_eq!(
            db.title_for_hash(hash).unwrap(),
            Some("Deep Kick".to_string())
        );
        assert_eq!(db.tags_for(hash).unwrap(), vec!["drum", "kick"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn staging_a_directory_derives_tags_from_relative_parent_segments() {
        let dir = unique_temp_dir("path-tags");
        let source = dir.join("kicks/808/Long_Kick.wav");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        write_test_wav(&source);
        let db = SampleDb::open_in_memory().unwrap();
        let staged = stage_paths(&[dir.clone()], &db);
        assert_eq!(staged[0].title, "Long Kick");
        assert_eq!(staged[0].tags, vec!["kicks", "808"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn duplicate_hash_is_skipped_without_retagging() {
        let dir = unique_temp_dir("duplicate");
        let source = dir.join("hat.wav");
        write_test_wav(&source);
        let mut db = SampleDb::open_in_memory().unwrap();
        let staged = stage_paths(&[source], &db);
        let hash = staged[0].hash.as_ref().unwrap().clone();
        db.connection()
            .execute(
                "INSERT INTO samples(hash, title) VALUES (?, 'Existing')",
                params![hash],
            )
            .unwrap();

        let restaged = stage_paths(&[dir.join("hat.wav")], &db);
        assert!(matches!(restaged[0].status, StagedSampleStatus::Duplicate));
        let summary = import_staged_samples(
            &restaged,
            &["new-tag".to_string()],
            &dir.join("samples"),
            &mut db,
        );
        assert_eq!(summary.duplicates, 1);
        assert!(db.tags_for(&hash).unwrap().is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn pcm_import_stores_a_titled_tagged_sample_and_dedups_identical_audio() {
        let dir = unique_temp_dir("pcm");
        let samples_dir = dir.join("samples");
        let mut db = SampleDb::open_in_memory().unwrap();
        let clip: Vec<f32> = (0..400).map(|i| (i as f32 * 0.01).sin() * 0.5).collect();
        let tags = vec!["Resampled".to_string(), " resampled ".to_string(), "loop".to_string()];
        let first = import_pcm_sample(clip.clone(), 44_100, 2, "Resample 12:00", &tags, &samples_dir, &mut db).unwrap();
        assert!(first.inserted);
        assert!(first.path.is_file());
        assert_eq!(first.path, samples_dir.join(format!("{}.wav", first.hash)));
        assert_eq!(db.title_for_hash(&first.hash).unwrap(), Some("Resample 12:00".to_string()));
        assert_eq!(db.tags_for(&first.hash).unwrap(), vec!["loop", "Resampled"]);
        assert_eq!(decode_audio_file(&first.path).unwrap().samples.len(), 400);

        let again = import_pcm_sample(clip, 44_100, 2, "Other", &[], &samples_dir, &mut db).unwrap();
        assert!(!again.inserted);
        assert_eq!(again.path, first.path);
        assert_eq!(db.title_for_hash(&first.hash).unwrap(), Some("Resample 12:00".to_string()));
        assert!(fs::read_dir(&samples_dir).unwrap().count() == 1, "no temp files left behind");
        assert!(import_pcm_sample(vec![], 44_100, 2, "x", &[], &samples_dir, &mut db).is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
