//! User-defined tags for items in the Packages browser (modules, packages, and
//! local files).
//!
//! Manifests and `def-kind` forms ship default tags, and the user can add new
//! tags or hide manifest tags without touching read-only package files. Each
//! item is keyed by a canonical string (`kind:<id>`, `pkg:<author/name>`, or
//! `local:<module>`). Persisted as `package_tags.json` under
//! `AppPaths::user_data_root`, next to `favorites.json` and `collections.json`,
//! and best-effort the same way: a missing or unreadable file reads as no
//! overrides, and a failed write keeps the in-memory store for this session.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use eseqlisp::package::normalize_tags;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PackageTagOverlay {
    /// Tags added by the user.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<String>,
    /// Manifest/source tags explicitly removed by the user.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
}

impl PackageTagOverlay {
    fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PackageTagsStore {
    #[serde(default)]
    entries: BTreeMap<String, PackageTagOverlay>,
}

impl PackageTagsStore {
    /// Effective normalized tags for `key`: manifest tags minus user removals,
    /// plus user additions, deduplicated preserving order.
    pub(crate) fn effective_tags(&self, key: &str, manifest_tags: &[String]) -> Vec<String> {
        let base = normalize_tags(manifest_tags.iter().map(String::as_str));
        let Some(entry) = self.entries.get(key) else {
            return base;
        };
        let removed = normalize_tags(entry.removed.iter().map(String::as_str));
        let added = normalize_tags(entry.added.iter().map(String::as_str));
        let mut out: Vec<String> = base
            .into_iter()
            .filter(|tag| !removed.contains(tag))
            .collect();
        for tag in added {
            if !out.contains(&tag) {
                out.push(tag);
            }
        }
        out
    }

    /// Add one normalized tag to `key`. Returns whether the store changed.
    pub(crate) fn add_tag(&mut self, key: &str, tag: &str, manifest_tags: &[String]) -> bool {
        let tag = tag.trim().to_ascii_lowercase();
        if key.is_empty() || tag.is_empty() {
            return false;
        }
        let base = normalize_tags(manifest_tags.iter().map(String::as_str));
        let mut changed = false;
        {
            let entry = self.entries.entry(key.to_string()).or_default();
            let before = entry.removed.len();
            entry.removed.retain(|existing| !existing.eq_ignore_ascii_case(&tag));
            if entry.removed.len() != before {
                changed = true;
            }
            if !base.contains(&tag)
                && !entry.added.iter().any(|existing| existing.eq_ignore_ascii_case(&tag))
            {
                entry.added.push(tag);
                changed = true;
            }
        }
        if self.entries.get(key).is_some_and(PackageTagOverlay::is_empty) {
            self.entries.remove(key);
        }
        changed
    }

    /// Parse a user input string (single tag or comma-separated tags) and add
    /// each tag to `key`. Returns the normalized tags parsed from `input`.
    pub(crate) fn add_tags_from_input(
        &mut self,
        key: &str,
        input: &str,
        manifest_tags: &[String],
    ) -> Vec<String> {
        let parsed = normalize_tags(input.split(','));
        for tag in &parsed {
            self.add_tag(key, tag, manifest_tags);
        }
        parsed
    }

    /// Remove one tag from `key`. If it comes from the manifest, records it in
    /// `removed` so the read-only manifest is not modified. Returns whether the
    /// store changed.
    pub(crate) fn remove_tag(&mut self, key: &str, tag: &str, manifest_tags: &[String]) -> bool {
        let tag = tag.trim().to_ascii_lowercase();
        if key.is_empty() || tag.is_empty() {
            return false;
        }
        let base = normalize_tags(manifest_tags.iter().map(String::as_str));
        let mut changed = false;
        {
            let entry = self.entries.entry(key.to_string()).or_default();
            let before = entry.added.len();
            entry.added.retain(|existing| !existing.eq_ignore_ascii_case(&tag));
            if entry.added.len() != before {
                changed = true;
            }
            if base.contains(&tag)
                && !entry.removed.iter().any(|existing| existing.eq_ignore_ascii_case(&tag))
            {
                entry.removed.push(tag);
                changed = true;
            }
        }
        if self.entries.get(key).is_some_and(PackageTagOverlay::is_empty) {
            self.entries.remove(key);
        }
        changed
    }

    /// Every unique tag the user has added across all keys, sorted.
    pub(crate) fn all_added_tags(&self) -> Vec<String> {
        let mut tags = normalize_tags(
            self.entries
                .values()
                .flat_map(|entry| entry.added.iter().map(String::as_str)),
        );
        tags.sort();
        tags
    }
}

fn package_tags_path() -> PathBuf {
    sequencer::app_paths::app_paths()
        .user_data_root()
        .join("package_tags.json")
}

fn cell() -> &'static Mutex<PackageTagsStore> {
    static CELL: OnceLock<Mutex<PackageTagsStore>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(load_from(&package_tags_path())))
}

fn load_from(path: &Path) -> PackageTagsStore {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<PackageTagsStore>(&raw).ok())
        .unwrap_or_default()
}

fn save_to(path: &Path, store: &PackageTagsStore) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(store)
        .map_err(|error| format!("could not encode package tags: {error}"))?;
    std::fs::write(path, json)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

pub(crate) fn snapshot() -> PackageTagsStore {
    cell().lock().map(|store| store.clone()).unwrap_or_default()
}

pub(crate) fn add_tags(key: &str, input: &str, manifest_tags: &[String]) -> Vec<String> {
    let Ok(mut store) = cell().lock() else {
        return Vec::new();
    };
    let parsed = store.add_tags_from_input(key, input, manifest_tags);
    if !parsed.is_empty() {
        if let Err(error) = save_to(&package_tags_path(), &store) {
            eprintln!("[package_tags] {error}");
        }
    }
    parsed
}

pub(crate) fn remove_tag(key: &str, tag: &str, manifest_tags: &[String]) -> bool {
    let Ok(mut store) = cell().lock() else {
        return false;
    };
    let changed = store.remove_tag(key, tag, manifest_tags);
    if changed {
        if let Err(error) = save_to(&package_tags_path(), &store) {
            eprintln!("[package_tags] {error}");
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_tags_layer_over_manifest_tags_and_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("package_tags.json");
        let manifest = vec!["Sequencer".to_string(), "p-lock".to_string()];

        let mut store = PackageTagsStore::default();
        assert_eq!(
            store.effective_tags("kind:alez/cells:cells", &manifest),
            vec!["sequencer", "p-lock"]
        );

        let added = store.add_tags_from_input(
            "kind:alez/cells:cells",
            "Live, generative, p-lock",
            &manifest,
        );
        assert_eq!(added, vec!["live", "generative", "p-lock"]);
        assert_eq!(
            store.effective_tags("kind:alez/cells:cells", &manifest),
            vec!["sequencer", "p-lock", "live", "generative"]
        );

        assert!(store.remove_tag("kind:alez/cells:cells", "p-lock", &manifest));
        assert!(store.remove_tag("kind:alez/cells:cells", "live", &manifest));
        assert_eq!(
            store.effective_tags("kind:alez/cells:cells", &manifest),
            vec!["sequencer", "generative"]
        );

        // Re-adding a hidden manifest tag restores it without duplicating in `added`.
        assert!(store.add_tag("kind:alez/cells:cells", "p-lock", &manifest));
        assert_eq!(
            store.effective_tags("kind:alez/cells:cells", &manifest),
            vec!["sequencer", "p-lock", "generative"]
        );

        save_to(&path, &store).unwrap();
        assert_eq!(load_from(&path), store);
        assert_eq!(load_from(&dir.path().join("missing.json")), PackageTagsStore::default());

        // Removing the last custom tag cleans up the map entry completely.
        assert!(store.remove_tag("kind:alez/cells:cells", "generative", &manifest));
        assert!(store.entries.is_empty());
    }
}
