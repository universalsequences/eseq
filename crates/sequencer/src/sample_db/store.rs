//! Files of the content-addressed sample store.
//!
//! An entry is `<hash>.wav`, or `<hash>.flac` for stems and samples longer
//! than [`FLAC_THRESHOLD_SECONDS`] (spores-spec §3.6). The hash is the
//! identity either way (of the source bytes on import), so the extension is a
//! storage detail: every lookup goes through [`stored_sample_path`], and the
//! portable reference projects persist stays `samples/<hash>.wav`, which
//! [`resolve_store_entry`] maps onto whichever file is there.

use std::fs;
use std::path::{Path, PathBuf};

/// Extensions a store entry may have, in lookup order.
pub const STORE_EXTENSIONS: [&str; 2] = ["wav", "flac"];

/// Imports at least this long are stored as FLAC.
pub const FLAC_THRESHOLD_SECONDS: f64 = 60.0;

/// The bit depth of stems (the separator outputs float).
pub const STEM_FLAC_BITS: u32 = 24;

/// How a new store entry is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreFormat {
    /// 16-bit WAV, or 16-bit FLAC past [`FLAC_THRESHOLD_SECONDS`].
    Auto,
    /// FLAC at this many bits per sample (stems).
    Flac(u32),
}

impl StoreFormat {
    /// The extension and bit depth for `frames` at `sample_rate`.
    pub fn resolve(self, frames: usize, sample_rate: u32) -> (&'static str, u32) {
        match self {
            Self::Flac(bits) => ("flac", bits),
            Self::Auto if frames as f64 >= FLAC_THRESHOLD_SECONDS * f64::from(sample_rate.max(1)) => {
                ("flac", 16)
            }
            Self::Auto => ("wav", 16),
        }
    }
}

/// The file holding `hash` in `store`, whichever extension it has.
pub fn stored_sample_path(store: &Path, hash: &str) -> Option<PathBuf> {
    STORE_EXTENSIONS
        .iter()
        .map(|ext| store.join(format!("{hash}.{ext}")))
        .find(|path| path.is_file())
}

/// The hash a store file name names, when it is a store entry.
pub fn store_entry_hash(file_name: &str) -> Option<&str> {
    let (stem, ext) = file_name.rsplit_once('.')?;
    (!stem.is_empty() && STORE_EXTENSIONS.iter().any(|known| ext.eq_ignore_ascii_case(known)))
        .then_some(stem)
}

/// The portable reference of a stored sample (`samples/<hash>.wav`), the shape
/// projects and browser rows persist whatever the file's format.
pub fn sample_ref(hash: &str) -> String {
    format!("samples/{hash}.wav")
}

/// `store/<name>` for a reference's file name, or the same entry under the
/// other extension when that is the one present.
pub fn resolve_store_entry(store: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let direct = store.join(name);
    if direct.is_file() {
        return direct;
    }
    name.to_str()
        .and_then(store_entry_hash)
        .and_then(|hash| stored_sample_path(store, hash))
        .unwrap_or(direct)
}

/// Delete every file of `hash` in `store`.
pub fn remove_stored_sample(store: &Path, hash: &str) {
    for ext in STORE_EXTENSIONS {
        let _ = fs::remove_file(store.join(format!("{hash}.{ext}")));
    }
}

/// Encode interleaved f32 `samples` as FLAC at `bits` per sample into `path`.
pub fn write_flac(
    path: &Path,
    sample_rate: u32,
    channels: u16,
    samples: &[f32],
    bits: u32,
) -> Result<(), String> {
    use flacenc::component::BitRepr;
    use flacenc::error::Verify;

    let bits = bits.clamp(8, 24);
    let channels = usize::from(channels.max(1));
    let full = ((1i64 << (bits - 1)) - 1) as f32;
    let ints: Vec<i32> = samples
        .iter()
        .map(|sample| (sample.clamp(-1.0, 1.0) * full).round() as i32)
        .collect();
    let config = flacenc::config::Encoder::default()
        .into_verified()
        .map_err(|(_, error)| format!("FLAC encoder config: {error:?}"))?;
    let source = flacenc::source::MemSource::from_samples(
        &ints,
        channels,
        bits as usize,
        sample_rate as usize,
    );
    let stream = flacenc::encode_with_fixed_block_size(&config, source, config.block_size)
        .map_err(|error| format!("FLAC encode failed: {error:?}"))?;
    let mut sink = flacenc::bitsink::ByteSink::new();
    stream
        .write(&mut sink)
        .map_err(|error| format!("FLAC write failed: {error:?}"))?;
    let mut bytes = sink.as_slice().to_vec();
    mark_fixed_block_size(&mut bytes);
    fs::write(path, &bytes)
        .map_err(|error| format!("failed to write {}: {error}", path.display()))
}

/// flacenc records the short final block as STREAMINFO's minimum block
/// size. The FLAC format exempts the last block from that minimum, and
/// Core Audio (so the stem tool's decoder, and afconvert) reads min != max
/// as a variable-block stream and refuses it with OSStatus -50. Every block
/// but the last is `max`, so min = max is the correct value.
fn mark_fixed_block_size(bytes: &mut [u8]) {
    // "fLaC", then the first metadata block's header: type 0 is STREAMINFO,
    // whose body starts with min (2 bytes) and max (2 bytes) block size.
    if bytes.len() >= 12 && &bytes[..4] == b"fLaC" && bytes[4] & 0x7f == 0 {
        let (min, max) = bytes[8..12].split_at_mut(2);
        min.copy_from_slice(max);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flac_store_entries_resolve_from_the_wav_reference_and_decode() {
        let dir = tempfile::tempdir().unwrap();
        let hash = "c".repeat(64);
        let samples: Vec<f32> = (0..4000).map(|i| ((i as f32) * 0.01).sin() * 0.5).collect();
        write_flac(&dir.path().join(format!("{hash}.flac")), 8000, 2, &samples, 24).unwrap();

        let found = stored_sample_path(dir.path(), &hash).expect("flac entry found");
        assert_eq!(found.extension().unwrap(), "flac");
        let resolved = resolve_store_entry(dir.path(), std::ffi::OsStr::new(&format!("{hash}.wav")));
        assert_eq!(resolved, found);
        assert_eq!(store_entry_hash(&format!("{hash}.flac")), Some(hash.as_str()));
        assert_eq!(store_entry_hash("notes.json"), None);

        let decoded = eseqlisp::audio::sample::load_wav_file(&found).unwrap();
        assert_eq!((decoded.sample_rate, decoded.channels, decoded.frames), (8000, 2, 2000));
        let worst = decoded
            .samples
            .iter()
            .zip(&samples)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(worst < 1e-5, "24-bit round trip error {worst}");
        let info = eseqlisp::audio::sample::wav_info(&found).unwrap();
        assert_eq!(info.frames, 2000);
        // A short last block must not lower STREAMINFO's minimum block
        // size, or Core Audio reads the stream as variable-block and fails.
        let long = dir.path().join("long.flac");
        write_flac(&long, 8000, 1, &vec![0.25; 5000], 16).unwrap();
        let bytes = fs::read(&long).unwrap();
        assert_eq!(bytes[8..10], bytes[10..12], "fixed-block STREAMINFO");

        remove_stored_sample(dir.path(), &hash);
        assert!(stored_sample_path(dir.path(), &hash).is_none());
    }

    #[test]
    fn auto_format_switches_to_flac_past_the_threshold() {
        assert_eq!(StoreFormat::Auto.resolve(44_100 * 10, 44_100), ("wav", 16));
        assert_eq!(StoreFormat::Auto.resolve(44_100 * 61, 44_100), ("flac", 16));
        assert_eq!(StoreFormat::Flac(24).resolve(10, 44_100), ("flac", 24));
    }
}
