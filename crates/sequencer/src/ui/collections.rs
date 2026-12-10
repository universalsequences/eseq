//! Coloured collections: the user's own marks on browser items.
//!
//! One palette colour per item, keyed by a string the browser builds
//! (`sound:<path>`, `kit:<path>`, `sample:<path>`), so any kind of row can
//! carry one without its file format knowing. Persisted as `collections.json`
//! under `AppPaths::user_data_root`, next to `favorites.json` and best-effort
//! the same way: a missing or unreadable file reads as no colours, and a
//! failed write keeps the in-memory map for this session.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

static EPOCH: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Default, Serialize, Deserialize)]
struct CollectionsFile {
    /// Item key to track-palette colour index.
    #[serde(default)]
    colors: BTreeMap<String, u8>,
}

fn collections_path() -> PathBuf {
    sequencer::app_paths::app_paths().user_data_root().join("collections.json")
}

fn cell() -> &'static Mutex<BTreeMap<String, u8>> {
    static CELL: OnceLock<Mutex<BTreeMap<String, u8>>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(load_from(&collections_path())))
}

fn load_from(path: &Path) -> BTreeMap<String, u8> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<CollectionsFile>(&raw).ok())
        .map(|file| file.colors)
        .unwrap_or_default()
}

fn save_to(path: &Path, colors: &BTreeMap<String, u8>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(&CollectionsFile { colors: colors.clone() })
        .map_err(|error| format!("could not encode collections: {error}"))?;
    std::fs::write(path, json).map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// Monotonic counter bumped whenever any item's collection colour changes.
pub(crate) fn epoch() -> u64 {
    EPOCH.load(Ordering::Relaxed)
}

/// The colour `key` carries, if any.
pub(crate) fn color_of(key: &str) -> Option<u8> {
    cell().lock().ok().and_then(|colors| colors.get(key).copied())
}

/// Every `(stripped_key, color)` entry whose key begins with `prefix`.
pub(crate) fn entries_with_prefix(prefix: &str) -> Vec<(String, u8)> {
    let Ok(colors) = cell().lock() else {
        return Vec::new();
    };
    entries_with_prefix_in(&colors, prefix)
}

/// Every stripped key with `prefix` currently assigned to `color`.
pub(crate) fn keys_for_prefix_and_color(prefix: &str, color: u8) -> Vec<String> {
    let Ok(colors) = cell().lock() else {
        return Vec::new();
    };
    keys_for_prefix_and_color_in(&colors, prefix, color)
}

fn entries_with_prefix_in(colors: &BTreeMap<String, u8>, prefix: &str) -> Vec<(String, u8)> {
    colors
        .iter()
        .filter_map(|(key, &color)| key.strip_prefix(prefix).map(|rest| (rest.to_string(), color)))
        .collect()
}

fn keys_for_prefix_and_color_in(
    colors: &BTreeMap<String, u8>,
    prefix: &str,
    target_color: u8,
) -> Vec<String> {
    colors
        .iter()
        .filter_map(|(key, &color)| {
            (color == target_color)
                .then(|| key.strip_prefix(prefix).map(str::to_string))
                .flatten()
        })
        .collect()
}

/// Give `key` a colour, or with `None` take its colour away.
pub(crate) fn set_color(key: &str, color: Option<u8>) {
    let Ok(mut colors) = cell().lock() else {
        return;
    };
    match color {
        Some(color) => {
            colors.insert(key.to_string(), color);
        }
        None => {
            colors.remove(key);
        }
    }
    EPOCH.fetch_add(1, Ordering::Relaxed);
    if let Err(error) = save_to(&collections_path(), &colors) {
        eprintln!("[collections] {error}");
    }
}

/// Carry a color from `old` to `new` (a renamed file).
pub(crate) fn move_key(old: &str, new: &str) {
    if old == new {
        return;
    }
    let Ok(mut colors) = cell().lock() else {
        return;
    };
    if let Some(color) = colors.remove(old) {
        colors.insert(new.to_string(), color);
        EPOCH.fetch_add(1, Ordering::Relaxed);
        if let Err(error) = save_to(&collections_path(), &colors) {
            eprintln!("[collections] {error}");
        }
    }
}

/// `name`, or `name 2`, `name 3`, … : the first that `taken` does not hold.
pub(crate) fn unused_name(name: &str, taken: impl Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    (2..)
        .map(|n| format!("{name} {n}"))
        .find(|candidate| !taken(candidate))
        .unwrap_or_else(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_round_trip_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("collections.json");
        let mut colors = BTreeMap::new();
        colors.insert("sound:/a/Bass.sound".to_string(), 3);
        save_to(&path, &colors).unwrap();
        assert_eq!(load_from(&path), colors);
        assert!(load_from(&dir.path().join("missing.json")).is_empty());
    }

    #[test]
    fn a_taken_name_gets_the_next_free_number() {
        assert_eq!(unused_name("Bass", |_| false), "Bass");
        assert_eq!(unused_name("Bass", |n| n == "Bass" || n == "Bass 2"), "Bass 3");
    }

    #[test]
    fn prefix_queries_filter_by_prefix_and_color() {
        let mut colors = BTreeMap::new();
        colors.insert("sound:/a/Bass.sound".to_string(), 1);
        colors.insert("sample:samples/kick.wav".to_string(), 2);
        colors.insert("sample:samples/snare.wav".to_string(), 0);
        colors.insert("sample:samples/hat.wav".to_string(), 2);

        assert_eq!(
            entries_with_prefix_in(&colors, "sample:"),
            vec![
                ("samples/hat.wav".to_string(), 2),
                ("samples/kick.wav".to_string(), 2),
                ("samples/snare.wav".to_string(), 0),
            ]
        );
        assert_eq!(
            keys_for_prefix_and_color_in(&colors, "sample:", 2),
            vec!["samples/hat.wav".to_string(), "samples/kick.wav".to_string()]
        );
        assert!(keys_for_prefix_and_color_in(&colors, "sample:", 1).is_empty());
    }
}
