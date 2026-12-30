//! Moving a library between computers (docs/library-move-spec.md).
//!
//! The library is already portable by identity: samples, audio and source
//! art are named by hash, instruments and effects are folders that projects
//! name by tier id, and `samples.db` is derived from the journal. So a move
//! is three steps, each a plain function here:
//!
//! 1. [`inventory`] lists what one library holds.
//! 2. [`export_archive`] writes the items another library lacks (or all of
//!    them) as one `.eseqlib` stream.
//! 3. [`import_archive`] verifies that stream in staging, then adds what is
//!    new, keeps both versions where an item changed on both sides, and
//!    merges the curation journal and packs.
//!
//! The same stream is what a paired-computer move will send over the
//! network; a file is just the stream written to disk.
//!
//! Nothing here is deleted. Where two versions of one instrument, effect or
//! file differ, the newer one is used and the other is moved under
//! `previous-versions/<date>/` in the user data folder.
//!
//! This module depends only on the standard library, serde, sha2 and fs2;
//! [`LibraryLayout::from_app_paths`] is its one tie to the app.

mod archive;
mod curation;
mod import;
mod inventory;
pub mod pair;

#[cfg(test)]
mod tests;

use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use archive::{
    export_archive, missing_from, read_archive_manifest, write_archive, ExportOptions,
    ExportReport, ARCHIVE_EXTENSION,
};
pub use curation::CurationReport;
pub use import::{import_archive, import_stream, preview_import, ImportOptions, ImportReport};
pub use inventory::inventory;

/// Called with (bytes done, bytes in all) after each file is read or
/// written, so a window can show a move as it happens.
#[derive(Clone)]
pub struct Progress(pub std::sync::Arc<dyn Fn(u64, u64) + Send + Sync>);

impl Progress {
    pub fn new(f: impl Fn(u64, u64) + Send + Sync + 'static) -> Self {
        Self(std::sync::Arc::new(f))
    }

    pub(crate) fn report(progress: &Option<Progress>, done: u64, total: u64) {
        if let Some(progress) = progress {
            (progress.0)(done, total);
        }
    }
}

impl std::fmt::Debug for Progress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Progress")
    }
}

/// The file format version this build writes and the newest it reads.
pub const FORMAT_VERSION: u32 = 1;

/// Where one library lives. Two roots because tests (and dev overrides)
/// may put the sample library apart from the rest of the user data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryLayout {
    /// The user data root: instruments, effects, presets, audio, projects.
    pub data_root: PathBuf,
    /// The folder holding `samples/`, `samples.jsonl`, `sample-packs.json`
    /// and `sample-assets/`.
    pub sample_root: PathBuf,
}

impl LibraryLayout {
    /// A library whose sample files sit in the data root itself.
    pub fn single(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            data_root: root.clone(),
            sample_root: root,
        }
    }

    /// The running app's library.
    pub fn from_app_paths(paths: &crate::app_paths::AppPaths) -> Self {
        let db = paths.sample_db_path();
        Self {
            data_root: paths.user_data_root(),
            sample_root: db
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| paths.user_data_root()),
        }
    }

    /// The real location of a library path (`samples/<hash>.wav`,
    /// `instruments/Synths/Wobble/dsp.lisp`).
    pub fn resolve(&self, path: &str) -> PathBuf {
        let section = path.split('/').next().unwrap_or("");
        let root = if Section::of(section).is_some_and(|s| s.in_sample_root()) {
            &self.sample_root
        } else {
            &self.data_root
        };
        root.join(path)
    }

    /// Where versions an import set aside go.
    pub fn previous_versions_dir(&self) -> PathBuf {
        self.data_root.join(PREVIOUS_VERSIONS_DIR)
    }
}

/// The folder in the data root that keeps versions an import replaced.
pub const PREVIOUS_VERSIONS_DIR: &str = "previous-versions";

/// The top-level parts of a library that move, and how each is compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Section {
    /// `samples/`: content-named store; present by hash means present.
    Samples,
    /// `sample-assets/`: source art named by the hash of its bytes.
    SampleAssets,
    /// `audio/`: content-addressed audio-track sources.
    Audio,
    /// `samples.jsonl`: the user's curation, merged fact by fact.
    Journal,
    /// `sample-packs.json`: packs, merged by name.
    Packs,
    /// `instruments/`, compared as whole instrument folders.
    Instruments,
    /// `effects/`, compared as whole effect folders.
    Effects,
    Presets,
    Kits,
    Grooves,
    Sounds,
    FilterTables,
    Assets,
    /// `projects/`: only with [`ExportOptions::projects`].
    Projects,
}

impl Section {
    pub const ALL: [Section; 14] = [
        Section::Samples,
        Section::SampleAssets,
        Section::Audio,
        Section::Journal,
        Section::Packs,
        Section::Instruments,
        Section::Effects,
        Section::Presets,
        Section::Kits,
        Section::Grooves,
        Section::Sounds,
        Section::FilterTables,
        Section::Assets,
        Section::Projects,
    ];

    /// The folder or file name of the section in its root.
    pub fn name(self) -> &'static str {
        match self {
            Section::Samples => "samples",
            Section::SampleAssets => "sample-assets",
            Section::Audio => "audio",
            Section::Journal => "samples.jsonl",
            Section::Packs => "sample-packs.json",
            Section::Instruments => "instruments",
            Section::Effects => "effects",
            Section::Presets => "presets",
            Section::Kits => "kits",
            Section::Grooves => "grooves",
            Section::Sounds => "sounds",
            Section::FilterTables => "filter-tables",
            Section::Assets => "assets",
            Section::Projects => "projects",
        }
    }

    pub fn of(name: &str) -> Option<Section> {
        Section::ALL
            .into_iter()
            .find(|section| section.name() == name)
    }

    fn in_sample_root(self) -> bool {
        matches!(
            self,
            Section::Samples | Section::SampleAssets | Section::Journal | Section::Packs
        )
    }

    /// Named by content: the same name is the same bytes.
    pub fn content_named(self) -> bool {
        matches!(
            self,
            Section::Samples | Section::SampleAssets | Section::Audio
        )
    }

    fn is_file(self) -> bool {
        matches!(self, Section::Journal | Section::Packs)
    }

    pub(crate) fn has_units(self) -> bool {
        matches!(self, Section::Instruments | Section::Effects)
    }
}

/// One file of a library.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Library path, `/`-separated, starting with its section's name.
    pub path: String,
    pub section: Section,
    pub size: u64,
    /// SHA-256 of the bytes. Left out of content-named entries in an
    /// inventory, where hashing gigabytes would say nothing the name doesn't;
    /// the archive still carries a checksum after every file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Seconds since the Unix epoch.
    pub mtime: i64,
    /// The instrument or effect this file belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

/// An instrument or effect: a folder holding `dsp.lisp`, or a flat
/// `<name>.lisp`. Units are compared and replaced whole, so an instrument is
/// never left half one version and half the other.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unit {
    /// `instruments/Synths/Wobble` or `effects/grit.lisp`.
    pub path: String,
    /// Hash of the unit's file list: each relative path and its SHA-256.
    pub digest: String,
    /// The newest file's mtime.
    pub mtime: i64,
    /// A single `.lisp` file rather than a folder.
    #[serde(default)]
    pub flat: bool,
}

/// What a library holds: an inventory, and the head of an archive.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub units: Vec<Unit>,
}

impl Manifest {
    pub fn total_bytes(&self) -> u64 {
        self.entries.iter().map(|entry| entry.size).sum()
    }

    pub fn count(&self, section: Section) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.section == section)
            .count()
    }
}

/// The hash a content-named file stands for: its name without extension.
/// `samples/<h>.wav` and `samples/<h>.flac` are the same sample.
pub(crate) fn content_identity(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(name)
}

/// A library path from an archive, checked before it touches the disk:
/// relative, no `..`, no empty or hidden-root parts, and under a known
/// section. Returns the section.
pub(crate) fn check_library_path(path: &str) -> Result<Section, String> {
    if path.is_empty() || path.contains('\\') || path.contains('\0') {
        return Err(format!("bad library path {path:?}"));
    }
    let as_path = Path::new(path);
    if as_path
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(format!("library path {path:?} leaves the library"));
    }
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(format!("bad library path {path:?}"));
    }
    let first = path.split('/').next().unwrap_or("");
    let section = Section::of(first)
        .ok_or_else(|| format!("library path {path:?} is not part of a library"))?;
    if section.is_file() != (path == first) {
        return Err(format!("bad library path {path:?}"));
    }
    if section.content_named() && path.matches('/').count() != 1 {
        return Err(format!("store path {path:?} must name one file"));
    }
    Ok(section)
}

/// Compile caches, previews, compiled code and editor droppings, which never
/// move (they are rebuilt on the other computer). Hidden names are skipped
/// except `.package-presets`, which holds the user's presets for package
/// instruments.
pub(crate) fn is_junk(name: &str, is_dir: bool) -> bool {
    if name == ".package-presets" {
        return false;
    }
    if name.starts_with('.') {
        return true;
    }
    if is_dir {
        return name.ends_with("-cache") || name == "__pycache__" || name == "target";
    }
    name.starts_with("preview-") && name.ends_with(".wav")
        || name.ends_with(".dylib")
        || name.ends_with(".so")
        || name.ends_with(".o")
        || name.ends_with(".tmp")
        || name.ends_with(".partial")
}

pub(crate) fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(hex(&hasher.finalize()))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn mtime_of(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// `2026-12-29-231655`, UTC, for folder names.
pub(crate) fn utc_stamp(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;
    let (year, month, day) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (mp + if mp < 10 { 3 } else { -9 }) as u32;
    (y + i64::from(m <= 2), m, d)
}

/// Bytes as `3.5 GB` / `12 MB` / `640 B` for reports.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 || value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// The groups a move can include or leave out, as the window shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Samples, audio-track sources and their source art.
    Samples,
    /// Instrument and effect folders.
    Instruments,
    /// Presets, kits, grooves, sounds, filter tables and other assets.
    Presets,
    /// Tags, titles, favorites and packs.
    Curation,
    Projects,
}

impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::Samples,
        Kind::Instruments,
        Kind::Presets,
        Kind::Curation,
        Kind::Projects,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Samples => "samples",
            Kind::Instruments => "instruments",
            Kind::Presets => "presets",
            Kind::Curation => "curation",
            Kind::Projects => "projects",
        }
    }

    pub fn from_name(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.name() == name)
    }

    /// The group an entry belongs to. A preset bank beside an instrument
    /// folder is a preset.
    pub fn of(entry: &Entry) -> Kind {
        match entry.section {
            Section::Samples | Section::SampleAssets | Section::Audio => Kind::Samples,
            Section::Journal | Section::Packs => Kind::Curation,
            Section::Instruments | Section::Effects if entry.unit.is_some() => Kind::Instruments,
            Section::Projects => Kind::Projects,
            _ => Kind::Presets,
        }
    }
}

/// `manifest` with only the entries (and instruments and effects) in
/// `kinds`.
pub fn only_kinds(manifest: &Manifest, kinds: &[Kind]) -> Manifest {
    Manifest {
        format: manifest.format,
        entries: manifest
            .entries
            .iter()
            .filter(|entry| kinds.contains(&Kind::of(entry)))
            .cloned()
            .collect(),
        units: if kinds.contains(&Kind::Instruments) {
            manifest.units.clone()
        } else {
            Vec::new()
        },
    }
}
