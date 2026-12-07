//! Persisted UI preferences (`ui.json` beside `prefs.json`).
//!
//! Best-effort persistence matching `audio/worker_prefs.rs`: read or write
//! failures fall back to defaults rather than blocking startup or zoom actions.

use std::io::Write;
use std::path::{Path, PathBuf};

use eseqlisp::editor::{DEFAULT_UI_ZOOM, MAX_UI_ZOOM, MIN_UI_ZOOM};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
struct UiPrefs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ui_zoom: Option<f32>,
}

fn prefs_path() -> PathBuf {
    sequencer::app_paths::app_paths()
        .preferences_path()
        .with_file_name("ui.json")
}

fn sanitize_ui_zoom(zoom: f32) -> Option<f32> {
    if zoom.is_finite() && (MIN_UI_ZOOM..=MAX_UI_ZOOM).contains(&zoom) {
        Some((zoom * 100.0).round() / 100.0)
    } else {
        None
    }
}

pub(crate) fn load_ui_zoom_from(path: &Path) -> f32 {
    let Ok(bytes) = std::fs::read(path) else {
        return DEFAULT_UI_ZOOM;
    };
    let Ok(prefs) = serde_json::from_slice::<UiPrefs>(&bytes) else {
        return DEFAULT_UI_ZOOM;
    };
    prefs
        .ui_zoom
        .and_then(sanitize_ui_zoom)
        .unwrap_or(DEFAULT_UI_ZOOM)
}

pub(crate) fn save_ui_zoom_to(path: &Path, zoom: f32) -> Result<(), String> {
    let sanitized = sanitize_ui_zoom(zoom).ok_or_else(|| format!("invalid ui_zoom {zoom}"))?;
    let parent = path
        .parent()
        .ok_or("UI preferences have no parent directory")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let mut prefs: UiPrefs = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    prefs.ui_zoom = if (sanitized - DEFAULT_UI_ZOOM).abs() < 1e-4 {
        None
    } else {
        Some(sanitized)
    };
    let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec_pretty(&prefs).map_err(|e| e.to_string())?;
    file.write_all(&bytes).map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    file.persist(path).map_err(|e| e.to_string())?;
    Ok(())
}

pub(crate) fn load_ui_zoom() -> f32 {
    load_ui_zoom_from(&prefs_path())
}

pub(crate) fn save_ui_zoom(zoom: f32) {
    let path = prefs_path();
    if let Err(error) = save_ui_zoom_to(&path, zoom) {
        eprintln!("[ui-prefs] could not write {}: {error}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_zoom_round_trips_and_rejects_out_of_range_values() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("ui.json");
        assert_eq!(load_ui_zoom_from(&path), DEFAULT_UI_ZOOM);

        save_ui_zoom_to(&path, 1.3).expect("save 1.3");
        assert!((load_ui_zoom_from(&path) - 1.3).abs() < 1e-4);

        save_ui_zoom_to(&path, DEFAULT_UI_ZOOM).expect("reset to default");
        assert_eq!(load_ui_zoom_from(&path), DEFAULT_UI_ZOOM);

        std::fs::write(&path, r#"{"ui_zoom": 9.5}"#).expect("write out-of-range");
        assert_eq!(load_ui_zoom_from(&path), DEFAULT_UI_ZOOM);
    }
}
