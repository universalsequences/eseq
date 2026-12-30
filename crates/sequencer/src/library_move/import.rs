//! Bringing an archive into a library.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::archive::ArchiveReader;
use super::curation::{merge_journal, merge_packs, CurationReport};
use super::{
    content_identity, inventory, utc_stamp, Entry, LibraryLayout, Manifest, Progress, Section, Unit,
};

#[derive(Clone, Debug, Default)]
pub struct ImportOptions {
    /// Plan only: read the manifest and report what would change.
    pub dry_run: bool,
    /// The time used to name the previous-versions folder (tests).
    pub now: Option<SystemTime>,
    pub progress: Option<Progress>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub dry_run: bool,
    /// Files (and whole instruments and effects, counted once) that were new
    /// here, by section.
    pub added: BTreeMap<String, usize>,
    pub bytes_added: u64,
    /// Files this library already had.
    pub already_here: usize,
    /// Items that changed on both computers where the other's was newer: it
    /// is used now, and this computer's version is under `previous_versions`.
    pub replaced: Vec<String>,
    /// Items that changed on both computers where this one's was newer: it
    /// stays, and the other's version is under `previous_versions`.
    pub kept_here: Vec<String>,
    pub previous_versions: Option<PathBuf>,
    pub curation: CurationReport,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Skip,
    Add,
    /// Changed on both; the incoming one is newer.
    TakeTheirs,
    /// Changed on both; ours is newer (or the same age).
    KeepOurs,
    Merge,
}

/// The one thing an archive entry belongs to: a unit, or the entry itself.
fn item_of(entry: &Entry) -> &str {
    entry.unit.as_deref().unwrap_or(&entry.path)
}

fn plan(local: &Manifest, incoming: &Manifest) -> HashMap<String, Act> {
    let mut identities: HashMap<Section, HashSet<&str>> = HashMap::new();
    let mut files: HashMap<&str, &Entry> = HashMap::new();
    for entry in &local.entries {
        if entry.section.content_named() {
            identities
                .entry(entry.section)
                .or_default()
                .insert(content_identity(&entry.path));
        } else if entry.unit.is_none() {
            files.insert(&entry.path, entry);
        }
    }
    let local_units: HashMap<&str, &Unit> = local
        .units
        .iter()
        .map(|unit| (unit.path.as_str(), unit))
        .collect();
    let mut acts = HashMap::new();
    for unit in &incoming.units {
        let act = match local_units.get(unit.path.as_str()) {
            None => Act::Add,
            Some(ours) if ours.digest == unit.digest => Act::Skip,
            Some(ours) if unit.mtime > ours.mtime => Act::TakeTheirs,
            Some(_) => Act::KeepOurs,
        };
        acts.insert(unit.path.clone(), act);
    }
    for entry in incoming.entries.iter().filter(|entry| entry.unit.is_none()) {
        let act = match entry.section {
            Section::Journal | Section::Packs => Act::Merge,
            section if section.content_named() => {
                if identities
                    .get(&section)
                    .is_some_and(|set| set.contains(content_identity(&entry.path)))
                {
                    Act::Skip
                } else {
                    Act::Add
                }
            }
            _ => match files.get(entry.path.as_str()) {
                None => Act::Add,
                Some(ours) if ours.sha256 == entry.sha256 => Act::Skip,
                Some(ours) if entry.mtime > ours.mtime => Act::TakeTheirs,
                Some(_) => Act::KeepOurs,
            },
        };
        acts.insert(entry.path.clone(), act);
    }
    acts
}

/// Import the archive at `path` into `layout`. Every file is checked
/// against its checksum in a staging folder first; if any is damaged,
/// nothing changes. Then new items are moved into place, items changed on
/// both sides keep both versions (newest in use), and the curation merges.
pub fn import_archive(
    layout: &LibraryLayout,
    path: &Path,
    options: &ImportOptions,
) -> Result<ImportReport, String> {
    import_from(layout, ArchiveReader::open(path)?, options)
}

/// Import a `.eseqlib` stream arriving from anywhere, such as a paired
/// computer's connection. `label` names the stream in errors.
pub fn import_stream(
    layout: &LibraryLayout,
    reader: impl std::io::BufRead,
    label: &str,
    options: &ImportOptions,
) -> Result<ImportReport, String> {
    import_from(
        layout,
        ArchiveReader::from_reader(Box::new(reader), label)?,
        options,
    )
}

/// What importing a stream with this manifest would change, without any
/// of its bytes: the review a paired computer shows before a move.
pub fn preview_import(layout: &LibraryLayout, incoming: &Manifest) -> Result<ImportReport, String> {
    let (_, report, _) = plan_report(layout, incoming, true, SystemTime::now())?;
    Ok(report)
}

fn import_from(
    layout: &LibraryLayout,
    mut reader: ArchiveReader<'_>,
    options: &ImportOptions,
) -> Result<ImportReport, String> {
    let manifest = reader.manifest.clone();
    let (acts, mut report, previous) = plan_report(
        layout,
        &manifest,
        options.dry_run,
        options.now.unwrap_or_else(SystemTime::now),
    )?;
    if options.dry_run {
        return Ok(report);
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let staging = layout
        .data_root
        .join(format!(".library-move-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&staging).map_err(|error| format!("{}: {error}", staging.display()))?;
    let result = stream_and_commit(
        layout,
        &mut reader,
        &manifest,
        &acts,
        &staging,
        &previous,
        &options.progress,
        &mut report,
    );
    let _ = fs::remove_dir_all(&staging);
    result.map(|()| report)
}

fn plan_report(
    layout: &LibraryLayout,
    manifest: &Manifest,
    dry_run: bool,
    now: SystemTime,
) -> Result<(HashMap<String, Act>, ImportReport, PathBuf), String> {
    let wants_projects = manifest
        .entries
        .iter()
        .any(|entry| entry.section == Section::Projects);
    let local = inventory(layout, wants_projects)?;
    let acts = plan(&local, manifest);
    let mut report = ImportReport {
        dry_run,
        ..ImportReport::default()
    };
    let stamp = utc_stamp(now);
    let previous = layout.previous_versions_dir().join(&stamp);

    let mut counted = HashSet::new();
    for entry in &manifest.entries {
        let item = item_of(entry);
        let act = acts.get(item).copied().unwrap_or(Act::Skip);
        match act {
            Act::Skip => report.already_here += 1,
            Act::Add => {
                report.bytes_added += entry.size;
                if counted.insert(item.to_string()) {
                    // A preset bank beside an instrument folder is a preset,
                    // not another instrument.
                    let section = if entry.unit.is_none() && entry.section.has_units() {
                        Section::Presets
                    } else {
                        entry.section
                    };
                    *report.added.entry(section.name().to_string()).or_default() += 1;
                }
            }
            Act::TakeTheirs => {
                if counted.insert(item.to_string()) {
                    report.replaced.push(item.to_string());
                }
            }
            Act::KeepOurs => {
                if counted.insert(item.to_string()) {
                    report.kept_here.push(item.to_string());
                }
            }
            Act::Merge => {}
        }
    }
    if !report.replaced.is_empty() || !report.kept_here.is_empty() {
        report.previous_versions = Some(previous.clone());
    }
    Ok((acts, report, previous))
}

#[allow(clippy::too_many_arguments)]
fn stream_and_commit(
    layout: &LibraryLayout,
    reader: &mut ArchiveReader<'_>,
    manifest: &Manifest,
    acts: &HashMap<String, Act>,
    staging: &Path,
    previous: &Path,
    progress: &Option<Progress>,
    report: &mut ImportReport,
) -> Result<(), String> {
    let total = manifest.total_bytes();
    let mut done = 0u64;
    // 1. Stream everything into staging and check it. Nothing in the
    //    library has changed yet.
    for entry in &manifest.entries {
        let act = acts.get(item_of(entry)).copied().unwrap_or(Act::Skip);
        done += entry.size;
        if act == Act::Skip {
            reader.skip_entry(entry)?;
            Progress::report(progress, done, total);
            continue;
        }
        let staged = staging.join(&entry.path);
        if let Some(parent) = staged.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        let file =
            File::create(&staged).map_err(|error| format!("{}: {error}", staged.display()))?;
        let mut writer = BufWriter::new(file);
        reader.copy_entry(entry, &mut writer)?;
        writer
            .flush()
            .map_err(|error| format!("{}: {error}", staged.display()))?;
        Progress::report(progress, done, total);
    }

    // 2. Move each item into place, one item (file, instrument or effect
    //    folder) at a time.
    let mut items: Vec<(&str, Act)> = Vec::new();
    let mut seen = HashSet::new();
    for entry in &manifest.entries {
        let item = item_of(entry);
        if seen.insert(item) {
            items.push((item, acts.get(item).copied().unwrap_or(Act::Skip)));
        }
    }
    for (item, act) in items {
        let staged = staging.join(item);
        let destination = layout.resolve(item);
        match act {
            Act::Skip => {}
            Act::Merge => {
                if item == Section::Journal.name() {
                    merge_journal(&destination, &staged, &mut report.curation)?;
                } else {
                    merge_packs(&destination, &staged, &mut report.curation)?;
                }
            }
            Act::Add => {
                if destination.exists() {
                    // Appeared since planning; keep it and file the copy away.
                    move_path(&staged, &previous.join("other-computer").join(item))?;
                } else {
                    move_path(&staged, &destination)?;
                }
            }
            Act::TakeTheirs => {
                if destination.exists() {
                    move_path(&destination, &previous.join("this-computer").join(item))?;
                }
                move_path(&staged, &destination)?;
            }
            Act::KeepOurs => move_path(&staged, &previous.join("other-computer").join(item))?,
        }
    }
    Ok(())
}

/// Rename `from` to `to`, making parents; copy and remove when the two are
/// on different volumes.
fn move_path(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    copy_recursive(from, to)?;
    if from.is_dir() {
        fs::remove_dir_all(from)
    } else {
        fs::remove_file(from)
    }
    .map_err(|error| format!("{}: {error}", from.display()))
}

fn copy_recursive(from: &Path, to: &Path) -> Result<(), String> {
    if from.is_dir() {
        fs::create_dir_all(to).map_err(|error| format!("{}: {error}", to.display()))?;
        for entry in fs::read_dir(from)
            .map_err(|error| format!("{}: {error}", from.display()))?
            .flatten()
        {
            copy_recursive(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(from, to)
            .map(|_| ())
            .map_err(|error| format!("{}: {error}", from.display()))
    }
}
