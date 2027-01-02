//! Listing what a library holds.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};

use super::{
    hex, is_junk, mtime_of, sha256_file, Entry, LibraryLayout, Manifest, Section, Unit,
    FORMAT_VERSION,
};

/// Every file of `layout` that a move would carry, sorted by path. Content
/// named files (samples, audio, art) are listed by name and size only;
/// everything else is hashed so two libraries can tell an edit apart.
/// Projects are listed only when `projects` is set.
pub fn inventory(layout: &LibraryLayout, projects: bool) -> Result<Manifest, String> {
    let mut manifest = Manifest {
        format: FORMAT_VERSION,
        ..Manifest::default()
    };
    for section in Section::ALL {
        if section == Section::Projects && !projects {
            continue;
        }
        let root = layout.resolve(section.name());
        if section.is_file() {
            if let Some(entry) = file_entry(&root, section.name().to_string(), section, true)? {
                manifest.entries.push(entry);
            }
        } else if section.content_named() {
            list_store(&root, section, &mut manifest.entries)?;
        } else if section.has_units() {
            list_units(&root, section, &mut manifest)?;
        } else {
            list_tree(&root, section.name(), section, None, &mut manifest.entries)?;
        }
    }
    manifest.entries.sort_by(|a, b| a.path.cmp(&b.path));
    manifest.units.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(manifest)
}

fn file_entry(
    path: &Path,
    library_path: String,
    section: Section,
    hash: bool,
) -> Result<Option<Entry>, String> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Ok(None);
    }
    Ok(Some(Entry {
        path: library_path,
        section,
        size: meta.len(),
        sha256: if hash { Some(sha256_file(path)?) } else { None },
        mtime: mtime_of(&meta),
        unit: None,
    }))
}

fn read_dir_sorted(dir: &Path) -> Vec<fs::DirEntry> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map(|read| read.flatten().collect())
        .unwrap_or_default();
    entries.sort_by_key(|entry| entry.file_name());
    entries
}

fn list_store(dir: &Path, section: Section, out: &mut Vec<Entry>) -> Result<(), String> {
    for item in read_dir_sorted(dir) {
        let Some(name) = item.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if is_junk(&name, false) || !name.contains('.') {
            continue;
        }
        let library_path = format!("{}/{name}", section.name());
        if let Some(entry) = file_entry(&item.path(), library_path, section, false)? {
            out.push(entry);
        }
    }
    Ok(())
}

/// Plain files under `dir`, recursively, skipping junk and symlinks.
fn list_tree(
    dir: &Path,
    prefix: &str,
    section: Section,
    unit: Option<&str>,
    out: &mut Vec<Entry>,
) -> Result<(), String> {
    for item in read_dir_sorted(dir) {
        let Some(name) = item.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Ok(kind) = item.file_type() else { continue };
        if kind.is_symlink() || is_junk(&name, kind.is_dir()) {
            continue;
        }
        let library_path = format!("{prefix}/{name}");
        if kind.is_dir() {
            list_tree(&item.path(), &library_path, section, unit, out)?;
        } else if let Some(mut entry) = file_entry(&item.path(), library_path, section, true)? {
            entry.unit = unit.map(str::to_string);
            out.push(entry);
        }
    }
    Ok(())
}

/// Instruments or effects: each folder holding `dsp.lisp`, and each flat
/// `<name>.lisp`, is a unit. Other files (preset banks beside a folder,
/// `.package-presets/`) are plain files.
fn list_units(dir: &Path, section: Section, manifest: &mut Manifest) -> Result<(), String> {
    walk_units(dir, section.name(), section, manifest)
}

fn walk_units(
    dir: &Path,
    prefix: &str,
    section: Section,
    manifest: &mut Manifest,
) -> Result<(), String> {
    for item in read_dir_sorted(dir) {
        let Some(name) = item.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Ok(kind) = item.file_type() else { continue };
        if kind.is_symlink() || is_junk(&name, kind.is_dir()) {
            continue;
        }
        let library_path = format!("{prefix}/{name}");
        let path = item.path();
        if kind.is_dir() {
            if name == ".package-presets" {
                list_tree(&path, &library_path, section, None, &mut manifest.entries)?;
            } else if path.join("dsp.lisp").is_file() {
                let start = manifest.entries.len();
                list_tree(
                    &path,
                    &library_path,
                    section,
                    Some(&library_path),
                    &mut manifest.entries,
                )?;
                let unit = unit_of(&library_path, &manifest.entries[start..], false);
                manifest.units.push(unit);
            } else {
                walk_units(&path, &library_path, section, manifest)?;
            }
        } else if name.ends_with(".lisp") && name != "dsp.lisp" && name != "ui.lisp" {
            if let Some(mut entry) = file_entry(&path, library_path.clone(), section, true)? {
                entry.unit = Some(library_path.clone());
                let unit = unit_of(&library_path, std::slice::from_ref(&entry), true);
                manifest.entries.push(entry);
                manifest.units.push(unit);
            }
        } else if let Some(entry) = file_entry(&path, library_path, section, true)? {
            manifest.entries.push(entry);
        }
    }
    Ok(())
}

/// A unit's identity: the hash of each file's path inside the unit and its
/// hash, in path order. Two folders with the same files hash the same on
/// any computer.
pub(crate) fn unit_of(unit_path: &str, files: &[Entry], flat: bool) -> Unit {
    let mut lines: BTreeMap<&str, &str> = BTreeMap::new();
    for entry in files {
        let inner = entry.path.strip_prefix(unit_path).unwrap_or(&entry.path);
        lines.insert(inner, entry.sha256.as_deref().unwrap_or(""));
    }
    let mut hasher = Sha256::new();
    for (inner, sha) in lines {
        hasher.update(inner.as_bytes());
        hasher.update(b"\0");
        hasher.update(sha.as_bytes());
        hasher.update(b"\n");
    }
    Unit {
        path: unit_path.to_string(),
        digest: hex(&hasher.finalize()),
        mtime: files.iter().map(|entry| entry.mtime).max().unwrap_or(0),
        flat,
    }
}
