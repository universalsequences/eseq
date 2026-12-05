//! Where a sample came from: sources, captures, and derivations
//! (`docs/sample-provenance-spec.md`).
//!
//! A **source** is a thing a sample is from (a record, a piece of gear, a
//! downloaded pack). What each origin says about it is kept in a layer and the
//! `sources` row is resolved from the layers. A **capture** is how the audio
//! arrived (a YouTube video, a file). A **derivation** names the parent sample
//! a region or resample was made from. `sample_effective` is derived from all
//! three and is rebuilt whole by [`refresh_effective`].

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, Connection, OptionalExtension, Result, Row};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::{RegionOrigin, SampleDb, UserFact, REGION_METHOD};
use crate::sample_manifest::{PackageSource, SourceRef};

/// The layer columns, in `sources` and `source_layers` alike. Any other field
/// of a fact is kept in the layer's `extra` JSON.
const LAYER_FIELDS: [&str; 9] = [
    "creator",
    "creator_sort",
    "title",
    "year",
    "original_year",
    "label",
    "catno",
    "country",
    "format",
];
const INTEGER_FIELDS: [&str; 2] = ["year", "original_year"];

/// Orders layers best first: the user, then packages, then providers and
/// detectors, then what an import read from a file, then the legacy import.
pub(super) const ORIGIN_RANK_SQL: &str = "CASE WHEN origin = 'user' THEN 0 WHEN origin LIKE 'pkg:%' THEN 1 \
     WHEN origin = 'file' THEN 3 WHEN origin = 'legacy' THEN 4 ELSE 2 END";

pub(super) fn origin_rank(origin: &str) -> u8 {
    match origin {
        "user" => 0,
        "file" => 3,
        "legacy" => 4,
        origin if origin.starts_with("pkg:") => 1,
        _ => 2,
    }
}

/// The legacy tables this schema replaces, kept as `legacy_<name>` until the
/// conversion (spec §7) has read them.
const LEGACY_TABLES: [&str; 7] = [
    "sources",
    "source_contributors",
    "source_refs",
    "source_assets",
    "sample_origins",
    "source_metadata_guesses",
    "package_sources",
];

/// The legacy table names this schema does not reuse.
const STRAY_LEGACY_TABLES: [&str; 4] =
    ["sample_origins", "package_sources", "source_contributors", "source_metadata_guesses"];

const SOURCE_ENTITY: &str = "source";
const CAPTURE_ENTITY: &str = "capture";

/// An image attached to a source: `role` is `front`, `back`, `label`, ….
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceImage {
    pub role: String,
    pub hash: String,
    /// The file extension in `sample-assets/` when it is not `jpg`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ext: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCredit {
    pub role: String,
    pub name: String,
}

/// A genre, style, or category of a source (not a sample tag).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceTag {
    pub facet: String,
    pub name: String,
}

/// What one origin states about a source. `fields` holds the layer columns
/// (`creator`, `title`, `year`, …); a field set to null clears that origin's
/// value and lets a lower layer show through. `credits` and `tags` replace the
/// origin's list when present.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SourceFact {
    /// The wire id. Empty asks [`SampleDb::put_source`] to mint one.
    #[serde(default)]
    pub id: String,
    /// The layer a journal fact writes when it is not the user's own word:
    /// `file` for what an import read from tags, `legacy` for the old
    /// library's rows. Absent means the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub fields: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<SourceRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<SourceImage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credits: Option<Vec<SourceCredit>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<SourceTag>>,
}

impl SourceFact {
    /// The origin a journal fact is applied under. A journal cannot speak
    /// for a package.
    pub(super) fn layer_origin(&self) -> &str {
        match self.layer.as_deref().map(str::trim) {
            Some(layer) if !layer.is_empty() && !layer.starts_with("pkg:") => layer,
            _ => "user",
        }
    }
}

/// How audio reached the library. Absent fields are left as they are.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureFact {
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub medium: Option<String>,
    /// What identifies it within the medium: a video id, a path.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uploader: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<SourceImage>,
    /// The source this is a capture of: `Some(None)` clears the link.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub source: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_pos: Option<String>,
}

/// Keeps "the key is there and null" apart from "the key is absent".
fn present<'de, D, T>(deserializer: D) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// A source as resolved from its layers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceRow {
    pub uid: String,
    pub kind: String,
    pub creator: Option<String>,
    pub title: Option<String>,
    pub year: Option<i64>,
    pub original_year: Option<i64>,
    pub label: Option<String>,
    pub catno: Option<String>,
    pub country: Option<String>,
    pub format: Option<String>,
    pub image_hash: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaptureRow {
    pub uid: String,
    pub medium: String,
    pub reference: Option<String>,
    pub url: Option<String>,
    pub title: Option<String>,
    pub uploader: Option<String>,
    /// The source this is a capture of, by wire id.
    pub source: Option<String>,
    pub thumb_hash: Option<String>,
}

impl SampleDb {
    /// State what the user knows about a source, creating it when it is new.
    /// Returns its wire id, which is an existing source's when an identifying
    /// ref converged onto one.
    pub fn put_source(&mut self, mut fact: SourceFact) -> Result<String> {
        if fact.id.trim().is_empty() {
            fact.id = mint_uid();
        }
        self.append_user_fact(&UserFact::Source(fact.clone()))?;
        let tx = self.conn.transaction()?;
        let id = upsert_source(&tx, fact.layer_origin(), &fact)?;
        let uid = tx.query_row("SELECT uid FROM sources WHERE id = ?", params![id], |row| row.get(0))?;
        refresh_effective(&tx)?;
        tx.commit()?;
        Ok(uid)
    }

    /// [`Self::put_source`] for a capture.
    pub fn put_capture(&mut self, mut fact: CaptureFact) -> Result<String> {
        if fact.id.trim().is_empty() {
            fact.id = mint_uid();
        }
        self.append_user_fact(&UserFact::Capture(fact.clone()))?;
        let tx = self.conn.transaction()?;
        let id = upsert_capture(&tx, &fact)?;
        let uid = tx.query_row("SELECT uid FROM captures WHERE id = ?", params![id], |row| row.get(0))?;
        refresh_effective(&tx)?;
        tx.commit()?;
        Ok(uid)
    }

    /// Link each of `hashes` to `source` as its source of `kind`, or clear
    /// their link of that kind when `source` is `None`. `kind` defaults to the
    /// source's own.
    pub fn set_sample_source(&mut self, hashes: &[&str], kind: Option<&str>, source: Option<&str>) -> Result<()> {
        for hash in hashes {
            self.append_user_fact(&UserFact::SetSource {
                hash: hash.trim().to_string(),
                source_kind: kind.map(str::to_string),
                source: source.map(str::to_string),
                track_title: None,
                track_pos: None,
            })?;
        }
        let tx = self.conn.transaction()?;
        for hash in hashes {
            link_source(&tx, hash, "user", kind, source, None, None)?;
        }
        refresh_effective(&tx)?;
        tx.commit()
    }

    /// Link each of `hashes` to `capture`, or clear the link when `None`.
    pub fn set_sample_capture(
        &mut self,
        hashes: &[&str],
        capture: Option<&str>,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
    ) -> Result<()> {
        for hash in hashes {
            self.append_user_fact(&UserFact::SetCapture {
                hash: hash.trim().to_string(),
                capture: capture.map(str::to_string),
                start_ms,
                end_ms,
            })?;
        }
        let tx = self.conn.transaction()?;
        for hash in hashes {
            link_capture(&tx, hash, "user", capture, start_ms, end_ms)?;
        }
        refresh_effective(&tx)?;
        tx.commit()
    }

    /// Fold the source `from` into `into`: its layers, refs, images, and every
    /// sample and capture linked to it. `from`'s wire id keeps resolving.
    pub fn merge_sources(&mut self, from: &str, into: &str) -> Result<()> {
        self.append_user_fact(&UserFact::MergeSource { from: from.to_string(), into: into.to_string() })?;
        let tx = self.conn.transaction()?;
        merge_source_uids(&tx, from, into)?;
        refresh_effective(&tx)?;
        tx.commit()
    }

    /// Record an older identity of the sample `hash` (`scheme` `ipfs`, …).
    pub fn add_sample_alias(&self, hash: &str, scheme: &str, value: &str) -> Result<()> {
        self.append_user_fact(&UserFact::Alias {
            hash: hash.trim().to_string(),
            scheme: scheme.to_string(),
            value: value.to_string(),
        })?;
        insert_alias(&self.conn, hash, scheme, value)
    }

    /// The sample carrying the alias `value` under `scheme`.
    pub fn sample_for_alias(&self, scheme: &str, value: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT s.hash FROM sample_aliases a JOIN samples s ON s.id = a.sample_id \
                 WHERE a.scheme = ? AND a.value = ?",
                params![scheme, value],
                |row| row.get(0),
            )
            .optional()
    }

    /// The source with wire id `uid` (or an alias of it), resolved.
    pub fn source(&self, uid: &str) -> Result<Option<SourceRow>> {
        let Some(id) = resolve_uid(&self.conn, SOURCE_ENTITY, uid)? else {
            return Ok(None);
        };
        self.conn
            .query_row(&format!("SELECT {SOURCE_ROW_COLUMNS} FROM sources WHERE id = ?"), params![id], source_row)
            .optional()
    }

    pub fn capture(&self, uid: &str) -> Result<Option<CaptureRow>> {
        let Some(id) = resolve_uid(&self.conn, CAPTURE_ENTITY, uid)? else {
            return Ok(None);
        };
        self.conn
            .query_row(&format!("{CAPTURE_ROW_SQL} WHERE c.id = ?"), params![id], capture_row)
            .optional()
    }

    /// The capture identified by `reference` within `medium`, by wire id.
    pub fn capture_for_ref(&self, medium: &str, reference: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT uid FROM captures WHERE medium = ? AND ref = ?",
                params![medium, reference],
                |row| row.get(0),
            )
            .optional()
    }

    /// The source of `kind` the sample `hash` is from, whether linked directly,
    /// through its capture, or inherited from the sample it was cut from.
    pub fn effective_source(&self, hash: &str, kind: &str) -> Result<Option<SourceRow>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {SOURCE_ROW_COLUMNS} FROM sources WHERE id = (\
                     SELECT e.source_id FROM sample_effective e JOIN samples s ON s.id = e.sample_id \
                     WHERE s.hash = ? AND e.kind = ?)"
                ),
                params![hash.trim(), kind],
                source_row,
            )
            .optional()
    }

    /// The capture the sample `hash` came through, by wire id.
    pub fn effective_capture(&self, hash: &str) -> Result<Option<String>> {
        self.conn
            .query_row(
                "SELECT c.uid FROM sample_effective e JOIN samples s ON s.id = e.sample_id \
                 JOIN captures c ON c.id = e.capture_id WHERE s.hash = ? AND e.kind = ''",
                params![hash.trim()],
                |row| row.get(0),
            )
            .optional()
    }

    /// Fails when `source`'s identifying refs name more than one source
    /// already in the library: a package may not weld two of them together.
    pub fn validate_source_merge(&self, source: &PackageSource) -> Result<()> {
        if sources_for_refs(&self.conn, &source.refs)?.len() > 1 {
            Err(rusqlite::Error::InvalidParameterName(format!(
                "source {} references multiple existing sources",
                source.id
            )))
        } else {
            Ok(())
        }
    }

    /// Merge a package manifest's source line under the package's `origin`.
    pub fn contribute_source(&mut self, origin: &str, source: &PackageSource) -> Result<i64> {
        self.validate_source_merge(source)?;
        let tx = self.conn.transaction()?;
        let id = upsert_source(&tx, origin, &package_source_fact(source))?;
        tx.commit()?;
        Ok(id)
    }

    /// Link the sample `hash` to the package source `wire_id`.
    pub fn associate_package_source(&self, hash: &str, origin: &str, wire_id: &str) -> Result<()> {
        if resolve_uid(&self.conn, SOURCE_ENTITY, wire_id)?.is_none() {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        link_source(&self.conn, hash, origin, None, Some(wire_id), None, None)
    }

    /// Rebuild `sample_effective` after a batch of package contributions.
    pub fn refresh_effective_sources(&self) -> Result<()> {
        refresh_effective(&self.conn)
    }
}

/// Selects a [`CaptureRow`]; add a `WHERE` on `c`.
const CAPTURE_ROW_SQL: &str = "SELECT c.uid, c.medium, c.ref, c.url, c.title, c.uploader, s.uid, c.thumb_hash \
     FROM captures c LEFT JOIN sources s ON s.id = c.source_id";

fn capture_row(row: &Row<'_>) -> Result<CaptureRow> {
    Ok(CaptureRow {
        uid: row.get(0)?,
        medium: row.get(1)?,
        reference: row.get(2)?,
        url: row.get(3)?,
        title: row.get(4)?,
        uploader: row.get(5)?,
        source: row.get(6)?,
        thumb_hash: row.get(7)?,
    })
}

const SOURCE_ROW_COLUMNS: &str =
    "uid, kind, creator, title, year, original_year, label, catno, country, format, image_hash";

fn source_row(row: &Row<'_>) -> Result<SourceRow> {
    Ok(SourceRow {
        uid: row.get(0)?,
        kind: row.get(1)?,
        creator: row.get(2)?,
        title: row.get(3)?,
        year: row.get(4)?,
        original_year: row.get(5)?,
        label: row.get(6)?,
        catno: row.get(7)?,
        country: row.get(8)?,
        format: row.get(9)?,
        image_hash: row.get(10)?,
    })
}

/// A package's `source` manifest line as a fact. A release title, when the
/// line has one, is the source's title and the line's own title is kept as
/// `part`.
fn package_source_fact(source: &PackageSource) -> SourceFact {
    let mut fields = Map::new();
    match (&source.release_title, &source.title) {
        (Some(release), part) => {
            fields.insert("title".into(), Value::String(release.clone()));
            if let Some(part) = part {
                fields.insert("part".into(), Value::String(part.clone()));
            }
        }
        (None, Some(title)) => {
            fields.insert("title".into(), Value::String(title.clone()));
        }
        (None, None) => {}
    }
    let creators: Vec<&str> = source
        .contributors
        .iter()
        .filter(|credit| matches!(credit.role.as_str(), "creator" | "artist" | "author" | "manufacturer"))
        .map(|credit| credit.name.as_str())
        .collect();
    if !creators.is_empty() {
        fields.insert("creator".into(), Value::String(creators.join(", ")));
    }
    SourceFact {
        id: source.id.clone(),
        layer: None,
        source_kind: Some(source.source_kind.clone().unwrap_or_else(|| "pack".to_string())),
        fields,
        refs: source.refs.clone(),
        assets: source
            .assets
            .iter()
            .map(|asset| SourceImage {
                role: match asset.kind.as_str() {
                    "cover" | "cover_art" => "front".to_string(),
                    other => other.to_string(),
                },
                hash: asset.hash.clone(),
                ext: std::path::Path::new(&asset.path)
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(str::to_ascii_lowercase),
                mime_type: asset.mime_type.clone(),
            })
            .collect(),
        credits: Some(
            source
                .contributors
                .iter()
                .map(|credit| SourceCredit { role: credit.role.clone(), name: credit.name.clone() })
                .collect(),
        ),
        tags: None,
    }
}

/// A wire id nothing else has: `user:` and 32 hex digits.
fn mint_uid() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mut hasher = Sha256::new();
    hasher.update(nanos.to_le_bytes());
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    // A fresh `RandomState` is seeded from the OS, which is what keeps two
    // machines minting in the same nanosecond apart.
    let seed = std::hash::BuildHasher::hash_one(&std::collections::hash_map::RandomState::new(), nanos);
    hasher.update(seed.to_le_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().take(16).map(|byte| format!("{byte:02x}")).collect();
    format!("user:{hex}")
}

/// Only these refs say "this is that very thing": two sources that share one
/// are one source. A license, a master release, or a repository revision is
/// shared by many.
fn ref_is_identifying(reference: &SourceRef) -> bool {
    matches!(reference.provider.as_str(), "discogs" | "musicbrainz") && reference.ref_kind == "release"
}

fn resolve_uid(conn: &Connection, entity: &str, uid: &str) -> Result<Option<i64>> {
    let uid = uid.trim();
    if uid.is_empty() {
        return Ok(None);
    }
    let table = if entity == SOURCE_ENTITY { "sources" } else { "captures" };
    if let Some(id) = conn
        .query_row(&format!("SELECT id FROM {table} WHERE uid = ?"), params![uid], |row| row.get(0))
        .optional()?
    {
        return Ok(Some(id));
    }
    conn.query_row(
        "SELECT target_id FROM provenance_uid_aliases WHERE entity = ? AND uid = ?",
        params![entity, uid],
        |row| row.get(0),
    )
    .optional()
}

fn add_uid_alias(conn: &Connection, entity: &str, uid: &str, target_id: i64) -> Result<()> {
    conn.execute(
        "INSERT INTO provenance_uid_aliases(uid, entity, target_id) VALUES (?, ?, ?) \
         ON CONFLICT(entity, uid) DO UPDATE SET target_id = excluded.target_id",
        params![uid, entity, target_id],
    )?;
    Ok(())
}

/// The distinct sources already holding one of `refs` as an identifying ref.
fn sources_for_refs(conn: &Connection, refs: &[SourceRef]) -> Result<Vec<i64>> {
    let mut found = Vec::new();
    for reference in refs.iter().filter(|reference| ref_is_identifying(reference)) {
        let id: Option<i64> = conn
            .query_row(
                "SELECT source_id FROM source_refs \
                 WHERE identifying = 1 AND provider = ? AND ref_kind = ? AND ref_value = ?",
                params![reference.provider, reference.ref_kind, reference.ref_value],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = id {
            if !found.contains(&id) {
                found.push(id);
            }
        }
    }
    Ok(found)
}

fn sql_value(field: &str, value: &Value) -> SqlValue {
    if INTEGER_FIELDS.contains(&field) {
        let number = match value {
            Value::Number(number) => number.as_i64(),
            Value::String(text) => text.trim().parse().ok(),
            _ => None,
        };
        return number.map(SqlValue::Integer).unwrap_or(SqlValue::Null);
    }
    match value {
        Value::String(text) if !text.trim().is_empty() => SqlValue::Text(text.trim().to_string()),
        Value::Number(number) => SqlValue::Text(number.to_string()),
        _ => SqlValue::Null,
    }
}

/// Apply what `origin` states about a source and re-resolve it. The source is
/// found by wire id, else by an identifying ref (the wire id then becomes an
/// alias), else created. Other sources sharing one of its identifying refs
/// are folded into it.
pub(super) fn upsert_source(conn: &Connection, origin: &str, fact: &SourceFact) -> Result<i64> {
    let uid = fact.id.trim();
    let by_ref = sources_for_refs(conn, &fact.refs)?;
    let id = match resolve_uid(conn, SOURCE_ENTITY, uid)? {
        Some(id) => id,
        None => match by_ref.first() {
            Some(&id) => {
                add_uid_alias(conn, SOURCE_ENTITY, uid, id)?;
                id
            }
            None => {
                let kind = fact.source_kind.as_deref().map(str::trim).filter(|kind| !kind.is_empty());
                conn.execute(
                    "INSERT INTO sources(uid, kind) VALUES (?, ?)",
                    params![uid, kind.unwrap_or("record")],
                )?;
                conn.last_insert_rowid()
            }
        },
    };
    for other in by_ref.into_iter().filter(|&other| other != id) {
        merge_sources(conn, other, id)?;
    }
    if let Some(kind) = fact.source_kind.as_deref().map(str::trim).filter(|kind| !kind.is_empty()) {
        // Only the user re-kinds a source someone else described first.
        if origin == "user" {
            set_source_kind(conn, id, kind)?;
        }
    }

    conn.execute(
        "INSERT OR IGNORE INTO source_layers(source_id, origin) VALUES (?, ?)",
        params![id, origin],
    )?;
    let mut extra: Map<String, Value> = conn
        .query_row(
            "SELECT extra FROM source_layers WHERE source_id = ? AND origin = ?",
            params![id, origin],
            |row| row.get::<_, Option<String>>(0),
        )?
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let mut extra_changed = false;
    for (field, value) in &fact.fields {
        if LAYER_FIELDS.contains(&field.as_str()) {
            conn.execute(
                &format!("UPDATE source_layers SET {field} = ? WHERE source_id = ? AND origin = ?"),
                params![sql_value(field, value), id, origin],
            )?;
        } else {
            if value.is_null() {
                extra.remove(field);
            } else {
                extra.insert(field.clone(), value.clone());
            }
            extra_changed = true;
        }
    }
    if extra_changed {
        let encoded = (!extra.is_empty()).then(|| Value::Object(extra).to_string());
        conn.execute(
            "UPDATE source_layers SET extra = ? WHERE source_id = ? AND origin = ?",
            params![encoded, id, origin],
        )?;
    }

    for reference in &fact.refs {
        conn.execute(
            "INSERT INTO source_refs(source_id, provider, ref_kind, ref_value, url, identifying) \
             VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT(source_id, provider, ref_kind, ref_value) \
             DO UPDATE SET url = COALESCE(excluded.url, url)",
            params![
                id,
                reference.provider,
                reference.ref_kind,
                reference.ref_value,
                reference.url,
                ref_is_identifying(reference) as i64
            ],
        )?;
    }

    // An origin's images of a role are a set it restates whole.
    let roles: HashSet<&str> = fact.assets.iter().map(|asset| asset.role.as_str()).collect();
    for role in roles {
        conn.execute(
            "DELETE FROM source_assets WHERE source_id = ? AND origin = ? AND role = ?",
            params![id, origin, role],
        )?;
    }
    for (position, asset) in fact.assets.iter().enumerate() {
        insert_asset(conn, asset)?;
        conn.execute(
            "INSERT OR IGNORE INTO source_assets(source_id, origin, role, hash, position) VALUES (?, ?, ?, ?, ?)",
            params![id, origin, asset.role, asset.hash, position as i64],
        )?;
    }

    if let Some(credits) = &fact.credits {
        conn.execute("DELETE FROM source_credits WHERE source_id = ? AND origin = ?", params![id, origin])?;
        for (position, credit) in credits.iter().enumerate() {
            conn.execute(
                "INSERT OR IGNORE INTO source_credits(source_id, origin, role, name, position) VALUES (?, ?, ?, ?, ?)",
                params![id, origin, credit.role, credit.name, position as i64],
            )?;
        }
    }
    if let Some(tags) = &fact.tags {
        conn.execute("DELETE FROM source_tags WHERE source_id = ? AND origin = ?", params![id, origin])?;
        for tag in tags {
            conn.execute(
                "INSERT OR IGNORE INTO source_tags(source_id, origin, facet, name) VALUES (?, ?, ?, ?)",
                params![id, origin, tag.facet, tag.name],
            )?;
        }
    }

    refresh_source(conn, id)?;
    Ok(id)
}

fn insert_asset(conn: &Connection, asset: &SourceImage) -> Result<()> {
    conn.execute(
        "INSERT INTO assets(hash, ext, mime_type) VALUES (?, ?, ?) \
         ON CONFLICT(hash) DO UPDATE SET ext = COALESCE(excluded.ext, ext), \
         mime_type = COALESCE(excluded.mime_type, mime_type)",
        params![asset.hash, asset.ext, asset.mime_type],
    )?;
    Ok(())
}

/// Re-kind a source. Its sample links are keyed by kind, so they move too.
fn set_source_kind(conn: &Connection, id: i64, kind: &str) -> Result<()> {
    conn.execute("UPDATE sources SET kind = ? WHERE id = ?", params![kind, id])?;
    conn.execute("UPDATE OR REPLACE sample_sources SET kind = ? WHERE source_id = ?", params![kind, id])?;
    Ok(())
}

/// Resolve the `sources` row from its layers: each field takes the best
/// origin that has a value, and the image is the best origin's front cover.
fn refresh_source(conn: &Connection, id: i64) -> Result<()> {
    let assignments: Vec<String> = LAYER_FIELDS
        .iter()
        .map(|field| {
            format!(
                "{field} = (SELECT {field} FROM source_layers WHERE source_id = ?1 AND {field} IS NOT NULL \
                 ORDER BY {ORIGIN_RANK_SQL}, origin LIMIT 1)"
            )
        })
        .collect();
    conn.execute(
        &format!(
            "UPDATE sources SET {}, image_hash = (SELECT hash FROM source_assets WHERE source_id = ?1 \
             ORDER BY role != 'front', {ORIGIN_RANK_SQL}, origin, position LIMIT 1) WHERE id = ?1",
            assignments.join(", ")
        ),
        params![id],
    )?;
    Ok(())
}

pub(super) fn merge_source_uids(conn: &Connection, from: &str, into: &str) -> Result<()> {
    let (Some(from), Some(into)) = (resolve_uid(conn, SOURCE_ENTITY, from)?, resolve_uid(conn, SOURCE_ENTITY, into)?)
    else {
        return Ok(());
    };
    merge_sources(conn, from, into)
}

/// Fold source `from` into `into`. Where both have a layer for an origin,
/// `into`'s values win and `from`'s fill its gaps.
fn merge_sources(conn: &Connection, from: i64, into: i64) -> Result<()> {
    if from == into {
        return Ok(());
    }
    let fill: Vec<String> = LAYER_FIELDS
        .iter()
        .chain(std::iter::once(&"extra"))
        .map(|field| {
            format!(
                "{field} = COALESCE({field}, (SELECT f.{field} FROM source_layers f \
                 WHERE f.source_id = ?1 AND f.origin = source_layers.origin))"
            )
        })
        .collect();
    conn.execute(
        &format!("UPDATE source_layers SET {} WHERE source_id = ?2", fill.join(", ")),
        params![from, into],
    )?;
    for table in ["source_layers", "source_credits", "source_tags", "source_refs", "source_assets"] {
        conn.execute(
            &format!("UPDATE OR IGNORE {table} SET source_id = ?2 WHERE source_id = ?1"),
            params![from, into],
        )?;
    }
    conn.execute("UPDATE OR REPLACE sample_sources SET source_id = ?2 WHERE source_id = ?1", params![from, into])?;
    conn.execute("UPDATE captures SET source_id = ?2 WHERE source_id = ?1", params![from, into])?;
    let from_uid: String = conn.query_row("SELECT uid FROM sources WHERE id = ?", params![from], |row| row.get(0))?;
    conn.execute(
        "UPDATE provenance_uid_aliases SET target_id = ?2 WHERE entity = 'source' AND target_id = ?1",
        params![from, into],
    )?;
    // What `into` already had stayed behind on `from` and goes with it.
    conn.execute("DELETE FROM sources WHERE id = ?", params![from])?;
    add_uid_alias(conn, SOURCE_ENTITY, &from_uid, into)?;
    refresh_source(conn, into)
}

/// Apply a capture fact. The capture is found by wire id, else by its ref
/// within the medium (the wire id then becomes an alias), else created.
pub(super) fn upsert_capture(conn: &Connection, fact: &CaptureFact) -> Result<i64> {
    let uid = fact.id.trim();
    let medium = fact.medium.as_deref().map(str::trim).filter(|medium| !medium.is_empty());
    let reference = fact.reference.as_deref().map(str::trim).filter(|reference| !reference.is_empty());
    let by_ref: Option<i64> = match (medium, reference) {
        (Some(medium), Some(reference)) => conn
            .query_row("SELECT id FROM captures WHERE medium = ? AND ref = ?", params![medium, reference], |row| {
                row.get(0)
            })
            .optional()?,
        _ => None,
    };
    let id = match (resolve_uid(conn, CAPTURE_ENTITY, uid)?, by_ref) {
        (Some(id), Some(other)) if other != id => {
            merge_captures(conn, other, id)?;
            id
        }
        (Some(id), _) => id,
        (None, Some(id)) => {
            add_uid_alias(conn, CAPTURE_ENTITY, uid, id)?;
            id
        }
        (None, None) => {
            conn.execute(
                "INSERT INTO captures(uid, medium) VALUES (?, ?)",
                params![uid, medium.unwrap_or("file")],
            )?;
            conn.last_insert_rowid()
        }
    };
    if let Some(thumb) = &fact.thumb {
        insert_asset(conn, thumb)?;
    }
    conn.execute(
        "UPDATE captures SET medium = COALESCE(?2, medium), ref = COALESCE(?3, ref), url = COALESCE(?4, url), \
         title = COALESCE(?5, title), uploader = COALESCE(?6, uploader), \
         captured_at = COALESCE(?7, captured_at), thumb_hash = COALESCE(?8, thumb_hash), \
         track_title = COALESCE(?9, track_title), track_pos = COALESCE(?10, track_pos) WHERE id = ?1",
        params![
            id,
            medium,
            reference,
            fact.url,
            fact.title,
            fact.uploader,
            fact.captured_at,
            fact.thumb.as_ref().map(|thumb| thumb.hash.as_str()),
            fact.track_title,
            fact.track_pos
        ],
    )?;
    if let Some(source) = &fact.source {
        let source_id = match source {
            Some(uid) => resolve_uid(conn, SOURCE_ENTITY, uid)?,
            None => None,
        };
        conn.execute("UPDATE captures SET source_id = ? WHERE id = ?", params![source_id, id])?;
    }
    Ok(id)
}

fn merge_captures(conn: &Connection, from: i64, into: i64) -> Result<()> {
    conn.execute("UPDATE OR REPLACE sample_captures SET capture_id = ?2 WHERE capture_id = ?1", params![from, into])?;
    conn.execute(
        "UPDATE captures SET source_id = COALESCE(source_id, (SELECT source_id FROM captures WHERE id = ?1)) \
         WHERE id = ?2",
        params![from, into],
    )?;
    let from_uid: String = conn.query_row("SELECT uid FROM captures WHERE id = ?", params![from], |row| row.get(0))?;
    conn.execute(
        "UPDATE provenance_uid_aliases SET target_id = ?2 WHERE entity = 'capture' AND target_id = ?1",
        params![from, into],
    )?;
    conn.execute("DELETE FROM captures WHERE id = ?", params![from])?;
    add_uid_alias(conn, CAPTURE_ENTITY, &from_uid, into)
}

fn sample_id(conn: &Connection, hash: &str) -> Result<Option<i64>> {
    conn.query_row("SELECT id FROM samples WHERE hash = ?", params![hash.trim()], |row| row.get(0)).optional()
}

/// Set or clear `origin`'s statement of the sample's source of a kind. A link
/// to a sample or source the index does not know is dropped: the fact stays
/// in the journal and applies once both exist.
pub(super) fn link_source(
    conn: &Connection,
    hash: &str,
    origin: &str,
    kind: Option<&str>,
    source: Option<&str>,
    track_title: Option<&str>,
    track_pos: Option<&str>,
) -> Result<()> {
    let Some(sample_id) = sample_id(conn, hash)? else {
        return Ok(());
    };
    let kind = kind.map(str::trim).filter(|kind| !kind.is_empty());
    let Some(source) = source else {
        match kind {
            Some(kind) => conn.execute(
                "DELETE FROM sample_sources WHERE sample_id = ? AND origin = ? AND kind = ?",
                params![sample_id, origin, kind],
            )?,
            None => {
                conn.execute("DELETE FROM sample_sources WHERE sample_id = ? AND origin = ?", params![sample_id, origin])?
            }
        };
        return Ok(());
    };
    let Some(source_id) = resolve_uid(conn, SOURCE_ENTITY, source)? else {
        return Ok(());
    };
    let own_kind: String = conn.query_row("SELECT kind FROM sources WHERE id = ?", params![source_id], |row| row.get(0))?;
    conn.execute(
        "INSERT INTO sample_sources(sample_id, origin, kind, source_id, track_title, track_pos) \
         VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT(sample_id, origin, kind) DO UPDATE SET source_id = excluded.source_id, \
         track_title = excluded.track_title, track_pos = excluded.track_pos",
        params![sample_id, origin, kind.unwrap_or(&own_kind), source_id, track_title, track_pos],
    )?;
    Ok(())
}

pub(super) fn link_capture(
    conn: &Connection,
    hash: &str,
    origin: &str,
    capture: Option<&str>,
    start_ms: Option<i64>,
    end_ms: Option<i64>,
) -> Result<()> {
    let Some(sample_id) = sample_id(conn, hash)? else {
        return Ok(());
    };
    let Some(capture) = capture else {
        conn.execute("DELETE FROM sample_captures WHERE sample_id = ? AND origin = ?", params![sample_id, origin])?;
        return Ok(());
    };
    let Some(capture_id) = resolve_uid(conn, CAPTURE_ENTITY, capture)? else {
        return Ok(());
    };
    conn.execute(
        "INSERT INTO sample_captures(sample_id, origin, capture_id, start_ms, end_ms) VALUES (?, ?, ?, ?, ?) \
         ON CONFLICT(sample_id, origin) DO UPDATE SET capture_id = excluded.capture_id, \
         start_ms = excluded.start_ms, end_ms = excluded.end_ms",
        params![sample_id, origin, capture_id, start_ms, end_ms],
    )?;
    Ok(())
}

pub(super) fn insert_alias(conn: &Connection, hash: &str, scheme: &str, value: &str) -> Result<()> {
    let Some(sample_id) = sample_id(conn, hash)? else {
        return Ok(());
    };
    conn.execute(
        "INSERT OR IGNORE INTO sample_aliases(sample_id, scheme, value) VALUES (?, ?, ?)",
        params![sample_id, scheme, value],
    )?;
    Ok(())
}

/// The derivation of a region: one per sample, so replaying the journal
/// restates it.
pub(super) fn insert_region(conn: &Connection, sample_id: i64, region: &RegionOrigin) -> Result<()> {
    conn.execute(
        "INSERT INTO sample_derivations(sample_id, method, parent_hash, parent_title, start_frame, end_frame, sample_rate) \
         VALUES (?, ?, ?, ?, ?, ?, ?) \
         ON CONFLICT(sample_id) DO UPDATE SET method = excluded.method, parent_hash = excluded.parent_hash, \
         parent_title = excluded.parent_title, start_frame = excluded.start_frame, \
         end_frame = excluded.end_frame, sample_rate = excluded.sample_rate",
        params![
            sample_id,
            REGION_METHOD,
            region.parent_hash,
            region.parent_title,
            region.start_frame as i64,
            region.end_frame as i64,
            region.sample_rate
        ],
    )?;
    Ok(())
}

/// Record that a sample was made by `method` from a parent nobody recorded.
/// A sample that already has a derivation (a region knows its parent) keeps it.
pub(super) fn insert_unparented_derivation(conn: &Connection, hash: &str, method: &str) -> Result<()> {
    let Some(sample_id) = sample_id(conn, hash)? else {
        return Ok(());
    };
    conn.execute(
        "INSERT OR IGNORE INTO sample_derivations(sample_id, method) VALUES (?, ?)",
        params![sample_id, method.trim()],
    )?;
    Ok(())
}

/// A [`RegionOrigin`] from `parent_hash, parent_title, start_frame, end_frame,
/// sample_rate` in a row's first five columns.
pub(super) fn region_from_row(row: &Row<'_>) -> Result<RegionOrigin> {
    Ok(RegionOrigin {
        parent_hash: row.get(0)?,
        parent_title: row.get(1)?,
        start_frame: row.get::<_, Option<i64>>(2)?.unwrap_or(0).max(0) as u64,
        end_frame: row.get::<_, Option<i64>>(3)?.unwrap_or(0).max(0) as u64,
        sample_rate: row.get::<_, Option<i64>>(4)?.unwrap_or(0).max(0) as u32,
    })
}

/// Take back everything `origin` said about sources (a package uninstall, or
/// the first half of its re-ingest). A source nobody describes or links to
/// any more goes with it.
pub(super) fn retract_origin(conn: &Connection, origin: &str) -> Result<()> {
    let touched: Vec<i64> = {
        let mut stmt = conn.prepare(
            "SELECT source_id FROM source_layers WHERE origin = ?1 \
             UNION SELECT source_id FROM sample_sources WHERE origin = ?1",
        )?;
        let ids = stmt.query_map(params![origin], |row| row.get(0))?.collect::<Result<_>>()?;
        ids
    };
    for table in ["sample_sources", "sample_captures", "source_layers", "source_credits", "source_tags", "source_assets"] {
        conn.execute(&format!("DELETE FROM {table} WHERE origin = ?"), params![origin])?;
    }
    for id in touched {
        let deleted = conn.execute(
            "DELETE FROM sources WHERE id = ?1 \
             AND NOT EXISTS (SELECT 1 FROM source_layers WHERE source_id = ?1) \
             AND NOT EXISTS (SELECT 1 FROM sample_sources WHERE source_id = ?1) \
             AND NOT EXISTS (SELECT 1 FROM captures WHERE source_id = ?1)",
            params![id],
        )?;
        if deleted == 0 {
            refresh_source(conn, id)?;
        } else {
            conn.execute(
                "DELETE FROM provenance_uid_aliases WHERE entity = 'source' AND target_id = ?",
                params![id],
            )?;
        }
    }
    Ok(())
}

/// Rebuild `sample_effective` (spec §3.2). For each source kind a sample's
/// source is its own link, else its capture's source, else what the sample it
/// was made from resolves to; its capture is its own, else its parent's.
pub(super) fn refresh_effective(conn: &Connection) -> Result<()> {
    // One savepoint for the whole rebuild: outside a transaction every row
    // would otherwise be its own fsynced commit (seconds for a few thousand
    // rows), and a failure would leave the table half rebuilt. A savepoint,
    // unlike BEGIN, also nests inside a caller's transaction.
    conn.execute_batch("SAVEPOINT refresh_effective")?;
    let rebuilt = rebuild_effective(conn);
    if rebuilt.is_err() {
        let _ = conn.execute_batch("ROLLBACK TO refresh_effective");
    }
    conn.execute_batch("RELEASE refresh_effective")?;
    rebuilt
}

fn rebuild_effective(conn: &Connection) -> Result<()> {
    type Kinds = HashMap<String, i64>;

    let mut parents: HashMap<i64, i64> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT d.sample_id, p.id FROM sample_derivations d JOIN samples p ON p.hash = d.parent_hash",
        )?;
        for row in stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))? {
            let (child, parent) = row?;
            parents.insert(child, parent);
        }
    }
    // Best origin first, so the first statement seen per key is the winner.
    let mut own_sources: HashMap<i64, Kinds> = HashMap::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT sample_id, kind, source_id FROM sample_sources ORDER BY {ORIGIN_RANK_SQL}, origin"
        ))?;
        for row in stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?)))? {
            let (sample, kind, source) = row?;
            own_sources.entry(sample).or_default().entry(kind).or_insert(source);
        }
    }
    let mut own_captures: HashMap<i64, i64> = HashMap::new();
    {
        let mut stmt = conn.prepare(&format!(
            "SELECT sample_id, capture_id FROM sample_captures ORDER BY {ORIGIN_RANK_SQL}, origin"
        ))?;
        for row in stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))? {
            let (sample, capture) = row?;
            own_captures.entry(sample).or_insert(capture);
        }
    }
    let mut capture_sources: HashMap<i64, (String, i64)> = HashMap::new();
    {
        let mut stmt =
            conn.prepare("SELECT c.id, s.kind, s.id FROM captures c JOIN sources s ON s.id = c.source_id")?;
        for row in stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?)))? {
            let (capture, kind, source) = row?;
            capture_sources.insert(capture, (kind, source));
        }
    }

    let mut resolved: HashMap<i64, (Kinds, Option<i64>)> = HashMap::new();
    let samples: HashSet<i64> =
        parents.keys().chain(own_sources.keys()).chain(own_captures.keys()).copied().collect();
    for &sample in &samples {
        // Walk up to the first ancestor already resolved (or the root), then
        // resolve back down. `seen` breaks a cycle of parents.
        let mut chain = vec![sample];
        let mut seen: HashSet<i64> = HashSet::from([sample]);
        while let Some(&parent) = parents.get(chain.last().expect("chain is never empty")) {
            if resolved.contains_key(&parent) || !seen.insert(parent) {
                break;
            }
            chain.push(parent);
        }
        for &node in chain.iter().rev() {
            if resolved.contains_key(&node) {
                continue;
            }
            let (mut kinds, mut capture) =
                parents.get(&node).and_then(|parent| resolved.get(parent)).cloned().unwrap_or_default();
            if let Some(&own) = own_captures.get(&node) {
                capture = Some(own);
                if let Some((kind, source)) = capture_sources.get(&own) {
                    kinds.insert(kind.clone(), *source);
                }
            }
            if let Some(own) = own_sources.get(&node) {
                kinds.extend(own.iter().map(|(kind, source)| (kind.clone(), *source)));
            }
            resolved.insert(node, (kinds, capture));
        }
    }

    conn.execute("DELETE FROM sample_effective", [])?;
    let mut insert = conn
        .prepare("INSERT INTO sample_effective(sample_id, kind, source_id, capture_id) VALUES (?, ?, ?, ?)")?;
    for (sample, (kinds, capture)) in &resolved {
        for (kind, source) in kinds {
            insert.execute(params![sample, kind, source, Option::<i64>::None])?;
        }
        if let Some(capture) = capture {
            insert.execute(params![sample, "", Option::<i64>::None, capture])?;
        }
    }
    Ok(())
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)",
        params![name],
        |row| row.get(0),
    )
}

/// Move the pre-provenance source tables out of the way as `legacy_<name>`
/// before the schema creates the tables that reuse their names. A database
/// is in the old shape when its `sources` table has no `uid` column.
pub(super) fn retire_legacy_tables(conn: &Connection) -> Result<()> {
    let old_shape: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('sources')) \
         AND NOT EXISTS(SELECT 1 FROM pragma_table_info('sources') WHERE name = 'uid')",
        [],
        |row| row.get(0),
    )?;
    if !old_shape {
        // A build from before this schema, run against a migrated database,
        // recreates the tables it expects (empty, under their old names).
        // Nothing here reads them; what such a build wrote is in the journal.
        if table_exists(conn, "legacy_sources")? {
            for table in STRAY_LEGACY_TABLES {
                conn.execute_batch(&format!("DROP TABLE IF EXISTS {table}"))?;
            }
        }
        return Ok(());
    }
    // An older build cannot read the database once its tables have moved, so
    // leave a copy it can: `samples.db.pre-provenance.bak`, written once.
    if let Some(path) = conn.path().filter(|path| !path.is_empty()) {
        let backup = format!("{path}.pre-provenance.bak");
        if !std::path::Path::new(&backup).exists() {
            conn.execute("VACUUM INTO ?", params![backup])?;
        }
    }
    let tx = conn.unchecked_transaction()?;
    for table in LEGACY_TABLES {
        if table_exists(&tx, table)? && !table_exists(&tx, &format!("legacy_{table}"))? {
            tx.execute_batch(&format!("ALTER TABLE {table} RENAME TO legacy_{table}"))?;
        }
    }
    // Index names are global; the new `source_refs` wants none of these, but
    // they would otherwise keep pointing at tables whose names moved on.
    tx.execute_batch(
        "DROP INDEX IF EXISTS idx_source_refs_source; \
         DROP INDEX IF EXISTS idx_sample_origins_sample; \
         DROP INDEX IF EXISTS idx_sample_origins_source;",
    )?;
    tx.commit()
}

/// Schema migration 2, once per database: carry regions over from the retired
/// `sample_origins` (the journal is only replayed from where it left off, so
/// nothing else would restate them). Packages ingest again onto the new source
/// tables by themselves: their state is read from a table that starts empty.
pub(super) fn migrate_from_legacy(conn: &Connection) -> Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS schema_migrations (version INTEGER PRIMARY KEY)")?;
    let migrated: bool =
        conn.query_row("SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = 2)", [], |row| row.get(0))?;
    if migrated {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    if table_exists(&tx, "legacy_sample_origins")? {
        let regions: Vec<(i64, String)> = {
            let mut stmt = tx.prepare(
                "SELECT sample_id, notes FROM legacy_sample_origins WHERE method = ? AND notes IS NOT NULL ORDER BY id",
            )?;
            let rows = stmt.query_map(params![REGION_METHOD], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_>>()?;
            rows
        };
        for (sample_id, notes) in regions {
            if let Ok(region) = serde_json::from_str::<RegionOrigin>(&notes) {
                insert_region(&tx, sample_id, &region)?;
            }
        }
        refresh_effective(&tx)?;
    }
    tx.execute("INSERT INTO schema_migrations(version) VALUES (2)", [])?;
    tx.commit()
}

pub mod legacy;
pub mod read;

#[cfg(test)]
mod tests;
