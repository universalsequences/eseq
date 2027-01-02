//! The `.eseqlib` stream.
//!
//! ```text
//! eseqlib 1\n
//! <manifest as one line of JSON>\n
//! for each manifest entry, in order: <size bytes of the file><32-byte SHA-256 of them>
//! ```
//!
//! The manifest comes first so a reader can plan (and show what will
//! change) before any bytes arrive, and each file carries its own checksum
//! so it can be verified as it streams. Nothing is compressed: samples are
//! already FLAC or WAV, and the format stays a plain stream that a network
//! transport can send as is.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::{
    check_library_path, content_identity, hex, inventory, Entry, LibraryLayout, Manifest, Progress,
    Section, FORMAT_VERSION,
};

pub const ARCHIVE_EXTENSION: &str = "eseqlib";
const MAGIC: &str = "eseqlib";

#[derive(Clone, Debug, Default)]
pub struct ExportOptions {
    /// Include `projects/`.
    pub projects: bool,
    /// The other library's inventory: leave out what it already has.
    pub missing_from: Option<Manifest>,
    pub progress: Option<Progress>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportReport {
    pub path: PathBuf,
    pub entries: usize,
    pub units: usize,
    pub bytes: u64,
    /// Files left out because the other library already has them.
    pub already_there: usize,
    /// Things to look at before relying on the copy, such as an instrument
    /// that reads a file by absolute path.
    pub warnings: Vec<String>,
}

/// Write `layout`'s library, or the part of it `options.missing_from`
/// lacks, to `out`. The file appears only once it is complete.
pub fn export_archive(
    layout: &LibraryLayout,
    out: &Path,
    options: &ExportOptions,
) -> Result<ExportReport, String> {
    let full = inventory(layout, options.projects)?;
    let manifest = match &options.missing_from {
        Some(other) => missing_from(&full, other),
        None => full.clone(),
    };
    let mut report = ExportReport {
        path: out.to_path_buf(),
        entries: manifest.entries.len(),
        units: manifest.units.len(),
        bytes: manifest.total_bytes(),
        already_there: full.entries.len() - manifest.entries.len(),
        warnings: absolute_path_warnings(layout, &manifest),
    };
    if let Some(parent) = out.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let partial = out.with_extension(format!("{ARCHIVE_EXTENSION}.partial"));
    let result = write_stream(layout, &manifest, &partial, &options.progress);
    if let Err(error) = result {
        let _ = fs::remove_file(&partial);
        return Err(error);
    }
    fs::rename(&partial, out).map_err(|error| format!("{}: {error}", out.display()))?;
    report.path = out.to_path_buf();
    Ok(report)
}

fn write_stream(
    layout: &LibraryLayout,
    manifest: &Manifest,
    path: &Path,
    progress: &Option<Progress>,
) -> Result<(), String> {
    let file = File::create(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let mut out = BufWriter::with_capacity(1 << 20, file);
    write_archive(layout, manifest, &mut out, progress)?;
    let io = |error: std::io::Error| format!("{}: {error}", path.display());
    out.flush().map_err(io)?;
    out.get_ref().sync_all().map_err(io)?;
    Ok(())
}

/// Write the `.eseqlib` stream for `manifest` to `out`: the header, the
/// manifest, then each entry's bytes and checksum. A file and a paired
/// computer's connection are both just an `out`.
pub fn write_archive(
    layout: &LibraryLayout,
    manifest: &Manifest,
    out: &mut impl Write,
    progress: &Option<Progress>,
) -> Result<(), String> {
    let total = manifest.total_bytes();
    let mut done = 0u64;
    let io = |error: std::io::Error| format!("writing the library: {error}");
    writeln!(out, "{MAGIC} {FORMAT_VERSION}").map_err(io)?;
    serde_json::to_writer(&mut *out, manifest).map_err(|error| error.to_string())?;
    out.write_all(b"\n").map_err(io)?;
    for entry in &manifest.entries {
        let source = layout.resolve(&entry.path);
        let mut file =
            File::open(&source).map_err(|error| format!("{}: {error}", source.display()))?;
        let mut hasher = Sha256::new();
        let copied = copy_hashing(&mut (&mut file).take(entry.size), out, &mut hasher)
            .map_err(|error| format!("{}: {error}", source.display()))?;
        let mut extra = [0u8; 1];
        if copied != entry.size || file.read(&mut extra).map_err(io)? != 0 {
            return Err(format!(
                "{} changed while it was being exported; try again",
                entry.path
            ));
        }
        let digest = hasher.finalize();
        if entry
            .sha256
            .as_deref()
            .is_some_and(|sha| sha != hex(&digest))
        {
            return Err(format!(
                "{} changed while it was being exported; try again",
                entry.path
            ));
        }
        out.write_all(&digest).map_err(io)?;
        done += entry.size;
        Progress::report(progress, done, total);
    }
    out.flush().map_err(io)?;
    Ok(())
}

pub(crate) fn copy_hashing(
    reader: &mut impl Read,
    writer: &mut impl Write,
    hasher: &mut Sha256,
) -> std::io::Result<u64> {
    let mut buffer = vec![0u8; 1 << 16];
    let mut total = 0u64;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            return Ok(total);
        }
        hasher.update(&buffer[..read]);
        writer.write_all(&buffer[..read])?;
        total += read as u64;
    }
}

/// The part of `mine` that `theirs` lacks. The journal and packs always go,
/// since they are merged rather than compared.
pub fn missing_from(mine: &Manifest, theirs: &Manifest) -> Manifest {
    let mut identities: HashMap<Section, HashSet<&str>> = HashMap::new();
    let mut files: HashMap<&str, Option<&str>> = HashMap::new();
    for entry in &theirs.entries {
        if entry.section.content_named() {
            identities
                .entry(entry.section)
                .or_default()
                .insert(content_identity(&entry.path));
        } else {
            files.insert(&entry.path, entry.sha256.as_deref());
        }
    }
    let their_units: HashMap<&str, &str> = theirs
        .units
        .iter()
        .map(|unit| (unit.path.as_str(), unit.digest.as_str()))
        .collect();
    let units: Vec<_> = mine
        .units
        .iter()
        .filter(|unit| their_units.get(unit.path.as_str()) != Some(&unit.digest.as_str()))
        .cloned()
        .collect();
    let kept_units: HashSet<&str> = units.iter().map(|unit| unit.path.as_str()).collect();
    let entries = mine
        .entries
        .iter()
        .filter(|entry| match (&entry.unit, entry.section) {
            (Some(unit), _) => kept_units.contains(unit.as_str()),
            (None, Section::Journal | Section::Packs) => true,
            (None, section) if section.content_named() => !identities
                .get(&section)
                .is_some_and(|set| set.contains(content_identity(&entry.path))),
            (None, _) => {
                files.get(entry.path.as_str()).copied().flatten() != entry.sha256.as_deref()
            }
        })
        .cloned()
        .collect();
    Manifest {
        format: FORMAT_VERSION,
        entries,
        units,
    }
}

/// Absolute paths in instrument and effect source, which won't exist on
/// the other computer.
fn absolute_path_warnings(layout: &LibraryLayout, manifest: &Manifest) -> Vec<String> {
    let mut warnings = Vec::new();
    for entry in manifest
        .entries
        .iter()
        .filter(|entry| entry.unit.is_some() && entry.path.ends_with(".lisp"))
    {
        let Ok(source) = fs::read_to_string(layout.resolve(&entry.path)) else {
            continue;
        };
        for line in source.lines() {
            let mut rest = line;
            while let Some(start) = rest.find("\"/") {
                let after = &rest[start + 1..];
                let end = after.find('"').unwrap_or(after.len());
                let literal = &after[..end];
                if literal.len() > 1 && Path::new(literal).is_absolute() {
                    warnings.push(format!(
                        "{} reads {literal}, which is outside the library",
                        entry.path
                    ));
                }
                rest = &after[end.min(after.len())..];
                if rest.starts_with('"') {
                    rest = &rest[1..];
                }
            }
        }
    }
    warnings.sort();
    warnings.dedup();
    warnings
}

/// An open archive, its manifest read and checked.
pub(crate) struct ArchiveReader<'a> {
    pub manifest: Manifest,
    reader: Box<dyn BufRead + 'a>,
}

impl<'a> ArchiveReader<'a> {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
        Self::from_reader(
            Box::new(BufReader::with_capacity(1 << 20, file)),
            &path.display().to_string(),
        )
    }

    /// Read the header and manifest of a stream; `label` names it in
    /// errors (a file's path, or the computer it comes from).
    pub fn from_reader(mut reader: Box<dyn BufRead + 'a>, label: &str) -> Result<Self, String> {
        let path = std::path::Path::new(label);
        let mut header = String::new();
        reader
            .read_line(&mut header)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let version = header
            .trim_end()
            .strip_prefix(MAGIC)
            .and_then(|rest| rest.trim().parse::<u32>().ok())
            .ok_or_else(|| format!("{} is not an eseq library file", path.display()))?;
        if version > FORMAT_VERSION {
            return Err(format!(
                "{} was written by a newer eseq (format {version}); update eseq to open it",
                path.display()
            ));
        }
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|error| format!("{}: {error}", path.display()))?;
        let manifest: Manifest = serde_json::from_str(line.trim_end())
            .map_err(|error| format!("{} is damaged or incomplete ({error})", path.display()))?;
        let units: HashSet<&str> = manifest
            .units
            .iter()
            .map(|unit| unit.path.as_str())
            .collect();
        let mut seen = HashSet::new();
        for entry in &manifest.entries {
            let section = check_library_path(&entry.path)?;
            if section != entry.section {
                return Err(format!("{} is filed under the wrong section", entry.path));
            }
            if !seen.insert(entry.path.as_str()) {
                return Err(format!("{} appears twice", entry.path));
            }
            if let Some(unit) = &entry.unit {
                if !units.contains(unit.as_str())
                    || !(entry.path == *unit || entry.path.starts_with(&format!("{unit}/")))
                {
                    return Err(format!("{} names a unit the file doesn't list", entry.path));
                }
            }
        }
        for unit in &manifest.units {
            check_library_path(&unit.path)?;
        }
        Ok(Self { manifest, reader })
    }

    /// Copy the next entry's bytes into `writer` and check its checksum
    /// against the stream's and, when it has one, the manifest's.
    pub fn copy_entry(&mut self, entry: &Entry, writer: &mut impl Write) -> Result<String, String> {
        let mut hasher = Sha256::new();
        let copied = copy_hashing(
            &mut (&mut self.reader).take(entry.size),
            writer,
            &mut hasher,
        )
        .map_err(|error| format!("{}: {error}", entry.path))?;
        if copied != entry.size {
            return Err(format!(
                "the library file ends inside {}; it may be incomplete",
                entry.path
            ));
        }
        let mut stated = [0u8; 32];
        self.reader.read_exact(&mut stated).map_err(|_| {
            format!(
                "the library file ends inside {}; it may be incomplete",
                entry.path
            )
        })?;
        let digest = hasher.finalize();
        if digest.as_slice() != stated
            || entry
                .sha256
                .as_deref()
                .is_some_and(|sha| sha != hex(&digest))
        {
            return Err(format!(
                "{} is damaged in the library file (checksum mismatch)",
                entry.path
            ));
        }
        Ok(hex(&digest))
    }

    /// Read past the next entry, still checking it.
    pub fn skip_entry(&mut self, entry: &Entry) -> Result<(), String> {
        self.copy_entry(entry, &mut std::io::sink()).map(|_| ())
    }
}

/// The manifest of an archive, for showing what it holds before importing.
pub fn read_archive_manifest(path: &Path) -> Result<Manifest, String> {
    ArchiveReader::open(path).map(|reader| reader.manifest)
}
