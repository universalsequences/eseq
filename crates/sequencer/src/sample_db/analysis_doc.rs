//! Song analysis documents (spores-spec §3.4-3.5).
//!
//! `<library>/analysis/<song-hash>/<recipe-slug>.json`, written atomically by
//! the stem job. Durable but recomputable, so it lives beside the store, not
//! in the journal; rebuilding the index projects it into attributes again.
//! The user's corrections are `analysis_patch` journal facts, applied over
//! the document on read; patches are per recipe.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, Result};
use serde::{Deserialize, Serialize};

use super::attrs::AttrValue;
use super::{sql_io_error, sql_json_error, store, SampleDb, UserFact};

/// The directory of analysis documents beside `samples.db`.
pub const ANALYSIS_DIR: &str = "analysis";

/// The document version this build writes and reads.
pub const ANALYSIS_SCHEMA: u32 = 1;

/// The attributes a document projects onto its song.
pub const PROJECTED_ATTRS: [&str; 4] = ["bpm", "key", "duration_ms", "stems"];

pub(super) const PATCHES_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS analysis_patches (
    id     INTEGER PRIMARY KEY,
    song   TEXT NOT NULL,
    recipe TEXT NOT NULL,
    patch  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_analysis_patches_song ON analysis_patches(song, recipe, id);
"#;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct KeyEstimate {
    #[serde(default, deserialize_with = "null_default")]
    pub value: String,
    #[serde(default, deserialize_with = "null_default", skip_serializing_if = "BTreeMap::is_empty")]
    pub scores: BTreeMap<String, f64>,
    /// What the tool says besides (source, both estimates, …), kept.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// A JSON `null` reads as the field's default: the tool writes the fields
/// it cannot know (song, stems) as null for the host to fill.
fn null_default<'de, D, T>(deserializer: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// The analysis of one song by one recipe. Fields this build does not know
/// are kept in `extra` and written back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AnalysisDoc {
    #[serde(default, deserialize_with = "null_default")]
    pub schema: u32,
    #[serde(default, deserialize_with = "null_default")]
    pub song: String,
    #[serde(default, deserialize_with = "null_default")]
    pub recipe: String,
    /// role -> stem hash
    #[serde(default, deserialize_with = "null_default")]
    pub stems: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_frames: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpm: Option<f64>,
    /// Seconds.
    #[serde(default, deserialize_with = "null_default")]
    pub beats: Vec<f64>,
    #[serde(default, deserialize_with = "null_default")]
    pub downbeats: Vec<f64>,
    #[serde(default, deserialize_with = "null_default")]
    pub beat_positions: Vec<u32>,
    #[serde(default, deserialize_with = "null_default")]
    pub segments: Vec<Segment>,
    /// role (and "mix") -> integrated LUFS per segment (null where a
    /// segment is silent).
    #[serde(default, deserialize_with = "null_default")]
    pub loudness: BTreeMap<String, Vec<Option<f64>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<KeyEstimate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_ref: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// A correction to one recipe's document (spores-spec §3.5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AnalysisPatch {
    pub song: String,
    pub recipe: String,
    /// Seconds added to every beat, downbeat and segment boundary (moves the
    /// grid onto the real first downbeat).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downbeat_offset_s: Option<f64>,
    /// 0.5 halves the tempo (every other beat), 2 doubles it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bpm_scale: Option<f64>,
    /// Replaces the section list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segments: Option<Vec<Segment>>,
}

impl AnalysisDoc {
    /// The recipe of the stems this analysis ran on (the tool's
    /// `stem_recipe`), when it says.
    pub fn stem_recipe(&self) -> Option<&str> {
        self.extra.get("stem_recipe").and_then(serde_json::Value::as_str)
    }

    pub fn apply_patch(&mut self, patch: &AnalysisPatch) {
        if let Some(offset) = patch.downbeat_offset_s.filter(|offset| offset.is_finite()) {
            for time in self.beats.iter_mut().chain(self.downbeats.iter_mut()) {
                *time += offset;
            }
            for segment in &mut self.segments {
                segment.start += offset;
                segment.end += offset;
            }
        }
        if let Some(scale) = patch.bpm_scale.filter(|scale| scale.is_finite() && *scale > 0.0) {
            self.bpm = self.bpm.map(|bpm| bpm * scale);
            if (scale - 0.5).abs() < 1e-9 {
                self.beats = self.beats.iter().step_by(2).copied().collect();
                self.beat_positions = self.beat_positions.iter().step_by(2).copied().collect();
            } else if (scale - 2.0).abs() < 1e-9 && self.beats.len() > 1 {
                let mut doubled = Vec::with_capacity(self.beats.len() * 2);
                for pair in self.beats.windows(2) {
                    doubled.push(pair[0]);
                    doubled.push((pair[0] + pair[1]) / 2.0);
                }
                doubled.extend(self.beats.last());
                self.beats = doubled;
                self.beat_positions.clear();
            }
        }
        if let Some(segments) = &patch.segments {
            self.segments = segments.clone();
        }
    }

    /// The attributes the document projects onto its song, with
    /// `duration_ms` taken from the file when known.
    pub fn projected_attrs(&self, file_duration_ms: Option<f64>) -> Vec<(&'static str, Option<AttrValue>)> {
        let duration_ms = file_duration_ms.or_else(|| {
            let rate = f64::from(self.sample_rate?.max(1));
            Some(self.duration_frames? as f64 * 1000.0 / rate)
        });
        let roles: Vec<&str> = self.stems.keys().map(String::as_str).collect();
        vec![
            ("bpm", self.bpm.filter(|bpm| bpm.is_finite() && *bpm > 0.0).map(AttrValue::Num)),
            (
                "key",
                self.key
                    .as_ref()
                    .map(|key| key.value.trim())
                    .filter(|key| !key.is_empty())
                    .map(|key| AttrValue::Text(key.to_string())),
            ),
            ("duration_ms", duration_ms.map(|ms| AttrValue::Num(ms.round()))),
            ("stems", (!roles.is_empty()).then(|| AttrValue::Text(roles.join(",")))),
        ]
    }
}

/// The detector origin of a recipe's projected attributes.
pub fn detect_origin(recipe: &str) -> String {
    format!("detect:{recipe}")
}

/// A recipe as a file name: anything outside `[A-Za-z0-9.+@_-]` becomes `_`.
pub fn recipe_slug(recipe: &str) -> String {
    let slug: String = recipe
        .trim()
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ".+@_-".contains(ch) { ch } else { '_' })
        .collect();
    let slug = slug.trim_start_matches('.').to_string();
    if slug.is_empty() { "default".to_string() } else { slug }
}

pub fn song_dir(library_root: &Path, song: &str) -> PathBuf {
    library_root.join(ANALYSIS_DIR).join(song.trim())
}

pub fn doc_path(library_root: &Path, song: &str, recipe: &str) -> PathBuf {
    song_dir(library_root, song).join(format!("{}.json", recipe_slug(recipe)))
}

/// Write `doc` to its place, atomically.
pub fn write_doc(library_root: &Path, doc: &AnalysisDoc) -> std::result::Result<PathBuf, String> {
    let path = doc_path(library_root, &doc.song, &doc.recipe);
    let dir = path.parent().expect("doc path has a parent");
    fs::create_dir_all(dir).map_err(|error| format!("failed to create {}: {error}", dir.display()))?;
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    let bytes = serde_json::to_vec_pretty(doc).map_err(|error| format!("failed to encode analysis: {error}"))?;
    fs::write(&tmp, bytes).map_err(|error| format!("failed to write {}: {error}", tmp.display()))?;
    fs::rename(&tmp, &path).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        format!("failed to move {} into place: {error}", path.display())
    })?;
    Ok(path)
}

/// The document of `song` by `recipe`, as written (no patches).
pub fn read_doc(library_root: &Path, song: &str, recipe: &str) -> std::result::Result<Option<AnalysisDoc>, String> {
    read_doc_file(&doc_path(library_root, song, recipe))
}

fn read_doc_file(path: &Path) -> std::result::Result<Option<AnalysisDoc>, String> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("failed to read {}: {error}", path.display())),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| format!("failed to parse {}: {error}", path.display()))
}

/// Every document of `song`, newest file first.
pub fn docs_for(library_root: &Path, song: &str) -> Vec<AnalysisDoc> {
    let Ok(entries) = fs::read_dir(song_dir(library_root, song)) else {
        return Vec::new();
    };
    let mut docs: Vec<(std::time::SystemTime, AnalysisDoc)> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| {
            let modified = entry.metadata().and_then(|meta| meta.modified()).ok()?;
            let doc = read_doc_file(&entry.path()).ok()??;
            Some((modified, doc))
        })
        .collect();
    docs.sort_by(|a, b| b.0.cmp(&a.0));
    docs.into_iter().map(|(_, doc)| doc).collect()
}

impl SampleDb {
    /// The library directory (beside `samples.db`), when this index has one.
    pub fn library_root(&self) -> Option<&Path> {
        self.store_path.as_deref().and_then(Path::parent)
    }

    /// The analysis of `song` by `recipe` (else its current stem recipe,
    /// else its newest document) with the user's patches applied.
    pub fn song_analysis(&self, song: &str, recipe: Option<&str>) -> std::result::Result<Option<AnalysisDoc>, String> {
        let Some(root) = self.library_root() else {
            return Ok(None);
        };
        let song = song.trim();
        let doc = match recipe.map(str::trim).filter(|recipe| !recipe.is_empty()) {
            // A document's own (full) recipe, else a stem recipe.
            Some(recipe) => match read_doc(root, song, recipe)? {
                Some(doc) => Some(doc),
                None => docs_for(root, song).into_iter().find(|doc| doc.stem_recipe() == Some(recipe)),
            },
            // The newest document of the current stem set, else the newest.
            None => {
                let current = self.stem_recipes(song).map_err(|error| error.to_string())?.into_iter().next();
                let docs = docs_for(root, song);
                let of_current = current
                    .as_deref()
                    .and_then(|current| docs.iter().position(|doc| doc.stem_recipe() == Some(current)));
                match of_current {
                    Some(index) => docs.into_iter().nth(index),
                    None => docs.into_iter().next(),
                }
            }
        };
        let Some(mut doc) = doc else {
            return Ok(None);
        };
        for patch in self.analysis_patches(song, &doc.recipe).map_err(|error| error.to_string())? {
            doc.apply_patch(&patch);
        }
        Ok(Some(doc))
    }

    /// The user's corrections to `song` by `recipe`, oldest first.
    pub fn analysis_patches(&self, song: &str, recipe: &str) -> Result<Vec<AnalysisPatch>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT patch FROM analysis_patches WHERE song = ? AND recipe = ? ORDER BY id")?;
        let patches = stmt
            .query_map(params![song, recipe], |row| row.get::<_, String>(0))?
            .filter_map(|patch| patch.ok().and_then(|patch| serde_json::from_str(&patch).ok()))
            .collect();
        Ok(patches)
    }

    /// Record a correction (journaled) and project the corrected document.
    pub fn patch_analysis(&mut self, patch: AnalysisPatch) -> Result<()> {
        let fact = UserFact::AnalysisPatch(patch);
        self.append_user_fact(&fact)?;
        self.apply_user_fact(fact)
    }

    /// Project the (patched) document of `song` by `recipe` onto the song's
    /// attributes under `detect:<recipe>`, replacing what any other recipe's
    /// document said.
    pub fn project_analysis(&self, song: &str, recipe: &str) -> Result<()> {
        let Some(doc) = self.song_analysis(song, Some(recipe)).map_err(analysis_error)? else {
            return Ok(());
        };
        let duration_ms = self.library_root().and_then(|root| {
            let path = store::stored_sample_path(&root.join("samples"), song)?;
            let info = eseqlisp::audio::sample::wav_info(&path).ok()?;
            Some(info.seconds() * 1000.0)
        });
        self.clear_attr_layers(song, "detect:", &PROJECTED_ATTRS)?;
        let values: Vec<(&str, Option<AttrValue>, Option<f64>)> = doc
            .projected_attrs(duration_ms)
            .into_iter()
            .map(|(name, value)| (name, value, None))
            .collect();
        self.put_detected_attrs(song, &detect_origin(&doc.recipe), &values)
    }

    /// Project every song's current document again: the detected layers are
    /// not journaled, so a rebuilt index needs this.
    pub(super) fn reproject_all_analysis(&self) -> Result<()> {
        let Some(root) = self.library_root() else {
            return Ok(());
        };
        let Ok(entries) = fs::read_dir(root.join(ANALYSIS_DIR)) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(song) = name.to_str().filter(|song| super::is_content_hash(song)) else {
                continue;
            };
            if !self.contains_sample(song)? {
                continue;
            }
            let Some(doc) = self.song_analysis(song, None).map_err(analysis_error)? else {
                continue;
            };
            self.project_analysis(song, &doc.recipe)?;
        }
        Ok(())
    }
}

pub(super) fn apply_patch_fact(db: &SampleDb, patch: &AnalysisPatch) -> Result<()> {
    if patch.song.trim().is_empty() {
        return Ok(());
    }
    let encoded = serde_json::to_string(patch).map_err(sql_json_error)?;
    db.conn.execute(
        "INSERT INTO analysis_patches(song, recipe, patch) VALUES (?, ?, ?)",
        params![patch.song.trim(), patch.recipe.trim(), encoded],
    )?;
    // Only the current recipe's corrections reach the attributes.
    let current = db.song_analysis(patch.song.trim(), None).map_err(analysis_error)?.map(|doc| doc.recipe);
    if current.as_deref().is_none_or(|current| current == patch.recipe.trim()) {
        db.project_analysis(patch.song.trim(), patch.recipe.trim())?;
    }
    Ok(())
}

fn analysis_error(error: String) -> rusqlite::Error {
    sql_io_error(std::io::Error::other(error))
}
