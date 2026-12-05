//! One-time conversion of the pre-provenance source rows (spec §7).
//!
//! The old library recorded where a sample came from in `sources` and
//! `sample_origins`, which [`super::retire_legacy_tables`] keeps as
//! `legacy_*`. This reads them and states the same things as journal facts,
//! so the result survives a rebuild of the index:
//!
//! | legacy source kind | becomes |
//! | --- | --- |
//! | `discogs_release` | a `record` source with its Discogs ref and cover |
//! | `youtube_video` | a `youtube` capture (and a record, when it has a Discogs ref) |
//! | `local_file` | a `file` capture |
//! | `unknown_media`, `package` | nothing |
//!
//! Every legacy sample also gets its old IPFS id as an alias, and one tagged
//! `Resampled` gets a `freeze` or `resample` derivation with no parent.
//! Titles go in the `legacy` layer, the lowest, so a later provider fetch
//! replaces their 32-byte truncation.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{params, Result};
use serde_json::{Map, Value};

use super::{table_exists, CaptureFact, SourceFact, SourceImage, LEGACY_TABLES};
use crate::sample_db::{SampleDb, UserFact, ASSETS_DIR};
use crate::sample_manifest::SourceRef;

/// The `schema_migrations` row that marks a library as converted.
const CONVERTED_VERSION: i64 = 3;
const LEGACY_LAYER: &str = "legacy";
const RESAMPLED_TAG: &str = "Resampled";
const FROZEN_TITLE_PREFIX: &str = "Frozen Pattern";

#[derive(Debug, Clone, Default)]
pub struct LegacyConversionOptions {
    /// Count what would be written and write nothing.
    pub dry_run: bool,
    /// A directory of `<video id>.jpg` thumbnails to give captures that have
    /// no image of their own.
    pub youtube_thumbs: Option<PathBuf>,
}

/// What a conversion wrote (or, for a dry run, would write).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyConversion {
    /// The library has no legacy tables to convert.
    pub nothing_to_convert: bool,
    /// The library was converted by an earlier run; nothing was written.
    pub already_converted: bool,
    pub records: usize,
    pub captures: usize,
    pub samples_linked_to_records: usize,
    pub samples_linked_to_captures: usize,
    pub aliases: usize,
    pub frozen: usize,
    pub resampled: usize,
    pub thumbnails: usize,
    /// Legacy sources that carried nothing worth keeping.
    pub sources_dropped: usize,
}

struct LegacySource {
    kind: String,
    title: Option<String>,
    refs: Vec<SourceRef>,
    cover: Option<SourceImage>,
}

/// A legacy title as it should read: the old contract stored titles as
/// `bytes32`, and many came back with the string's length as a leading byte.
fn clean_title(title: Option<String>) -> Option<String> {
    let title = title?;
    let cleaned = title.trim_start_matches(|c: char| c.is_control()).trim();
    (!cleaned.is_empty()).then(|| cleaned.to_string())
}

fn title_fields(title: &Option<String>) -> Map<String, Value> {
    let mut fields = Map::new();
    if let Some(title) = title {
        fields.insert("title".to_string(), Value::String(title.clone()));
    }
    fields
}

impl SampleDb {
    /// Convert the legacy source rows into journal facts and apply them.
    /// Runs once per library; a second call reports `already_converted`.
    pub fn convert_legacy_provenance(&mut self, options: &LegacyConversionOptions) -> Result<LegacyConversion> {
        let mut report = LegacyConversion::default();
        if !table_exists(&self.conn, "legacy_sources")? || !table_exists(&self.conn, "legacy_sample_origins")? {
            report.nothing_to_convert = true;
            return Ok(report);
        }
        let converted: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?)",
            params![CONVERTED_VERSION],
            |row| row.get(0),
        )?;
        if converted {
            report.already_converted = true;
            return Ok(report);
        }

        let sources = self.legacy_sources()?;
        // What each legacy source turned into, by its old row id.
        let mut record_uids: HashMap<i64, String> = HashMap::new();
        let mut capture_uids: HashMap<i64, String> = HashMap::new();
        let mut facts: Vec<UserFact> = Vec::new();

        let mut ids: Vec<&i64> = sources.keys().collect();
        ids.sort();
        for &id in ids {
            let source = &sources[&id];
            let discogs: Vec<SourceRef> =
                source.refs.iter().filter(|r| r.provider == "discogs" && r.ref_kind == "release").cloned().collect();
            let record_uid = discogs.first().map(|r| format!("legacy:discogs-release/{}", r.ref_value));
            match source.kind.as_str() {
                "discogs_release" => {
                    let uid = record_uid.unwrap_or_else(|| format!("legacy:source/{id}"));
                    facts.push(UserFact::Source(SourceFact {
                        id: uid.clone(),
                        layer: Some(LEGACY_LAYER.to_string()),
                        source_kind: Some("record".to_string()),
                        fields: title_fields(&source.title),
                        refs: discogs,
                        assets: source.cover.clone().into_iter().collect(),
                        ..Default::default()
                    }));
                    record_uids.insert(id, uid);
                    report.records += 1;
                }
                "youtube_video" | "local_file" => {
                    let youtube = source.kind == "youtube_video";
                    let reference = source
                        .refs
                        .iter()
                        .find(|r| r.provider == if youtube { "youtube" } else { "filesystem" })
                        .cloned();
                    // A video that was also identified as a release: the
                    // record is its own source and the capture points at it.
                    if let Some(record_uid) = record_uid.filter(|_| youtube) {
                        facts.push(UserFact::Source(SourceFact {
                            id: record_uid.clone(),
                            layer: Some(LEGACY_LAYER.to_string()),
                            source_kind: Some("record".to_string()),
                            refs: discogs,
                            ..Default::default()
                        }));
                        record_uids.insert(id, record_uid);
                        report.records += 1;
                    }
                    let uid = match (&reference, youtube) {
                        (Some(reference), true) => format!("legacy:youtube/{}", reference.ref_value),
                        _ => format!("legacy:source/{id}"),
                    };
                    let mut thumb = source.cover.clone();
                    if thumb.is_none() && youtube && !options.dry_run {
                        if let (Some(dir), Some(reference)) = (&options.youtube_thumbs, &reference) {
                            thumb = self.store_thumbnail(&dir.join(format!("{}.jpg", reference.ref_value)));
                            report.thumbnails += thumb.is_some() as usize;
                        }
                    }
                    facts.push(UserFact::Capture(CaptureFact {
                        id: uid.clone(),
                        medium: Some(if youtube { "youtube" } else { "file" }.to_string()),
                        reference: reference.as_ref().map(|r| r.ref_value.clone()),
                        url: reference.and_then(|r| r.url),
                        title: source.title.clone(),
                        thumb,
                        source: record_uids.get(&id).map(|uid| Some(uid.clone())),
                        ..Default::default()
                    }));
                    capture_uids.insert(id, uid);
                    report.captures += 1;
                }
                _ => report.sources_dropped += 1,
            }
        }

        // One legacy origin per sample: its source, and its old IPFS id in
        // the dedupe key.
        let origins: Vec<(String, Option<i64>, Option<String>)> = {
            let mut stmt = self.conn.prepare(
                "SELECT s.hash, o.source_id, o.dedupe_key FROM legacy_sample_origins o \
                 JOIN samples s ON s.id = o.sample_id \
                 WHERE o.method IN ('legacy_migration', 'local_sample_import') ORDER BY o.id",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<Result<_>>()?;
            rows
        };
        for (hash, source_id, dedupe_key) in &origins {
            if let Some(source_id) = source_id {
                // The capture carries the record for a video that has one.
                if let Some(capture) = capture_uids.get(source_id) {
                    facts.push(UserFact::SetCapture {
                        hash: hash.clone(),
                        capture: Some(capture.clone()),
                        start_ms: None,
                        end_ms: None,
                    });
                    report.samples_linked_to_captures += 1;
                } else if let Some(record) = record_uids.get(source_id) {
                    facts.push(UserFact::SetSource {
                        hash: hash.clone(),
                        source_kind: Some("record".to_string()),
                        source: Some(record.clone()),
                        track_title: None,
                        track_pos: None,
                    });
                    report.samples_linked_to_records += 1;
                }
            }
            if let Some(cid) = dedupe_key.as_deref().and_then(|key| key.strip_prefix("legacy_ipfs:")) {
                facts.push(UserFact::Alias { hash: hash.clone(), scheme: "ipfs".to_string(), value: cid.to_string() });
                report.aliases += 1;
            }
        }

        // The old DAW marked a freeze or resample with a tag and nothing else.
        let made: Vec<(String, Option<String>)> = {
            let mut stmt = self.conn.prepare(
                "SELECT s.hash, s.title FROM samples s \
                 WHERE EXISTS (SELECT 1 FROM sample_tags st JOIN tags t ON t.id = st.tag_id \
                               WHERE st.sample_id = s.id AND t.name = ? COLLATE NOCASE) \
                 AND EXISTS (SELECT 1 FROM legacy_sample_origins o \
                             WHERE o.sample_id = s.id AND o.method = 'legacy_migration') \
                 AND NOT EXISTS (SELECT 1 FROM sample_derivations d WHERE d.sample_id = s.id) \
                 ORDER BY s.hash",
            )?;
            let rows = stmt.query_map(params![RESAMPLED_TAG], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_>>()?;
            rows
        };
        for (hash, title) in made {
            let frozen = clean_title(title).is_some_and(|title| title.starts_with(FROZEN_TITLE_PREFIX));
            if frozen {
                report.frozen += 1;
            } else {
                report.resampled += 1;
            }
            facts.push(UserFact::Derivation {
                hash,
                method: if frozen { "freeze" } else { "resample" }.to_string(),
                parent: None,
                parent_title: None,
                role: None,
                recipe: None,
            });
        }

        if options.dry_run {
            return Ok(report);
        }

        self.append_user_facts(&facts)?;
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let applied: Result<()> = (|| {
            for fact in facts {
                self.apply_user_fact(fact)?;
            }
            super::refresh_effective(&self.conn)?;
            self.conn.execute("INSERT OR IGNORE INTO schema_migrations(version) VALUES (?)", params![CONVERTED_VERSION])?;
            Ok(())
        })();
        match applied {
            Ok(()) => self.conn.execute_batch("COMMIT")?,
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                return Err(error);
            }
        }
        Ok(report)
    }

    /// Drop the `legacy_*` tables. Only once the conversion has run.
    pub fn drop_legacy_provenance_tables(&self) -> Result<()> {
        let converted: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?)",
            params![CONVERTED_VERSION],
            |row| row.get(0),
        )?;
        if !converted {
            return Err(rusqlite::Error::InvalidParameterName(
                "the legacy provenance tables have not been converted".to_string(),
            ));
        }
        // Children before the table they reference.
        for table in LEGACY_TABLES.iter().rev() {
            self.conn.execute_batch(&format!("DROP TABLE IF EXISTS legacy_{table}"))?;
        }
        Ok(())
    }

    /// Every legacy source a sample points at, with its refs and cover.
    fn legacy_sources(&self) -> Result<HashMap<i64, LegacySource>> {
        let mut sources: HashMap<i64, LegacySource> = HashMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT s.id, s.kind, s.title FROM legacy_sources s \
                 WHERE EXISTS (SELECT 1 FROM legacy_sample_origins o WHERE o.source_id = s.id)",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?))
            })?;
            for row in rows {
                let (id, kind, title) = row?;
                sources.insert(id, LegacySource { kind, title: clean_title(title), refs: Vec::new(), cover: None });
            }
        }
        if table_exists(&self.conn, "legacy_source_refs")? {
            let mut stmt = self.conn.prepare(
                "SELECT source_id, provider, ref_kind, ref_value, url FROM legacy_source_refs ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    SourceRef { provider: row.get(1)?, ref_kind: row.get(2)?, ref_value: row.get(3)?, url: row.get(4)? },
                ))
            })?;
            for row in rows {
                let (id, reference) = row?;
                if let Some(source) = sources.get_mut(&id) {
                    source.refs.push(reference);
                }
            }
        }
        if table_exists(&self.conn, "legacy_source_assets")? {
            let mut stmt = self.conn.prepare(
                "SELECT source_id, hash, path, mime_type FROM legacy_source_assets WHERE kind = 'cover_art' ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                ))
            })?;
            for row in rows {
                let (id, hash, path, mime_type) = row?;
                if let Some(source) = sources.get_mut(&id).filter(|source| source.cover.is_none()) {
                    let ext = Path::new(&path).extension().and_then(|ext| ext.to_str()).map(str::to_ascii_lowercase);
                    source.cover = Some(SourceImage { role: "front".to_string(), hash, ext, mime_type });
                }
            }
        }
        Ok(sources)
    }

    /// Copy the image at `path` into `sample-assets/` under its content hash.
    /// A missing or unreadable file is simply no thumbnail.
    fn store_thumbnail(&self, path: &Path) -> Option<SourceImage> {
        let bytes = std::fs::read(path).ok()?;
        let hash = crate::sample_manifest::sha256_hex(&bytes);
        let assets_dir = self.store_path.as_ref()?.parent()?.join(ASSETS_DIR);
        let target = assets_dir.join(format!("{hash}.jpg"));
        if !target.is_file() {
            std::fs::create_dir_all(&assets_dir).ok()?;
            std::fs::write(&target, &bytes).ok()?;
        }
        Some(SourceImage {
            role: "front".to_string(),
            hash,
            ext: Some("jpg".to_string()),
            mime_type: Some("image/jpeg".to_string()),
        })
    }
}
