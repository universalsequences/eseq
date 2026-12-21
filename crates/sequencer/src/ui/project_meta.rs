//! User stars and tags for saved projects in the browser's Projects tab.
//!
//! Keyed by project name (matching `sequencer::project::list_project_entries`).
//! Persisted as `project_meta.json` under `AppPaths::user_data_root`, next to
//! `favorites.json`, `collections.json`, and `package_tags.json`, and
//! best-effort the same way: a missing or unreadable file reads as empty, and
//! a failed write keeps the in-memory store for this session.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use eseqlisp::package::normalize_tags;
use serde::{Deserialize, Serialize};

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProjectEntryMeta {
    #[serde(default, skip_serializing_if = "is_false")]
    pub starred: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl ProjectEntryMeta {
    fn is_empty(&self) -> bool {
        !self.starred && self.tags.is_empty()
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProjectMetaStore {
    #[serde(default)]
    entries: BTreeMap<String, ProjectEntryMeta>,
}

impl ProjectMetaStore {
    pub(crate) fn is_starred(&self, name: &str) -> bool {
        self.entries.get(name).is_some_and(|entry| entry.starred)
    }

    pub(crate) fn toggle_star(&mut self, name: &str) -> bool {
        if name.trim().is_empty() {
            return false;
        }
        let now_starred = {
            let entry = self.entries.entry(name.to_string()).or_default();
            entry.starred = !entry.starred;
            entry.starred
        };
        if self.entries.get(name).is_some_and(ProjectEntryMeta::is_empty) {
            self.entries.remove(name);
        }
        now_starred
    }

    pub(crate) fn tags_of(&self, name: &str) -> Vec<String> {
        let Some(entry) = self.entries.get(name) else {
            return Vec::new();
        };
        normalize_tags(entry.tags.iter().map(String::as_str))
    }

    pub(crate) fn add_tag(&mut self, name: &str, tag: &str) -> bool {
        let tag = tag.trim().to_ascii_lowercase();
        if name.trim().is_empty() || tag.is_empty() {
            return false;
        }
        let entry = self.entries.entry(name.to_string()).or_default();
        if entry.tags.iter().any(|existing| existing.eq_ignore_ascii_case(&tag)) {
            return false;
        }
        entry.tags.push(tag);
        true
    }

    /// Parse a single tag or comma-separated tags and add each to `name`.
    /// Returns the normalized tags that were newly added.
    pub(crate) fn add_tags_from_input(&mut self, name: &str, input: &str) -> Vec<String> {
        if name.trim().is_empty() {
            return Vec::new();
        }
        let parsed = normalize_tags(input.split(','));
        let mut added = Vec::new();
        for tag in parsed {
            if self.add_tag(name, &tag) {
                added.push(tag);
            }
        }
        added
    }

    pub(crate) fn remove_tag(&mut self, name: &str, tag: &str) -> bool {
        let tag = tag.trim().to_ascii_lowercase();
        if name.trim().is_empty() || tag.is_empty() {
            return false;
        }
        let Some(entry) = self.entries.get_mut(name) else {
            return false;
        };
        let before = entry.tags.len();
        entry.tags.retain(|existing| !existing.eq_ignore_ascii_case(&tag));
        let changed = entry.tags.len() != before;
        if entry.is_empty() {
            self.entries.remove(name);
        }
        changed
    }

    /// Every unique normalized tag across all stored projects, sorted.
    pub(crate) fn all_tags(&self) -> Vec<String> {
        let mut tags = normalize_tags(
            self.entries
                .values()
                .flat_map(|entry| entry.tags.iter().map(String::as_str)),
        );
        tags.sort();
        tags
    }
}

fn project_meta_path() -> PathBuf {
    sequencer::app_paths::app_paths()
        .user_data_root()
        .join("project_meta.json")
}

fn cell() -> &'static Mutex<ProjectMetaStore> {
    static CELL: OnceLock<Mutex<ProjectMetaStore>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(load_from(&project_meta_path())))
}

fn load_from(path: &Path) -> ProjectMetaStore {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<ProjectMetaStore>(&raw).ok())
        .unwrap_or_default()
}

fn save_to(path: &Path, store: &ProjectMetaStore) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(store)
        .map_err(|error| format!("could not encode project metadata: {error}"))?;
    std::fs::write(path, json)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

fn persist(store: &ProjectMetaStore) {
    if let Err(error) = save_to(&project_meta_path(), store) {
        eprintln!("[project_meta] {error}");
    }
}

pub(crate) fn snapshot() -> ProjectMetaStore {
    cell().lock().map(|store| store.clone()).unwrap_or_default()
}

pub(crate) fn is_starred(name: &str) -> bool {
    cell().lock().map(|store| store.is_starred(name)).unwrap_or(false)
}

pub(crate) fn toggle_star(name: &str) -> bool {
    let Ok(mut store) = cell().lock() else {
        return false;
    };
    let now_starred = store.toggle_star(name);
    persist(&store);
    now_starred
}

pub(crate) fn tags_of(name: &str) -> Vec<String> {
    cell().lock().map(|store| store.tags_of(name)).unwrap_or_default()
}

pub(crate) fn add_tags(name: &str, input: &str) -> Vec<String> {
    let Ok(mut store) = cell().lock() else {
        return Vec::new();
    };
    let added = store.add_tags_from_input(name, input);
    if !added.is_empty() {
        persist(&store);
    }
    added
}

pub(crate) fn remove_tag(name: &str, tag: &str) -> bool {
    let Ok(mut store) = cell().lock() else {
        return false;
    };
    let changed = store.remove_tag(name, tag);
    if changed {
        persist(&store);
    }
    changed
}

pub(crate) fn all_tags() -> Vec<String> {
    cell().lock().map(|store| store.all_tags()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_stars_and_tags_round_trip_and_clean_up_empty_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("project_meta.json");
        assert_eq!(load_from(&path), ProjectMetaStore::default());

        let mut store = ProjectMetaStore::default();
        assert!(!store.is_starred("jam-01"));
        assert!(store.toggle_star("jam-01"));
        assert!(store.is_starred("jam-01"));

        let added = store.add_tags_from_input("jam-01", " Techno, 130bpm , techno, ");
        assert_eq!(added, vec!["techno", "130bpm"]);
        assert_eq!(store.tags_of("jam-01"), vec!["techno", "130bpm"]);

        // Re-adding an existing tag reports no new additions.
        assert!(store.add_tags_from_input("jam-01", "TECHNO").is_empty());

        store.add_tags_from_input("ambient-2", "ambient, live");
        assert_eq!(store.all_tags(), vec!["130bpm", "ambient", "live", "techno"]);

        save_to(&path, &store).unwrap();
        assert_eq!(load_from(&path), store);

        assert!(store.remove_tag("jam-01", "TECHNO"));
        assert!(!store.remove_tag("jam-01", "missing"));
        assert_eq!(store.tags_of("jam-01"), vec!["130bpm"]);
        assert!(store.remove_tag("jam-01", "130bpm"));
        assert!(store.is_starred("jam-01"));

        // Unstarring once tags are gone drops the empty entry.
        assert!(!store.toggle_star("jam-01"));
        assert!(!store.entries.contains_key("jam-01"));
    }

    #[test]
    fn unreadable_project_meta_file_reads_as_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("project_meta.json");
        std::fs::write(&path, "{broken json").unwrap();
        assert_eq!(load_from(&path), ProjectMetaStore::default());
    }
}
