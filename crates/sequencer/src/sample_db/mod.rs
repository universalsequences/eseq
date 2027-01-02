use std::cell::RefCell;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use fs2::FileExt;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Result};
use serde::{Deserialize, Serialize};

pub mod analysis_doc;
pub mod attrs;
mod provenance;
pub mod stems;
pub mod store;

pub use provenance::legacy::{LegacyConversion, LegacyConversionOptions};
pub use provenance::read::{SampleSources, SourceListing, SourceSort};

pub use provenance::{CaptureFact, CaptureRow, SourceCredit, SourceFact, SourceImage, SourceRow, SourceTag};

pub const SCHEMA_SQL: &str = r#"
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS samples (
    id        INTEGER PRIMARY KEY,
    hash      TEXT NOT NULL UNIQUE,
    title     TEXT,
    favorited INTEGER NOT NULL DEFAULT 0,
    added_at  INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE INDEX IF NOT EXISTS idx_samples_name_sort
    ON samples(LOWER(COALESCE(NULLIF(title, ''), hash)), hash);
CREATE INDEX IF NOT EXISTS idx_samples_added_at
    ON samples(added_at, id);

CREATE TABLE IF NOT EXISTS tags (
    id   INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE
);

CREATE TABLE IF NOT EXISTS sample_tags (
    sample_id INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    tag_id    INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    PRIMARY KEY (sample_id, tag_id)
);

CREATE INDEX IF NOT EXISTS idx_sample_tags_tag ON sample_tags(tag_id);

CREATE TABLE IF NOT EXISTS sample_tag_origins (
    sample_id INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    tag_id    INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    origin    TEXT NOT NULL,
    PRIMARY KEY (sample_id, tag_id, origin)
);

CREATE TABLE IF NOT EXISTS sample_titles (
    sample_id INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    origin    TEXT NOT NULL,
    title     TEXT NOT NULL,
    PRIMARY KEY (sample_id, origin)
);

CREATE TABLE IF NOT EXISTS sample_provenance (
    sample_id INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    origin    TEXT NOT NULL,
    PRIMARY KEY (sample_id, origin)
);
CREATE INDEX IF NOT EXISTS idx_sample_provenance_origin ON sample_provenance(origin);

CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY
);

CREATE TABLE IF NOT EXISTS package_sample_ingest_state (
    origin          TEXT PRIMARY KEY,
    manifest_sha256 TEXT NOT NULL
);

-- Which manifest each package was last ingested from, for builds with the
-- provenance schema. `package_sample_ingest_state` above is still written so
-- a build from before it sees its packages as unchanged and leaves them be.
CREATE TABLE IF NOT EXISTS package_source_ingest_state (
    origin          TEXT PRIMARY KEY,
    manifest_sha256 TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS user_fact_replay_state (
    singleton   INTEGER PRIMARY KEY CHECK (singleton = 1),
    byte_offset INTEGER NOT NULL
);

-- Provenance (docs/sample-provenance-spec.md §4). `sources` is the resolved
-- row; `source_layers` holds what each origin said.
CREATE TABLE IF NOT EXISTS sources (
    id            INTEGER PRIMARY KEY,
    uid           TEXT NOT NULL UNIQUE,
    kind          TEXT NOT NULL,
    creator       TEXT,
    creator_sort  TEXT,
    title         TEXT,
    year          INTEGER,
    image_hash    TEXT,
    original_year INTEGER,
    label         TEXT,
    catno         TEXT,
    country       TEXT,
    format        TEXT
);
CREATE INDEX IF NOT EXISTS idx_sources_kind_year
    ON sources(kind, COALESCE(original_year, year));

CREATE TABLE IF NOT EXISTS source_layers (
    source_id     INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    origin        TEXT NOT NULL,
    creator       TEXT,
    creator_sort  TEXT,
    title         TEXT,
    year          INTEGER,
    original_year INTEGER,
    label         TEXT,
    catno         TEXT,
    country       TEXT,
    format        TEXT,
    extra         TEXT,
    PRIMARY KEY (source_id, origin)
);

CREATE TABLE IF NOT EXISTS source_credits (
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    origin    TEXT NOT NULL,
    role      TEXT NOT NULL,
    name      TEXT NOT NULL COLLATE NOCASE,
    position  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source_id, origin, role, name)
);

CREATE TABLE IF NOT EXISTS source_tags (
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    origin    TEXT NOT NULL,
    facet     TEXT NOT NULL,
    name      TEXT NOT NULL COLLATE NOCASE,
    PRIMARY KEY (source_id, origin, facet, name)
);

CREATE TABLE IF NOT EXISTS source_refs (
    source_id   INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    provider    TEXT NOT NULL,
    ref_kind    TEXT NOT NULL,
    ref_value   TEXT NOT NULL,
    url         TEXT,
    identifying INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (source_id, provider, ref_kind, ref_value)
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_source_refs_identity
    ON source_refs(provider, ref_kind, ref_value) WHERE identifying = 1;

-- An image in `sample-assets/<hash>.<ext>`, named by the hash of its bytes.
CREATE TABLE IF NOT EXISTS assets (
    hash      TEXT PRIMARY KEY,
    ext       TEXT,
    mime_type TEXT,
    width     INTEGER,
    height    INTEGER
);

CREATE TABLE IF NOT EXISTS source_assets (
    source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    origin    TEXT NOT NULL,
    role      TEXT NOT NULL,
    hash      TEXT NOT NULL REFERENCES assets(hash),
    position  INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (source_id, origin, role, hash)
);

CREATE TABLE IF NOT EXISTS captures (
    id          INTEGER PRIMARY KEY,
    uid         TEXT NOT NULL UNIQUE,
    medium      TEXT NOT NULL,
    ref         TEXT,
    url         TEXT,
    title       TEXT,
    uploader    TEXT,
    captured_at INTEGER,
    thumb_hash  TEXT REFERENCES assets(hash),
    source_id   INTEGER REFERENCES sources(id) ON DELETE SET NULL,
    track_title TEXT,
    track_pos   TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_captures_ref
    ON captures(medium, ref) WHERE ref IS NOT NULL;

-- A wire id that converged onto another source or capture (spec §3.3).
CREATE TABLE IF NOT EXISTS provenance_uid_aliases (
    uid       TEXT NOT NULL,
    entity    TEXT NOT NULL,
    target_id INTEGER NOT NULL,
    PRIMARY KEY (entity, uid)
);

CREATE TABLE IF NOT EXISTS sample_sources (
    sample_id   INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    origin      TEXT NOT NULL,
    kind        TEXT NOT NULL,
    source_id   INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    track_title TEXT,
    track_pos   TEXT,
    PRIMARY KEY (sample_id, origin, kind)
);
CREATE INDEX IF NOT EXISTS idx_sample_sources_source ON sample_sources(source_id);

CREATE TABLE IF NOT EXISTS sample_captures (
    sample_id  INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    origin     TEXT NOT NULL,
    capture_id INTEGER NOT NULL REFERENCES captures(id) ON DELETE CASCADE,
    start_ms   INTEGER,
    end_ms     INTEGER,
    PRIMARY KEY (sample_id, origin)
);
CREATE INDEX IF NOT EXISTS idx_sample_captures_capture ON sample_captures(capture_id);

CREATE TABLE IF NOT EXISTS sample_derivations (
    sample_id    INTEGER PRIMARY KEY REFERENCES samples(id) ON DELETE CASCADE,
    method       TEXT NOT NULL,
    parent_hash  TEXT,
    parent_title TEXT,
    start_frame  INTEGER,
    end_frame    INTEGER,
    sample_rate  INTEGER
);
CREATE INDEX IF NOT EXISTS idx_sample_derivations_parent ON sample_derivations(parent_hash);

-- Derived (spec §3.2): one row per source kind, and kind '' for the capture.
CREATE TABLE IF NOT EXISTS sample_effective (
    sample_id  INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    kind       TEXT NOT NULL,
    source_id  INTEGER,
    capture_id INTEGER,
    PRIMARY KEY (sample_id, kind)
);
CREATE INDEX IF NOT EXISTS idx_sample_effective_source ON sample_effective(source_id);

CREATE TABLE IF NOT EXISTS sample_aliases (
    sample_id INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    scheme    TEXT NOT NULL,
    value     TEXT NOT NULL,
    PRIMARY KEY (scheme, value)
);

CREATE TABLE IF NOT EXISTS packs (
    id   INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE
);

CREATE TABLE IF NOT EXISTS pack_members (
    pack_id  INTEGER NOT NULL REFERENCES packs(id) ON DELETE CASCADE,
    hash     TEXT NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY (pack_id, hash)
);

CREATE INDEX IF NOT EXISTS idx_pack_members_hash ON pack_members(hash);
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SampleRow {
    pub hash: String,
    pub title: Option<String>,
    pub favorited: bool,
    pub tags: Vec<String>,
    pub origins: Vec<String>,
    pub available: bool,
}

/// Lightweight sample row for the flat sample browser list (omits unused
/// per-row tags and avoids N+1 queries).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserSampleRow {
    pub hash: String,
    pub title: Option<String>,
    pub origins: Vec<String>,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagFacet {
    pub name: String,
    pub count: usize,
    pub selected: bool,
}

/// The order the browser lists samples in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SampleSort {
    #[default]
    NameAscending,
    NameDescending,
    /// Most recently added to the index first.
    Newest,
    Oldest,
}

impl SampleSort {
    /// The browser's name for the order; anything unknown is by name.
    pub fn parse(name: &str) -> Self {
        match name {
            "name-desc" => Self::NameDescending,
            "added-desc" => Self::Newest,
            "added" => Self::Oldest,
            _ => Self::NameAscending,
        }
    }

    pub fn by_name(self) -> bool {
        matches!(self, Self::NameAscending | Self::NameDescending)
    }

    // `id` breaks ties in `added_at`: a rebuilt index stamps every row with
    // the rebuild's second, and ids still follow the order rows went in.
    fn order_by(self) -> &'static str {
        match self {
            Self::NameAscending => " ORDER BY LOWER(COALESCE(NULLIF(s.title, ''), s.hash)), s.hash",
            Self::NameDescending => " ORDER BY LOWER(COALESCE(NULLIF(s.title, ''), s.hash)) DESC, s.hash DESC",
            Self::Newest => " ORDER BY s.added_at DESC, s.id DESC",
            Self::Oldest => " ORDER BY s.added_at, s.id",
        }
    }
}

#[derive(Debug)]
struct AvailableStoreCache {
    mtime: SystemTime,
    scanned_at: SystemTime,
    hashes: HashSet<String>,
}

#[derive(Debug)]
pub struct SampleDb {
    conn: Connection,
    journal_path: Option<PathBuf>,
    store_path: Option<PathBuf>,
    /// `sample-packs.json`: the packs' source of truth, beside the journal.
    /// A file of its own (not journal facts) so builds that predate packs
    /// still read the journal, and so tools can read a pack without SQLite.
    packs_path: Option<PathBuf>,
    /// Cached set of store entry hashes (`.wav` or `.flac`) present in `store_path`, invalidated
    /// whenever the store directory's mtime moves (or falls within a 1s
    /// racy-mtime window). Avoids thousands of per-file `stat()` calls per
    /// browser query on large sample libraries.
    available_cache: RefCell<Option<AvailableStoreCache>>,
}

/// A curated list of samples (a training set, a kit in progress), kept apart
/// from tags so it does not clutter them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pack {
    pub name: String,
    /// Sample hashes, in the order they were added.
    pub samples: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PacksFile {
    packs: Vec<Pack>,
}

/// The directory of source images beside `samples.db`, each named
/// `<sha256 of its bytes>.<ext>`.
pub const ASSETS_DIR: &str = "sample-assets";

/// The file name of the packs beside `samples.db`.
pub const PACKS_FILE: &str = "sample-packs.json";

/// Where a region sample was cut from: frames `[start_frame, end_frame)` of
/// the parent at `sample_rate`. The parent is named by content hash (or the
/// analysis path digest for a file outside the store) and by the title it
/// had when the region was saved, so the line still reads after the parent
/// is renamed away or deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegionOrigin {
    pub parent_hash: String,
    pub parent_title: Option<String>,
    pub start_frame: u64,
    pub end_frame: u64,
    pub sample_rate: u32,
}

/// A region sample's parent as the library knows it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionInfo {
    pub origin: RegionOrigin,
    /// The parent's current title, else the one saved with the region.
    pub parent_title: Option<String>,
    /// False when the parent is no longer a sample in the library.
    pub parent_in_library: bool,
}

/// The `sample_derivations.method` of a region, and the browser's origin
/// facet that filters to them.
pub const REGION_METHOD: &str = "region";
/// The `sample_derivations.method` of a clip sculpting slice (Paste-Mix,
/// Lift Selection, Extract to Next Slot).
pub const SLICE_METHOD: &str = "slice";
/// The `sample_derivations.method` of a resampled / baked clip or group.
pub const RESAMPLE_METHOD: &str = "resample";

/// Category counts for the Samples browser Type filter (`Sample`, `Slices`,
/// `Resamples`). Saved sampler regions are merged into `slices`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SampleCategoryCounts {
    pub library: usize,
    pub slices: usize,
    pub resamples: usize,
}

/// A filter `source/<wire id>` keeps the samples that resolve to that source.
pub const SOURCE_FILTER_PREFIX: &str = "source/";
/// A filter `capture/<wire id>` keeps the samples that came through it.
pub const CAPTURE_FILTER_PREFIX: &str = "capture/";
/// A filter `unsourced/<kind>` keeps the samples with no source of that kind.
pub const UNSOURCED_FILTER_PREFIX: &str = "unsourced/";
/// A filter `made/<method>` keeps the samples derived that way (`freeze`,
/// `resample`, `region`). Bare `region` is the older spelling of one.
pub const MADE_FILTER_PREFIX: &str = "made/";

/// An origin filter `pack/<name>` keeps a pack's members.
pub const PACK_FILTER_PREFIX: &str = "pack/";
/// A browser filter naming one sample by hash (`sample/<hash>`): the "from"
/// line of a region jumps to its parent with it.
pub const SAMPLE_FILTER_PREFIX: &str = "sample/";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum UserFact {
    Sample {
        hash: String,
        title: Option<String>,
        tags: Vec<String>,
        favorited: bool,
        // Optional so journals stay readable by builds that predate regions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        region: Option<RegionOrigin>,
    },
    AddTag {
        hash: String,
        tag: String,
    },
    RemoveTag {
        hash: String,
        tag: String,
    },
    SetFavorite {
        hash: String,
        favorited: bool,
    },
    SetTitle {
        hash: String,
        title: Option<String>,
    },
    /// A source's facts as the user states them (spec §5.1).
    Source(SourceFact),
    Capture(CaptureFact),
    /// Link `hash` to a source of `source_kind`; a null `source` clears it.
    SetSource {
        hash: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_kind: Option<String>,
        source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track_title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        track_pos: Option<String>,
    },
    /// Link `hash` to a capture; a null `capture` clears it.
    SetCapture {
        hash: String,
        capture: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end_ms: Option<i64>,
    },
    MergeSource {
        from: String,
        into: String,
    },
    Alias {
        hash: String,
        scheme: String,
        value: String,
    },
    /// The sample was made from another one: a stem names its parent,
    /// role and recipe (spores-spec §3.3); a freeze or resample from before
    /// parents were recorded names none. A region states its parent on the
    /// `sample` fact instead. Older builds ignore the optional fields.
    Derivation {
        hash: String,
        method: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recipe: Option<String>,
    },
    /// The user's value of an attribute; both null clears it (spec §5.1).
    SetAttr {
        hash: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        num: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
    },
    /// A correction to a song's analysis document (spores-spec §3.5).
    AnalysisPatch(analysis_doc::AnalysisPatch),
    /// The user's chosen stem set of a song; a null recipe takes the newest.
    StemSet {
        song: String,
        recipe: Option<String>,
    },
    /// The user took these samples out of the library (Delete song and
    /// stems); a package's contribution of one stays.
    Forget {
        hashes: Vec<String>,
    },
    /// Promote a derived sample (slice / resample) into the main library by
    /// clearing its derivation record.
    ClearDerivation {
        hash: String,
    },
    /// A fact written by a newer build; replay skips it.
    #[serde(other)]
    Unknown,
}

impl SampleDb {
    /// A query-only connection to an already initialized sample index. Readers
    /// must not replay the import journal or migrate the schema when opening.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        let conn = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        Ok(Self {
            conn,
            journal_path: None,
            store_path: Some(path.parent().unwrap_or_else(|| Path::new(".")).join("samples")),
            packs_path: None,
            available_cache: RefCell::new(None),
        })
    }

    pub fn open(path: &Path) -> Result<Self> {
        let existed = path.is_file();
        let conn = Connection::open(path)?;
        initialize_connection(&conn)?;
        migrate_legacy_rows(&conn)?;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let journal_path = parent.join("samples.jsonl");
        let store_path = parent.join("samples");
        let mut db = Self {
            conn,
            journal_path: Some(journal_path.clone()),
            store_path: Some(store_path.clone()),
            packs_path: Some(parent.join(PACKS_FILE)),
            available_cache: RefCell::new(None),
        };
        if existed {
            if !journal_path.is_file() {
                db.write_initial_user_snapshot()?;
            }
        } else {
            db.rebuild_store_rows(&store_path)?;
        }
        // Detected attributes are not journaled: project the analysis
        // documents again when the index has none (a rebuilt index).
        let unprojected: bool = db.conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sample_attrs WHERE origin LIKE 'detect:%')",
            [],
            |row| row.get(0),
        )?;
        db.replay_user_facts(&journal_path)?;
        db.migrate_clip_sculpt_derivations()?;
        db.load_packs()?;
        if unprojected {
            db.reproject_all_analysis()?;
        }
        Ok(db)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        initialize_connection(&conn)?;
        migrate_legacy_rows(&conn)?;
        Ok(Self {
            conn,
            journal_path: None,
            store_path: None,
            packs_path: None,
            available_cache: RefCell::new(None),
        })
    }

    pub fn initialize_schema(&self) -> Result<()> {
        initialize_connection(&self.conn)
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn list_origins(&self) -> Result<Vec<TagFacet>> {
        let mut stmt = self.conn.prepare(
            "SELECT origin, COUNT(*) FROM sample_provenance GROUP BY origin ORDER BY origin COLLATE NOCASE",
        )?;
        let mut origins = stmt
            .query_map([], |row| {
                Ok(TagFacet {
                    name: row.get(0)?,
                    count: row.get::<_, i64>(1)?.max(0) as usize,
                    selected: false,
                })
            })?
            .collect::<Result<Vec<_>>>()?;
        let regions: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sample_derivations WHERE method = ?",
            params![REGION_METHOD],
            |row| row.get(0),
        )?;
        if regions > 0 {
            origins.push(TagFacet { name: REGION_METHOD.to_string(), count: regions as usize, selected: false });
        }
        let mut made = self.conn.prepare(
            "SELECT method, COUNT(*) FROM sample_derivations WHERE method != ? GROUP BY method ORDER BY method",
        )?;
        for row in made.query_map(params![REGION_METHOD], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))? {
            let (method, count) = row?;
            origins.push(TagFacet {
                name: format!("{MADE_FILTER_PREFIX}{method}"),
                count: count.max(0) as usize,
                selected: false,
            });
        }
        Ok(origins)
    }

    pub fn list_tags(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT name FROM tags ORDER BY name COLLATE NOCASE")?;
        let rows = stmt.query_map([], |row| row.get(0))?.collect();
        rows
    }

    pub fn query(
        &self,
        include_tags: &[&str],
        exclude_tags: &[&str],
        text: Option<&str>,
        favorites_only: bool,
        origins: &[&str],
    ) -> Result<Vec<SampleRow>> {
        let mut sql = String::from(
            "SELECT s.id, s.hash, s.title, s.favorited \
             FROM samples s WHERE 1 = 1",
        );
        let mut values: Vec<String> = Vec::new();

        for tag in include_tags
            .iter()
            .map(|tag| tag.trim())
            .filter(|tag| !tag.is_empty())
        {
            sql.push_str(
                " AND EXISTS (\
                 SELECT 1 FROM sample_tags st \
                 JOIN tags t ON t.id = st.tag_id \
                 WHERE st.sample_id = s.id AND t.name = ? COLLATE NOCASE)",
            );
            values.push(tag.to_string());
        }

        for tag in exclude_tags
            .iter()
            .map(|tag| tag.trim())
            .filter(|tag| !tag.is_empty())
        {
            sql.push_str(
                " AND NOT EXISTS (\
                 SELECT 1 FROM sample_tags st \
                 JOIN tags t ON t.id = st.tag_id \
                 WHERE st.sample_id = s.id AND t.name = ? COLLATE NOCASE)",
            );
            values.push(tag.to_string());
        }

        if let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) {
            let pattern = sqlite_like_contains_pattern(text);
            sql.push_str(
                " AND (COALESCE(s.title, '') COLLATE NOCASE LIKE ? ESCAPE '\\' \
                 OR s.hash COLLATE NOCASE LIKE ? ESCAPE '\\')",
            );
            values.push(pattern.clone());
            values.push(pattern);
        }

        if favorites_only {
            sql.push_str(" AND s.favorited != 0");
        }
        append_origin_filter(&mut sql, &mut values, origins);

        sql.push_str(" ORDER BY LOWER(COALESCE(NULLIF(s.title, ''), s.hash)), s.hash");

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(values.iter()), |row| {
            Ok(QueriedSample {
                id: row.get(0)?,
                hash: row.get(1)?,
                title: row.get(2)?,
                favorited: row.get::<_, i64>(3)? != 0,
            })
        })?;

        let mut samples = Vec::new();
        for row in rows {
            let row = row?;
            let tags = self.tags_for_id(row.id)?;
            let available = self.sample_available(&row.hash);
            samples.push(SampleRow {
                hash: row.hash,
                title: row.title.and_then(clean_display_title),
                favorited: row.favorited,
                tags,
                origins: self.origins_for_id(row.id)?,
                available,
            });
        }
        Ok(samples)
    }

    pub fn query_samples_for_browser(
        &self,
        include_tags: &[&str],
        text: Option<&str>,
    ) -> Result<Vec<SampleRow>> {
        self.query_samples_for_browser_with_limit(include_tags, text, &[], None, SampleSort::default())
    }

    pub fn query_samples_for_browser_limited(
        &self,
        include_tags: &[&str],
        text: Option<&str>,
        max_samples: usize,
    ) -> Result<Vec<SampleRow>> {
        self.query_samples_for_browser_with_limit(include_tags, text, &[], Some(max_samples), SampleSort::default())
    }

    pub fn query_samples_for_browser_with_origins(
        &self,
        include_tags: &[&str],
        origins: &[&str],
        text: Option<&str>,
        max_samples: usize,
    ) -> Result<Vec<SampleRow>> {
        self.query_samples_for_browser_sorted(include_tags, origins, text, max_samples, SampleSort::default())
    }

    pub fn query_samples_for_browser_sorted(
        &self,
        include_tags: &[&str],
        origins: &[&str],
        text: Option<&str>,
        max_samples: usize,
        sort: SampleSort,
    ) -> Result<Vec<SampleRow>> {
        self.query_samples_for_browser_with_limit(include_tags, text, origins, Some(max_samples), sort)
    }

    /// Fast browser-list query: fetches origins in the same SQL pass, skips
    /// unused per-row tags, and checks store availability in batch.
    pub fn query_browser_rows_sorted(
        &self,
        include_tags: &[&str],
        origins: &[&str],
        text: Option<&str>,
        max_samples: usize,
        sort: SampleSort,
    ) -> Result<Vec<BrowserSampleRow>> {
        let mut sql = String::from(
            "SELECT s.hash, s.title, \
             (SELECT GROUP_CONCAT(sp.origin, char(31)) \
              FROM sample_provenance sp \
              WHERE sp.sample_id = s.id) \
             FROM samples s WHERE 1 = 1",
        );
        let mut values = Vec::new();
        append_browser_sample_filter(&mut sql, &mut values, include_tags, text);
        append_origin_filter(&mut sql, &mut values, origins);
        append_derivation_visibility(&mut sql, origins);
        sql.push_str(sort.order_by());
        sql.push_str(" LIMIT ");
        sql.push_str(&max_samples.to_string());

        let mut stmt = self.conn.prepare(&sql)?;
        let raw_rows: Vec<(String, Option<String>, Option<String>)> = stmt
            .query_map(params_from_iter(values.iter()), |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<_>>()?;

        let hashes: Vec<&str> = raw_rows.iter().map(|(hash, _, _)| hash.as_str()).collect();
        let available = self.check_samples_available(&hashes);

        let samples = raw_rows
            .into_iter()
            .zip(available)
            .map(|((hash, title, origins_raw), available)| {
                let mut origins: Vec<String> = origins_raw
                    .map(|raw| raw.split('\x1f').map(str::to_string).collect())
                    .unwrap_or_default();
                if origins.len() > 1 {
                    origins.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
                }
                BrowserSampleRow {
                    hash,
                    title: title.and_then(clean_display_title),
                    origins,
                    available,
                }
            })
            .collect();
        Ok(samples)
    }

    fn query_samples_for_browser_with_limit(
        &self,
        include_tags: &[&str],
        text: Option<&str>,
        origins: &[&str],
        max_samples: Option<usize>,
        sort: SampleSort,
    ) -> Result<Vec<SampleRow>> {
        let mut sql = String::from(
            "SELECT s.id, s.hash, s.title, s.favorited \
             FROM samples s WHERE 1 = 1",
        );
        let mut values = Vec::new();
        append_browser_sample_filter(&mut sql, &mut values, include_tags, text);
        append_origin_filter(&mut sql, &mut values, origins);
        sql.push_str(sort.order_by());
        if let Some(max_samples) = max_samples {
            sql.push_str(" LIMIT ");
            sql.push_str(&max_samples.to_string());
        }

        let mut stmt = self.conn.prepare(&sql)?;
        let rows: Vec<QueriedSample> = stmt
            .query_map(params_from_iter(values.iter()), |row| {
                Ok(QueriedSample {
                    id: row.get(0)?,
                    hash: row.get(1)?,
                    title: row.get(2)?,
                    favorited: row.get::<_, i64>(3)? != 0,
                })
            })?
            .collect::<Result<_>>()?;

        let hashes: Vec<&str> = rows.iter().map(|row| row.hash.as_str()).collect();
        let available = self.check_samples_available(&hashes);

        let mut samples = Vec::with_capacity(rows.len());
        for (row, available) in rows.into_iter().zip(available) {
            let tags = self.tags_for_id(row.id)?;
            samples.push(SampleRow {
                hash: row.hash,
                title: row.title.and_then(clean_display_title),
                favorited: row.favorited,
                tags,
                origins: self.origins_for_id(row.id)?,
                available,
            });
        }
        Ok(samples)
    }

    /// Tag counts for a specific set of tag names (case-insensitive), omitting
    /// tags with zero matching samples. Uses the `tags(name)` and
    /// `idx_sample_tags_tag` indexes directly instead of scanning every tag.
    pub fn tag_facets_for_names(&self, names: &[&str]) -> Result<Vec<TagFacet>> {
        let names: Vec<&str> = names
            .iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
            .collect();
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; names.len()].join(", ");
        let sql = format!(
            "SELECT t.name, COUNT(*) AS sample_count \
             FROM tags t \
             JOIN sample_tags st ON st.tag_id = t.id \
             JOIN samples s ON s.id = st.sample_id \
             WHERE t.name IN ({placeholders}){HIDDEN_DERIVATIONS_SQL} \
             GROUP BY t.id"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let facets = stmt
            .query_map(params_from_iter(names.iter()), |row| {
                Ok(TagFacet {
                    name: row.get(0)?,
                    count: row.get::<_, i64>(1)?.max(0) as usize,
                    selected: false,
                })
            })?
            .collect::<Result<Vec<_>>>()?;
        Ok(facets)
    }

    pub fn adjacent_tags(
        &self,
        include_tags: &[&str],
        text: Option<&str>,
        max_tags: usize,
    ) -> Result<Vec<TagFacet>> {
        self.adjacent_tags_with_origins(include_tags, &[], text, max_tags)
    }

    pub fn adjacent_tags_with_origins(
        &self,
        include_tags: &[&str],
        origins: &[&str],
        text: Option<&str>,
        max_tags: usize,
    ) -> Result<Vec<TagFacet>> {
        let selected = normalized_tag_set(include_tags);
        let has_filter = include_tags.iter().any(|tag| !tag.trim().is_empty())
            || origins.iter().any(|origin| !origin.trim().is_empty())
            || text.map(str::trim).is_some_and(|t| !t.is_empty());
        let mut values = Vec::new();
        let mut sql = if has_filter {
            let mut sql = String::from(
                "SELECT t.name, COUNT(*) AS sample_count \
                 FROM tags t \
                 JOIN sample_tags st ON st.tag_id = t.id \
                 JOIN samples s ON s.id = st.sample_id \
                 WHERE 1 = 1",
            );
            append_browser_sample_filter(&mut sql, &mut values, include_tags, text);
            append_origin_filter(&mut sql, &mut values, origins);
            append_derivation_visibility(&mut sql, origins);
            sql.push_str(
                " GROUP BY t.id \
                 ORDER BY sample_count DESC, LOWER(t.name), t.name",
            );
            sql
        } else {
            format!(
                "SELECT t.name, COUNT(*) AS sample_count \
                 FROM sample_tags st \
                 JOIN tags t ON t.id = st.tag_id \
                 JOIN samples s ON s.id = st.sample_id \
                 WHERE 1 = 1{HIDDEN_DERIVATIONS_SQL} \
                 GROUP BY st.tag_id \
                 ORDER BY sample_count DESC, LOWER(t.name), t.name"
            )
        };
        if !has_filter && max_tags > 0 {
            sql.push_str(" LIMIT ");
            sql.push_str(&max_tags.to_string());
        }

        let mut stmt = self.conn.prepare(&sql)?;
        let mut facets = Vec::new();
        let rows = stmt.query_map(params_from_iter(values.iter()), |row| {
            let name: String = row.get(0)?;
            let count: i64 = row.get(1)?;
            Ok(TagFacet {
                selected: selected.contains(&name.to_lowercase()),
                name,
                count: count.max(0) as usize,
            })
        })?;
        for row in rows {
            facets.push(row?);
        }

        for tag in include_tags
            .iter()
            .map(|tag| tag.trim())
            .filter(|tag| !tag.is_empty())
        {
            if !facets
                .iter()
                .any(|facet| facet.name.eq_ignore_ascii_case(tag))
            {
                facets.push(TagFacet {
                    name: tag.to_string(),
                    count: 0,
                    selected: true,
                });
            }
        }
        if max_tags > 0 && facets.len() > max_tags {
            let mut selected_facets = Vec::new();
            let mut other_facets = Vec::new();
            for facet in facets {
                if facet.selected {
                    selected_facets.push(facet);
                } else {
                    other_facets.push(facet);
                }
            }
            let remaining = max_tags.saturating_sub(selected_facets.len());
            selected_facets.extend(other_facets.into_iter().take(remaining));
            facets = selected_facets;
        }
        Ok(facets)
    }

    pub fn tags_for(&self, hash: &str) -> Result<Vec<String>> {
        let Some(sample_id) = self.sample_id(hash)? else {
            return Ok(Vec::new());
        };
        self.tags_for_id(sample_id)
    }

    pub fn title_for_hash(&self, hash: &str) -> Result<Option<String>> {
        let hash = hash.trim();
        if hash.is_empty() {
            return Ok(None);
        }

        let title: Option<String> = self
            .conn
            .query_row(
                "SELECT title FROM samples WHERE hash = ?",
                params![hash],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten();
        Ok(title.and_then(clean_display_title))
    }

    pub fn contains_sample(&self, hash: &str) -> Result<bool> {
        Ok(self.sample_id(hash.trim())?.is_some())
    }

    pub fn insert_sample_with_tags(
        &mut self,
        hash: &str,
        title: Option<&str>,
        tags: &[String],
    ) -> Result<bool> {
        self.insert_user_sample(hash, title, tags, None)
    }

    /// [`Self::insert_sample_with_tags`] for audio cut from another sample:
    /// also records where it came from (`sample_derivations`, method `region`).
    pub fn insert_region_sample(
        &mut self,
        hash: &str,
        title: Option<&str>,
        tags: &[String],
        region: &RegionOrigin,
    ) -> Result<bool> {
        self.insert_user_sample(hash, title, tags, Some(region))
    }

    /// Store a generated sample (clip sculpting slice, clip/group resample,
    /// etc.) with a first-class `sample_derivations` record so it stays out of
    /// the main Library list and appears under its dedicated category instead.
    /// If identical audio is already in the library, its existing row is kept
    /// untouched and `Ok(false)` is returned.
    pub fn insert_derived_sample(
        &mut self,
        hash: &str,
        title: Option<&str>,
        tags: &[String],
        method: &str,
        parent_hash: Option<&str>,
        parent_title: Option<&str>,
    ) -> Result<bool> {
        let hash = hash.trim();
        let method = method.trim();
        if hash.is_empty() || method.is_empty() {
            return Ok(false);
        }
        let inserted = self.insert_sample_with_tags(hash, title, tags)?;
        if !inserted {
            return Ok(false);
        }
        let parent = parent_hash.map(str::trim).filter(|p| !p.is_empty()).map(str::to_string);
        let resolved_parent_title = match parent.as_deref() {
            Some(p) => self
                .title_for_hash(p)?
                .or_else(|| parent_title.and_then(clean_display_title_str)),
            None => parent_title.and_then(clean_display_title_str),
        };
        let fact = UserFact::Derivation {
            hash: hash.to_string(),
            method: method.to_string(),
            parent,
            parent_title: resolved_parent_title,
            role: None,
            recipe: None,
        };
        self.append_user_fact(&fact)?;
        self.apply_user_fact(fact)?;
        provenance::refresh_effective(&self.conn)?;
        Ok(true)
    }

    /// Promote a derived sample (e.g. a clip slice or resample) into the main
    /// Library by clearing its `sample_derivations` row. Journaled.
    pub fn promote_to_library(&mut self, hash: &str) -> Result<bool> {
        let hash = hash.trim();
        if hash.is_empty() {
            return Ok(false);
        }
        let Some(sample_id) = self.sample_id(hash)? else {
            return Ok(false);
        };
        let has_derivation: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sample_derivations WHERE sample_id = ?)",
            params![sample_id],
            |row| row.get(0),
        )?;
        if !has_derivation {
            return Ok(false);
        }
        let fact = UserFact::ClearDerivation { hash: hash.to_string() };
        self.append_user_fact(&fact)?;
        self.apply_user_fact(fact)?;
        provenance::refresh_effective(&self.conn)?;
        Ok(true)
    }

    /// Counts for the Samples browser types (`Sample`, `Slices`, `Resamples`).
    /// Both clip slices (`slice`) and saved sampler regions (`region`) count as
    /// `slices`.
    pub fn category_counts(&self) -> Result<SampleCategoryCounts> {
        let library: i64 = self.conn.query_row(
            &format!("SELECT COUNT(*) FROM samples s WHERE 1 = 1{HIDDEN_DERIVATIONS_SQL}"),
            [],
            |row| row.get(0),
        )?;
        let slices: i64 = self.conn.query_row(
            "SELECT COUNT(DISTINCT sample_id) FROM sample_derivations WHERE method IN (?, ?)",
            params![SLICE_METHOD, REGION_METHOD],
            |row| row.get(0),
        )?;
        let resamples: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sample_derivations WHERE method = ?",
            params![RESAMPLE_METHOD],
            |row| row.get(0),
        )?;
        Ok(SampleCategoryCounts {
            library: library.max(0) as usize,
            slices: slices.max(0) as usize,
            resamples: resamples.max(0) as usize,
        })
    }

    /// One-time migration (version 5) that converts legacy clip-sculpting
    /// slices and clip/group resamples (which were previously saved with
    /// synthetic `"Slice"` / `"Resampled"` tags and no `sample_derivations`
    /// row) into first-class `slice` / `resample` derivations.
    fn migrate_clip_sculpt_derivations(&mut self) -> Result<()> {
        let migrated: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = 5)",
            [],
            |row| row.get(0),
        )?;
        if migrated {
            return Ok(());
        }
        let legacy_rows: Vec<(String, String, &'static str)> = {
            let mut stmt = self.conn.prepare(
                "SELECT s.hash, t.name, LOWER(COALESCE(s.title, '')) \
                 FROM samples s \
                 JOIN sample_tags st ON st.sample_id = s.id \
                 JOIN tags t ON t.id = st.tag_id \
                 WHERE NOT EXISTS (SELECT 1 FROM sample_derivations d WHERE d.sample_id = s.id) \
                   AND EXISTS (SELECT 1 FROM sample_provenance sp WHERE sp.sample_id = s.id AND sp.origin = 'user') \
                   AND NOT EXISTS (SELECT 1 FROM sample_provenance sp2 WHERE sp2.sample_id = s.id AND sp2.origin != 'user') \
                   AND (SELECT COUNT(*) FROM sample_tags st2 WHERE st2.sample_id = s.id) = 1 \
                   AND LOWER(t.name) IN ('slice', 'resampled')",
            )?;
            let mapped = stmt.query_map([], |row| {
                let hash: String = row.get(0)?;
                let tag: String = row.get(1)?;
                let title_lower: String = row.get(2)?;
                Ok((hash, tag, title_lower))
            })?;
            let mut out = Vec::new();
            for row in mapped {
                let (hash, tag, title_lower) = row?;
                if tag.eq_ignore_ascii_case("slice") && title_lower.ends_with(" slice") {
                    out.push((hash, tag, SLICE_METHOD));
                } else if tag.eq_ignore_ascii_case("resampled")
                    && (title_lower.ends_with(" (fx)")
                        || title_lower.ends_with(" (dry)")
                        || title_lower.ends_with(" resample")
                        || title_lower.ends_with(" (resampled)"))
                {
                    out.push((hash, tag, RESAMPLE_METHOD));
                }
            }
            out
        };
        for (hash, tag, method) in &legacy_rows {
            let deriv = UserFact::Derivation {
                hash: hash.clone(),
                method: (*method).to_string(),
                parent: None,
                parent_title: None,
                role: None,
                recipe: None,
            };
            self.append_user_fact(&deriv)?;
            self.apply_user_fact(deriv)?;
            let rm_tag = UserFact::RemoveTag { hash: hash.clone(), tag: tag.clone() };
            self.append_user_fact(&rm_tag)?;
            self.apply_user_fact(rm_tag)?;
        }
        if !legacy_rows.is_empty() {
            provenance::refresh_effective(&self.conn)?;
        }
        self.conn.execute("INSERT OR IGNORE INTO schema_migrations(version) VALUES (5)", [])?;
        Ok(())
    }

    fn insert_user_sample(
        &mut self,
        hash: &str,
        title: Option<&str>,
        tags: &[String],
        region: Option<&RegionOrigin>,
    ) -> Result<bool> {
        let hash = hash.trim();
        if hash.is_empty() {
            return Ok(false);
        }
        if self.contains_sample(hash)? {
            return Ok(false);
        }
        let title = title.map(clean_display_title_str).unwrap_or(None);
        let tags = normalize_fact_tags(tags);
        self.append_user_fact(&UserFact::Sample {
            hash: hash.to_string(),
            title: title.clone(),
            tags: tags.clone(),
            favorited: false,
            region: region.cloned(),
        })?;
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO samples(hash, title) VALUES (?, ?)",
            params![hash, title],
        )?;
        let sample_id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO sample_provenance(sample_id, origin) VALUES (?, 'user')",
            params![sample_id],
        )?;
        if let Some(title) = &title {
            tx.execute(
                "INSERT INTO sample_titles(sample_id, origin, title) VALUES (?, 'user', ?)",
                params![sample_id, title],
            )?;
        }
        for tag in &tags {
            insert_tag_contribution(&tx, sample_id, tag, "user")?;
        }
        if let Some(region) = region {
            provenance::insert_region(&tx, sample_id, region)?;
        }
        tx.commit()?;
        if region.is_some() {
            provenance::refresh_effective(&self.conn)?;
        }
        Ok(true)
    }

    /// Every pack, by name, with its samples in the order they were added.
    pub fn packs(&self) -> Result<Vec<Pack>> {
        let mut stmt = self.conn.prepare(
            "SELECT p.id, p.name FROM packs p ORDER BY p.name COLLATE NOCASE",
        )?;
        let heads = stmt
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
            .collect::<Result<Vec<_>>>()?;
        let mut members = self.conn.prepare(
            "SELECT hash FROM pack_members WHERE pack_id = ? ORDER BY position, hash",
        )?;
        heads
            .into_iter()
            .map(|(id, name)| {
                let samples = members.query_map(params![id], |row| row.get(0))?.collect::<Result<_>>()?;
                Ok(Pack { name, samples })
            })
            .collect()
    }

    /// Every pack, by name, with its member samples as browser rows (in no
    /// particular order) — one query for all packs, where filtering the
    /// browser by each pack in turn scans the whole library once per pack.
    /// A pack whose members are all gone from the library still appears,
    /// with no rows.
    pub fn pack_browser_rows(&self) -> Result<Vec<(String, Vec<BrowserSampleRow>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT p.name, s.hash, s.title, \
             (SELECT GROUP_CONCAT(sp.origin, char(31)) \
              FROM sample_provenance sp \
              WHERE sp.sample_id = s.id) \
             FROM packs p \
             LEFT JOIN pack_members pm ON pm.pack_id = p.id \
             LEFT JOIN samples s ON s.hash = pm.hash \
             ORDER BY p.name COLLATE NOCASE, p.id",
        )?;
        let raw: Vec<(String, Option<String>, Option<String>, Option<String>)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
            .collect::<Result<_>>()?;
        let hashes: Vec<&str> = raw.iter().filter_map(|(_, hash, _, _)| hash.as_deref()).collect();
        let mut available = self.check_samples_available(&hashes).into_iter();

        let mut packs: Vec<(String, Vec<BrowserSampleRow>)> = Vec::new();
        for (name, hash, title, origins_raw) in raw {
            if packs.last().is_none_or(|(last, _)| *last != name) {
                packs.push((name, Vec::new()));
            }
            let Some(hash) = hash else { continue };
            let mut origins: Vec<String> = origins_raw
                .map(|raw| raw.split('\x1f').map(str::to_string).collect())
                .unwrap_or_default();
            if origins.len() > 1 {
                origins.sort_by(|a, b| a.to_lowercase().cmp(&b.to_lowercase()));
            }
            let row = BrowserSampleRow {
                hash,
                title: title.and_then(clean_display_title),
                origins,
                available: available.next().unwrap_or(false),
            };
            packs.last_mut().expect("pack pushed above").1.push(row);
        }
        Ok(packs)
    }

    /// The packs holding the sample `hash`.
    pub fn packs_for(&self, hash: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT p.name FROM packs p JOIN pack_members m ON m.pack_id = p.id \
             WHERE m.hash = ? ORDER BY p.name COLLATE NOCASE",
        )?;
        let names = stmt.query_map(params![hash.trim()], |row| row.get(0))?.collect();
        names
    }

    /// Add `hash` to the pack `name`, creating the pack when it is new.
    pub fn add_to_pack(&self, name: &str, hash: &str) -> Result<()> {
        let (name, hash) = (name.trim(), hash.trim());
        if name.is_empty() || hash.is_empty() {
            return Ok(());
        }
        self.conn.execute("INSERT OR IGNORE INTO packs(name) VALUES (?)", params![name])?;
        let pack_id: i64 = self.conn.query_row(
            "SELECT id FROM packs WHERE name = ?",
            params![name],
            |row| row.get(0),
        )?;
        self.conn.execute(
            "INSERT OR IGNORE INTO pack_members(pack_id, hash, position) \
             VALUES (?, ?, (SELECT COALESCE(MAX(position) + 1, 0) FROM pack_members WHERE pack_id = ?))",
            params![pack_id, hash, pack_id],
        )?;
        self.save_packs()
    }

    pub fn remove_from_pack(&self, name: &str, hash: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM pack_members WHERE hash = ? \
             AND pack_id IN (SELECT id FROM packs WHERE name = ?)",
            params![hash.trim(), name.trim()],
        )?;
        self.save_packs()
    }

    pub fn delete_pack(&self, name: &str) -> Result<()> {
        self.conn.execute("DELETE FROM packs WHERE name = ?", params![name.trim()])?;
        self.save_packs()
    }

    /// Replace the pack tables with `sample-packs.json` (none when absent).
    fn load_packs(&mut self) -> Result<()> {
        let Some(path) = &self.packs_path else {
            return Ok(());
        };
        let file: PacksFile = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(sql_json_error)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => PacksFile::default(),
            Err(error) => return Err(sql_io_error(error)),
        };
        if self.packs()? == file.packs {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM packs", [])?;
        for pack in &file.packs {
            tx.execute("INSERT OR IGNORE INTO packs(name) VALUES (?)", params![pack.name])?;
            let id: i64 =
                tx.query_row("SELECT id FROM packs WHERE name = ?", params![pack.name], |row| row.get(0))?;
            for (position, hash) in pack.samples.iter().enumerate() {
                tx.execute(
                    "INSERT OR IGNORE INTO pack_members(pack_id, hash, position) VALUES (?, ?, ?)",
                    params![id, hash, position as i64],
                )?;
            }
        }
        tx.commit()
    }

    fn save_packs(&self) -> Result<()> {
        let Some(path) = &self.packs_path else {
            return Ok(());
        };
        let file = PacksFile { packs: self.packs()? };
        let mut encoded = serde_json::to_vec_pretty(&file).map_err(sql_json_error)?;
        encoded.push(b'\n');
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, encoded).map_err(sql_io_error)?;
        fs::rename(&tmp, path).map_err(sql_io_error)
    }

    /// Where the sample `hash` was cut from, when it is a region.
    pub fn region_for(&self, hash: &str) -> Result<Option<RegionInfo>> {
        let origin = self
            .conn
            .query_row(
                "SELECT d.parent_hash, d.parent_title, d.start_frame, d.end_frame, d.sample_rate \
                 FROM sample_derivations d JOIN samples s ON s.id = d.sample_id \
                 WHERE s.hash = ? AND d.method = ? AND d.parent_hash IS NOT NULL",
                params![hash.trim(), REGION_METHOD],
                provenance::region_from_row,
            )
            .optional()?;
        let Some(origin) = origin else {
            return Ok(None);
        };
        let parent: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT title FROM samples WHERE hash = ?",
                params![origin.parent_hash],
                |row| row.get(0),
            )
            .optional()?;
        let parent_in_library = parent.is_some();
        let parent_title = parent
            .flatten()
            .and_then(clean_display_title)
            .or_else(|| origin.parent_title.clone());
        Ok(Some(RegionInfo { origin, parent_title, parent_in_library }))
    }

    /// Regions cut from the sample `parent_hash`, in start order, as
    /// `(region hash, origin)`.
    pub fn regions_of(&self, parent_hash: &str) -> Result<Vec<(String, RegionOrigin)>> {
        let mut stmt = self.conn.prepare(
            "SELECT d.parent_hash, d.parent_title, d.start_frame, d.end_frame, d.sample_rate, s.hash \
             FROM sample_derivations d JOIN samples s ON s.id = d.sample_id \
             WHERE d.method = ? AND d.parent_hash = ? COLLATE NOCASE \
             ORDER BY d.start_frame, s.hash",
        )?;
        let regions = stmt
            .query_map(params![REGION_METHOD, parent_hash.trim()], |row| {
                Ok((row.get::<_, String>(5)?, provenance::region_from_row(row)?))
            })?
            .collect();
        regions
    }

    pub fn add_tag(&self, hash: &str, tag: &str) -> Result<()> {
        let Some(sample_id) = self.sample_id(hash)? else {
            return Ok(());
        };
        let tag = tag.trim();
        if tag.is_empty() {
            return Ok(());
        }
        self.append_user_fact(&UserFact::AddTag {
            hash: hash.to_string(),
            tag: tag.to_string(),
        })?;
        insert_tag_contribution(&self.conn, sample_id, tag, "user")?;
        Ok(())
    }

    pub fn remove_tag(&self, hash: &str, tag: &str) -> Result<()> {
        let Some(sample_id) = self.sample_id(hash)? else {
            return Ok(());
        };
        let tag = tag.trim();
        if tag.is_empty() {
            return Ok(());
        }
        self.append_user_fact(&UserFact::RemoveTag {
            hash: hash.to_string(),
            tag: tag.to_string(),
        })?;
        self.conn.execute(
            "DELETE FROM sample_tag_origins WHERE sample_id = ? AND origin = 'user' \
             AND tag_id IN (SELECT id FROM tags WHERE name = ? COLLATE NOCASE)",
            params![sample_id, tag],
        )?;
        self.conn.execute(
            "DELETE FROM sample_tags WHERE sample_id = ? \
             AND tag_id IN (SELECT id FROM tags WHERE name = ? COLLATE NOCASE) \
             AND NOT EXISTS (SELECT 1 FROM sample_tag_origins sto \
                             WHERE sto.sample_id = sample_tags.sample_id \
                             AND sto.tag_id = sample_tags.tag_id)",
            params![sample_id, tag],
        )?;
        Ok(())
    }

    pub fn set_favorite(&self, hash: &str, favorited: bool) -> Result<()> {
        if self.sample_id(hash)?.is_none() {
            return Ok(());
        }
        self.append_user_fact(&UserFact::SetFavorite {
            hash: hash.to_string(),
            favorited,
        })?;
        self.conn.execute(
            "UPDATE samples SET favorited = ? WHERE hash = ?",
            params![if favorited { 1 } else { 0 }, hash],
        )?;
        Ok(())
    }

    pub fn set_title(&self, hash: &str, title: Option<&str>) -> Result<()> {
        let Some(sample_id) = self.sample_id(hash)? else {
            return Ok(());
        };
        let title = title.and_then(clean_display_title_str);
        self.append_user_fact(&UserFact::SetTitle {
            hash: hash.to_string(),
            title: title.clone(),
        })?;
        self.conn.execute(
            "DELETE FROM sample_titles WHERE sample_id = ? AND origin = 'user'",
            params![sample_id],
        )?;
        if let Some(title) = title {
            self.conn.execute(
                "INSERT INTO sample_titles(sample_id, origin, title) VALUES (?, 'user', ?)",
                params![sample_id, title],
            )?;
        }
        refresh_sample_title(&self.conn, sample_id)?;
        Ok(())
    }

    pub fn contribute_sample(
        &mut self,
        hash: &str,
        title: Option<&str>,
        tags: &[String],
        origin: &str,
    ) -> Result<()> {
        let hash = hash.trim();
        let origin = origin.trim();
        if hash.is_empty() || origin.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO samples(hash) VALUES (?)",
            params![hash],
        )?;
        let sample_id: i64 = tx.query_row(
            "SELECT id FROM samples WHERE hash = ?",
            params![hash],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO sample_provenance(sample_id, origin) VALUES (?, ?)",
            params![sample_id, origin],
        )?;
        if let Some(title) = title.and_then(clean_display_title_str) {
            tx.execute(
                "INSERT INTO sample_titles(sample_id, origin, title) VALUES (?, ?, ?) \
                 ON CONFLICT(sample_id, origin) DO UPDATE SET title = excluded.title",
                params![sample_id, origin, title],
            )?;
        }
        for tag in normalize_fact_tags(tags) {
            insert_tag_contribution(&tx, sample_id, &tag, origin)?;
        }
        refresh_sample_title(&tx, sample_id)?;
        tx.commit()
    }

    pub fn remove_origin(&mut self, origin: &str, sample_dir: &Path) -> Result<()> {
        let tx = self.conn.transaction()?;
        let sample_ids: Vec<i64> = {
            let mut stmt =
                tx.prepare("SELECT sample_id FROM sample_provenance WHERE origin = ?")?;
            let ids = stmt
                .query_map(params![origin], |row| row.get(0))?
                .collect::<Result<_>>()?;
            ids
        };
        provenance::retract_origin(&tx, origin)?;
        tx.execute(
            "DELETE FROM sample_provenance WHERE origin = ?",
            params![origin],
        )?;
        tx.execute(
            "DELETE FROM sample_titles WHERE origin = ?",
            params![origin],
        )?;
        tx.execute(
            "DELETE FROM sample_tag_origins WHERE origin = ?",
            params![origin],
        )?;
        let mut removed_hashes = Vec::new();
        for sample_id in sample_ids {
            tx.execute(
                "DELETE FROM sample_tags WHERE sample_id = ? AND NOT EXISTS (\
                 SELECT 1 FROM sample_tag_origins sto WHERE sto.sample_id = sample_tags.sample_id \
                 AND sto.tag_id = sample_tags.tag_id)",
                params![sample_id],
            )?;
            refresh_sample_title(&tx, sample_id)?;
            let remaining: i64 = tx.query_row(
                "SELECT COUNT(*) FROM sample_provenance WHERE sample_id = ?",
                params![sample_id],
                |row| row.get(0),
            )?;
            if remaining == 0 {
                if let Some(hash) = tx
                    .query_row(
                        "SELECT hash FROM samples WHERE id = ?",
                        params![sample_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                {
                    removed_hashes.push(hash);
                }
                tx.execute("DELETE FROM samples WHERE id = ?", params![sample_id])?;
            }
        }
        provenance::refresh_effective(&tx)?;
        tx.commit()?;
        for hash in removed_hashes {
            store::remove_stored_sample(sample_dir, &hash);
        }
        Ok(())
    }

    fn append_user_fact(&self, fact: &UserFact) -> Result<()> {
        self.append_user_facts(std::slice::from_ref(fact))
    }

    /// Append `facts` to the journal as one write and one sync.
    fn append_user_facts(&self, facts: &[UserFact]) -> Result<()> {
        let Some(path) = &self.journal_path else {
            return Ok(());
        };
        if facts.is_empty() {
            return Ok(());
        }
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(sql_io_error)?;
        let mut encoded = Vec::new();
        for fact in facts {
            serde_json::to_writer(&mut encoded, fact).map_err(sql_json_error)?;
            encoded.push(b'\n');
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(sql_io_error)?;
        file.lock_exclusive().map_err(sql_io_error)?;
        let result = file.write_all(&encoded).and_then(|_| file.sync_data());
        let unlock_result = file.unlock();
        result.map_err(sql_io_error)?;
        unlock_result.map_err(sql_io_error)
    }

    fn write_initial_user_snapshot(&self) -> Result<()> {
        let Some(path) = &self.journal_path else {
            return Ok(());
        };
        // Named for this process: several may open a fresh library at once
        // (a test run does), and each must rename a file that is still there.
        let tmp = path.with_extension(format!("jsonl.{}.tmp", std::process::id()));
        let file = File::create(&tmp).map_err(sql_io_error)?;
        let mut writer = BufWriter::new(file);
        let mut stmt = self.conn.prepare(
            "SELECT s.id, s.hash, ut.title, s.favorited FROM samples s \
             JOIN sample_provenance sp ON sp.sample_id = s.id AND sp.origin = 'user' \
             LEFT JOIN sample_titles ut ON ut.sample_id = s.id AND ut.origin = 'user' \
             ORDER BY s.hash",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, i64>(3)? != 0,
            ))
        })?;
        for row in rows {
            let (id, hash, title, favorited) = row?;
            let region = self.region_for(&hash)?.map(|info| info.origin);
            let fact = UserFact::Sample {
                hash,
                title,
                tags: self.tags_for_origin_id(id, "user")?,
                favorited,
                region,
            };
            serde_json::to_writer(&mut writer, &fact).map_err(sql_json_error)?;
            writer.write_all(b"\n").map_err(sql_io_error)?;
        }
        writer.flush().map_err(sql_io_error)?;
        writer.get_ref().sync_all().map_err(sql_io_error)?;
        fs::rename(tmp, path).map_err(sql_io_error)?;
        let byte_offset = fs::metadata(path).map_err(sql_io_error)?.len();
        self.conn.execute(
            "INSERT INTO user_fact_replay_state(singleton, byte_offset) VALUES (1, ?) \
             ON CONFLICT(singleton) DO UPDATE SET byte_offset = excluded.byte_offset",
            params![byte_offset],
        )?;
        Ok(())
    }

    fn rebuild_store_rows(&mut self, store_path: &Path) -> Result<()> {
        if let Ok(entries) = fs::read_dir(store_path) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(hash) = name.to_str().and_then(store::store_entry_hash) {
                    self.conn.execute("INSERT OR IGNORE INTO samples(hash) VALUES (?)", params![hash])?;
                }
            }
        }
        Ok(())
    }

    fn replay_user_facts(&mut self, journal_path: &Path) -> Result<()> {
        // One transaction for the whole replay: a library brought over from
        // another computer appends thousands of facts at once, and committing
        // each one on its own spends seconds waiting on the disk.
        self.conn.execute_batch("BEGIN")?;
        match self.replay_user_facts_in_transaction(journal_path) {
            Ok(()) => self.conn.execute_batch("COMMIT"),
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(error)
            }
        }
    }

    fn replay_user_facts_in_transaction(&mut self, journal_path: &Path) -> Result<()> {
        let Ok(mut file) = File::open(journal_path) else {
            return Ok(());
        };
        let file_len = file.metadata().map_err(sql_io_error)?.len();
        let mut offset: u64 = self
            .conn
            .query_row(
                "SELECT byte_offset FROM user_fact_replay_state WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        if offset > file_len {
            offset = 0;
        }
        file.seek(SeekFrom::Start(offset)).map_err(sql_io_error)?;
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        let mut line_number = 0usize;
        let mut applied = 0usize;
        loop {
            line.clear();
            if reader.read_line(&mut line).map_err(sql_io_error)? == 0 {
                break;
            }
            line_number += 1;
            if line.trim().is_empty() {
                continue;
            }
            let fact: UserFact = serde_json::from_str(&line).map_err(|error| {
                rusqlite::Error::InvalidParameterName(format!(
                    "{} after byte {offset}, line {line_number}: {error}",
                    journal_path.display()
                ))
            })?;
            self.apply_user_fact(fact)?;
            applied += 1;
        }
        // Every open comes through here, and most replay nothing. Rebuild the
        // derived table only when a fact changed its inputs, or when it has
        // never been built (a database from before the table existed).
        let unbuilt = || -> Result<bool> {
            self.conn.query_row("SELECT NOT EXISTS(SELECT 1 FROM sample_effective)", [], |row| row.get(0))
        };
        if applied > 0 || unbuilt()? {
            provenance::refresh_effective(&self.conn)?;
        }
        if applied == 0 && reader.stream_position().map_err(sql_io_error)? == offset {
            return Ok(());
        }
        let replayed_to = reader.stream_position().map_err(sql_io_error)?;
        self.conn.execute(
            "INSERT INTO user_fact_replay_state(singleton, byte_offset) VALUES (1, ?) \
             ON CONFLICT(singleton) DO UPDATE SET byte_offset = excluded.byte_offset",
            params![replayed_to],
        )?;
        Ok(())
    }

    fn apply_user_fact(&mut self, fact: UserFact) -> Result<()> {
        match fact {
            UserFact::Sample {
                hash,
                title,
                tags,
                favorited,
                region,
            } => {
                self.conn.execute(
                    "INSERT OR IGNORE INTO samples(hash) VALUES (?)",
                    params![hash],
                )?;
                let id = self.sample_id(&hash)?.expect("sample inserted");
                self.conn.execute(
                    "INSERT OR IGNORE INTO sample_provenance(sample_id, origin) VALUES (?, 'user')",
                    params![id],
                )?;
                self.conn.execute(
                    "DELETE FROM sample_titles WHERE sample_id = ? AND origin = 'user'",
                    params![id],
                )?;
                self.conn.execute(
                    "DELETE FROM sample_tag_origins WHERE sample_id = ? AND origin = 'user'",
                    params![id],
                )?;
                self.conn.execute(
                    "DELETE FROM sample_tags WHERE sample_id = ? AND NOT EXISTS (\
                     SELECT 1 FROM sample_tag_origins sto WHERE sto.sample_id = sample_tags.sample_id \
                     AND sto.tag_id = sample_tags.tag_id)",
                    params![id],
                )?;
                if let Some(title) = title.and_then(|title| clean_display_title(title)) {
                    self.conn.execute(
                        "INSERT INTO sample_titles(sample_id, origin, title) VALUES (?, 'user', ?)",
                        params![id, title],
                    )?;
                }
                for tag in normalize_fact_tags(&tags) {
                    insert_tag_contribution(&self.conn, id, &tag, "user")?;
                }
                self.conn.execute(
                    "UPDATE samples SET favorited = ? WHERE id = ?",
                    params![favorited as i64, id],
                )?;
                if let Some(region) = &region {
                    provenance::insert_region(&self.conn, id, region)?;
                }
                refresh_sample_title(&self.conn, id)?;
            }
            UserFact::AddTag { hash, tag } => {
                if let Some(id) = self.sample_id(&hash)? {
                    insert_tag_contribution(&self.conn, id, &tag, "user")?;
                }
            }
            UserFact::RemoveTag { hash, tag } => {
                if let Some(id) = self.sample_id(&hash)? {
                    self.conn.execute("DELETE FROM sample_tag_origins WHERE sample_id = ? AND origin = 'user' AND tag_id IN (SELECT id FROM tags WHERE name = ? COLLATE NOCASE)", params![id, tag])?;
                    self.conn.execute("DELETE FROM sample_tags WHERE sample_id = ? AND tag_id IN (SELECT id FROM tags WHERE name = ? COLLATE NOCASE) AND NOT EXISTS (SELECT 1 FROM sample_tag_origins sto WHERE sto.sample_id = sample_tags.sample_id AND sto.tag_id = sample_tags.tag_id)", params![id, tag])?;
                }
            }
            UserFact::SetFavorite { hash, favorited } => {
                self.conn.execute(
                    "UPDATE samples SET favorited = ? WHERE hash = ?",
                    params![favorited as i64, hash],
                )?;
            }
            UserFact::SetTitle { hash, title } => {
                if let Some(id) = self.sample_id(&hash)? {
                    self.conn.execute(
                        "DELETE FROM sample_titles WHERE sample_id = ? AND origin = 'user'",
                        params![id],
                    )?;
                    if let Some(title) = title.and_then(clean_display_title) {
                        self.conn.execute("INSERT INTO sample_titles(sample_id, origin, title) VALUES (?, 'user', ?)", params![id, title])?;
                    }
                    refresh_sample_title(&self.conn, id)?;
                }
            }
            // A fact with no wire id names nothing and is skipped.
            UserFact::Source(fact) => {
                if !fact.id.trim().is_empty() {
                    provenance::upsert_source(&self.conn, fact.layer_origin(), &fact)?;
                }
            }
            UserFact::Capture(fact) => {
                if !fact.id.trim().is_empty() {
                    provenance::upsert_capture(&self.conn, &fact)?;
                }
            }
            UserFact::SetSource { hash, source_kind, source, track_title, track_pos } => {
                provenance::link_source(
                    &self.conn,
                    &hash,
                    "user",
                    source_kind.as_deref(),
                    source.as_deref(),
                    track_title.as_deref(),
                    track_pos.as_deref(),
                )?;
            }
            UserFact::SetCapture { hash, capture, start_ms, end_ms } => {
                provenance::link_capture(&self.conn, &hash, "user", capture.as_deref(), start_ms, end_ms)?;
            }
            UserFact::MergeSource { from, into } => {
                provenance::merge_source_uids(&self.conn, &from, &into)?;
            }
            UserFact::Alias { hash, scheme, value } => {
                provenance::insert_alias(&self.conn, &hash, &scheme, &value)?;
            }
            UserFact::Derivation { hash, method, parent, parent_title, role, recipe } => {
                stems::apply_derivation(
                    &self.conn,
                    &hash,
                    &method,
                    parent.as_deref(),
                    parent_title.as_deref(),
                    role.as_deref(),
                    recipe.as_deref(),
                )?;
            }
            UserFact::SetAttr { hash, name, num, text } => {
                attrs::apply_set_attr(&self.conn, &hash, &name, num, text.as_deref())?;
            }
            UserFact::AnalysisPatch(patch) => {
                analysis_doc::apply_patch_fact(self, &patch)?;
            }
            UserFact::StemSet { song, recipe } => {
                stems::apply_stem_set(&self.conn, &song, recipe.as_deref())?;
            }
            UserFact::Forget { hashes } => {
                stems::apply_forget(&self.conn, &hashes)?;
            }
            UserFact::ClearDerivation { hash } => {
                if let Some(id) = self.sample_id(&hash)? {
                    self.conn.execute("DELETE FROM sample_derivations WHERE sample_id = ?", params![id])?;
                }
            }
            UserFact::Unknown => {}
        }
        Ok(())
    }

    fn sample_id(&self, hash: &str) -> Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT id FROM samples WHERE hash = ?",
                params![hash],
                |row| row.get(0),
            )
            .optional()
    }

    fn sample_available(&self, hash: &str) -> bool {
        self.store_path
            .as_ref()
            .is_some_and(|store| store::stored_sample_path(store, hash).is_some())
    }

    fn check_samples_available(&self, hashes: &[&str]) -> Vec<bool> {
        let Some(store) = self.store_path.as_deref() else {
            return vec![false; hashes.len()];
        };
        if hashes.len() <= 32 {
            return hashes
                .iter()
                .map(|hash| store::stored_sample_path(store, hash).is_some())
                .collect();
        }
        let current_mtime = fs::metadata(store).and_then(|meta| meta.modified()).ok();
        let cache_valid = current_mtime.is_some_and(|mtime| {
            self.available_cache.borrow().as_ref().is_some_and(|cache| {
                cache.mtime == mtime
                    && cache
                        .scanned_at
                        .duration_since(cache.mtime)
                        .is_ok_and(|age| age >= Duration::from_secs(1))
            })
        });
        if !cache_valid {
            let scanned_at = SystemTime::now();
            let mut present = HashSet::new();
            if let Ok(entries) = fs::read_dir(store) {
                for entry in entries.flatten() {
                    let file_name = entry.file_name();
                    let Some(name) = file_name.to_str() else {
                        continue;
                    };
                    let Some(stem) = store::store_entry_hash(name) else {
                        continue;
                    };
                    let is_file = match entry.file_type() {
                        Ok(ft) if ft.is_file() => true,
                        Ok(ft) if ft.is_symlink() => entry.path().is_file(),
                        Ok(_) => false,
                        Err(_) => entry.path().is_file(),
                    };
                    if is_file {
                        present.insert(stem.to_string());
                    }
                }
            }
            if let Some(mtime) = current_mtime {
                *self.available_cache.borrow_mut() = Some(AvailableStoreCache {
                    mtime,
                    scanned_at,
                    hashes: present,
                });
            } else {
                return hashes.iter().map(|hash| present.contains(*hash)).collect();
            }
        }
        let cache = self.available_cache.borrow();
        let present = &cache.as_ref().expect("populated store availability cache").hashes;
        hashes.iter().map(|hash| present.contains(*hash)).collect()
    }

    fn origins_for_id(&self, sample_id: i64) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT origin FROM sample_provenance WHERE sample_id = ? ORDER BY origin COLLATE NOCASE",
        )?;
        let origins = stmt
            .query_map(params![sample_id], |row| row.get(0))?
            .collect();
        origins
    }

    fn tags_for_origin_id(&self, sample_id: i64, origin: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT t.name FROM tags t \
             JOIN sample_tag_origins sto ON sto.tag_id = t.id \
             WHERE sto.sample_id = ? AND sto.origin = ? ORDER BY t.name COLLATE NOCASE",
        )?;
        let tags = stmt
            .query_map(params![sample_id, origin], |row| row.get(0))?
            .collect();
        tags
    }

    fn tags_for_id(&self, sample_id: i64) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT t.name \
             FROM tags t \
             JOIN sample_tags st ON st.tag_id = t.id \
             WHERE st.sample_id = ? \
             ORDER BY t.name COLLATE NOCASE",
        )?;
        let rows = stmt
            .query_map(params![sample_id], |row| row.get(0))?
            .collect();
        rows
    }
}

#[derive(Debug)]
struct QueriedSample {
    id: i64,
    hash: String,
    title: Option<String>,
    favorited: bool,
}

pub fn initialize_connection(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "foreign_keys", "ON")?;
    provenance::retire_legacy_tables(conn)?;
    conn.execute_batch(SCHEMA_SQL)?;
    conn.execute_batch(attrs::ATTRS_SQL)?;
    conn.execute_batch(analysis_doc::PATCHES_SQL)?;
    provenance::migrate_from_legacy(conn)?;
    stems::migrate_stem_columns(conn)?;
    Ok(())
}

fn migrate_legacy_rows(conn: &Connection) -> Result<()> {
    let migrated: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = 1)",
        [],
        |row| row.get(0),
    )?;
    if migrated {
        return Ok(());
    }
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT OR IGNORE INTO sample_provenance(sample_id, origin) SELECT id, 'user' FROM samples",
        [],
    )?;
    tx.execute("INSERT OR IGNORE INTO sample_titles(sample_id, origin, title) SELECT id, 'user', title FROM samples WHERE title IS NOT NULL AND TRIM(title) != ''", [])?;
    tx.execute("INSERT OR IGNORE INTO sample_tag_origins(sample_id, tag_id, origin) SELECT sample_id, tag_id, 'user' FROM sample_tags", [])?;
    tx.execute("INSERT INTO schema_migrations(version) VALUES (1)", [])?;
    tx.commit()
}

fn insert_tag_contribution(
    conn: &Connection,
    sample_id: i64,
    tag: &str,
    origin: &str,
) -> Result<()> {
    let tag = tag.trim();
    if tag.is_empty() {
        return Ok(());
    }
    conn.execute("INSERT OR IGNORE INTO tags(name) VALUES (?)", params![tag])?;
    let tag_id: i64 = conn.query_row(
        "SELECT id FROM tags WHERE name = ? COLLATE NOCASE",
        params![tag],
        |row| row.get(0),
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO sample_tag_origins(sample_id, tag_id, origin) VALUES (?, ?, ?)",
        params![sample_id, tag_id, origin],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO sample_tags(sample_id, tag_id) VALUES (?, ?)",
        params![sample_id, tag_id],
    )?;
    Ok(())
}

fn refresh_sample_title(conn: &Connection, sample_id: i64) -> Result<()> {
    let title: Option<String> = conn.query_row(
        "SELECT title FROM sample_titles WHERE sample_id = ? \
         ORDER BY CASE origin WHEN 'user' THEN 0 WHEN 'factory' THEN 1 ELSE 2 END, origin COLLATE NOCASE LIMIT 1",
        params![sample_id], |row| row.get(0),
    ).optional()?;
    conn.execute(
        "UPDATE samples SET title = ? WHERE id = ?",
        params![title, sample_id],
    )?;
    Ok(())
}

fn normalize_fact_tags(tags: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    tags.iter()
        .map(|tag| tag.trim())
        .filter(|tag| !tag.is_empty())
        .filter(|tag| seen.insert(tag.to_lowercase()))
        .map(str::to_string)
        .collect()
}

/// Each origin narrows the rows to samples carrying it. Two are not
/// provenances: `region` (the samples cut from another one) and
/// `pack/<name>` (a pack's members).
pub(crate) fn append_origin_filter(sql: &mut String, values: &mut Vec<String>, origins: &[&str]) {
    for origin in origins
        .iter()
        .map(|origin| origin.trim())
        .filter(|origin| !origin.is_empty())
    {
        if origin == REGION_METHOD {
            sql.push_str(" AND EXISTS (SELECT 1 FROM sample_derivations sd_filter WHERE sd_filter.sample_id = s.id AND sd_filter.method = ?)");
        } else if let Some(hash) = origin.strip_prefix(SAMPLE_FILTER_PREFIX) {
            sql.push_str(" AND s.hash = ?");
            values.push(hash.to_ascii_lowercase());
            continue;
        } else if let Some(uid) = origin.strip_prefix(SOURCE_FILTER_PREFIX) {
            sql.push_str(" AND EXISTS (SELECT 1 FROM sample_effective se_filter JOIN sources so_filter ON so_filter.id = se_filter.source_id WHERE se_filter.sample_id = s.id AND so_filter.uid = ?)");
            values.push(uid.to_string());
            continue;
        } else if let Some(uid) = origin.strip_prefix(CAPTURE_FILTER_PREFIX) {
            sql.push_str(" AND EXISTS (SELECT 1 FROM sample_effective se_filter JOIN captures c_filter ON c_filter.id = se_filter.capture_id WHERE se_filter.sample_id = s.id AND c_filter.uid = ?)");
            values.push(uid.to_string());
            continue;
        } else if let Some(kind) = origin.strip_prefix(UNSOURCED_FILTER_PREFIX) {
            sql.push_str(" AND NOT EXISTS (SELECT 1 FROM sample_effective se_filter WHERE se_filter.sample_id = s.id AND se_filter.kind = ? AND se_filter.source_id IS NOT NULL)");
            values.push(kind.to_string());
            continue;
        } else if let Some(method) = origin.strip_prefix(MADE_FILTER_PREFIX) {
            if method == SLICE_METHOD {
                sql.push_str(" AND EXISTS (SELECT 1 FROM sample_derivations sd_filter WHERE sd_filter.sample_id = s.id AND sd_filter.method IN (?, ?))");
                values.push(SLICE_METHOD.to_string());
                values.push(REGION_METHOD.to_string());
            } else {
                sql.push_str(" AND EXISTS (SELECT 1 FROM sample_derivations sd_filter WHERE sd_filter.sample_id = s.id AND sd_filter.method = ?)");
                values.push(method.to_string());
            }
            continue;
        } else if let Some(pack) = origin.strip_prefix(PACK_FILTER_PREFIX) {
            sql.push_str(" AND EXISTS (SELECT 1 FROM pack_members pm_filter JOIN packs p_filter ON p_filter.id = pm_filter.pack_id WHERE pm_filter.hash = s.hash AND p_filter.name = ?)");
            values.push(pack.to_string());
            continue;
        } else {
            sql.push_str(" AND EXISTS (SELECT 1 FROM sample_provenance sp_filter WHERE sp_filter.sample_id = s.id AND sp_filter.origin = ?)");
        }
        values.push(origin.to_string());
    }
}

/// SQL predicate excluding derived working audio (`stem`, `slice`, `resample`,
/// `region`) from the default Sample view so slices (including saved regions)
/// and resamples stay in their own types rather than flooding the main library.
const HIDDEN_DERIVATIONS_SQL: &str =
    " AND NOT EXISTS (SELECT 1 FROM sample_derivations sd_hidden WHERE sd_hidden.sample_id = s.id \
      AND sd_hidden.method IN ('stem', 'slice', 'resample', 'region'))";

/// The default Sample list hides stems (they nest under their song), slices
/// (`made/slice`, including saved regions), and resamples (`made/resample`)
/// unless a type/origin filter explicitly asks for them, a pack lists them, or
/// a filter names one sample.
pub(crate) fn append_derivation_visibility(sql: &mut String, origins: &[&str]) {
    let shown = origins.iter().map(|origin| origin.trim()).any(|origin| {
        origin == REGION_METHOD
            || origin.starts_with(MADE_FILTER_PREFIX)
            || origin.starts_with(SAMPLE_FILTER_PREFIX)
            || origin.starts_with(PACK_FILTER_PREFIX)
    });
    if !shown {
        sql.push_str(HIDDEN_DERIVATIONS_SQL);
    }
}

fn sql_io_error(error: std::io::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(error))
}

fn sql_json_error(error: serde_json::Error) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(error))
}

/// A content-store file name: a SHA-256 digest in hex (64 digits).
pub fn is_content_hash(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub fn display_title_for_sample_path(path: &Path) -> Option<String> {
    let hash = path.file_stem()?.to_str()?.trim();
    if hash.is_empty() {
        return None;
    }

    let db_path = crate::app_paths::app_paths().sample_db_path();
    if !db_path.is_file() {
        return None;
    }

    let db = SampleDb::open(&db_path).ok()?;
    db.title_for_hash(hash).ok().flatten()
}

/// The stored sample whose display title is exactly `title`, when exactly one
/// is: a title shared by several samples names none of them.
pub fn unique_sample_path_for_title(title: &str) -> Option<std::path::PathBuf> {
    let title = title.trim();
    if title.is_empty() {
        return None;
    }
    let paths = crate::app_paths::app_paths();
    let db_path = paths.sample_db_path();
    if !db_path.is_file() {
        return None;
    }
    let db = SampleDb::open_read_only(&db_path).ok()?;
    let mut statement = db
        .conn
        .prepare("SELECT hash FROM samples WHERE title = ? LIMIT 2")
        .ok()?;
    let hashes: Vec<String> = statement
        .query_map(params![title], |row| row.get(0))
        .ok()?
        .filter_map(|hash| hash.ok())
        .collect();
    let [hash] = hashes.as_slice() else {
        return None;
    };
    store::stored_sample_path(&paths.samples_dir(), hash)
}

pub(crate) fn sqlite_like_contains_pattern(text: &str) -> String {
    let mut pattern = String::with_capacity(text.len() + 2);
    pattern.push('%');
    for ch in text.chars() {
        match ch {
            '%' | '_' | '\\' => {
                pattern.push('\\');
                pattern.push(ch);
            }
            _ => pattern.push(ch),
        }
    }
    pattern.push('%');
    pattern
}

pub(crate) fn append_browser_sample_filter(
    sql: &mut String,
    values: &mut Vec<String>,
    include_tags: &[&str],
    text: Option<&str>,
) {
    for tag in include_tags
        .iter()
        .map(|tag| tag.trim())
        .filter(|tag| !tag.is_empty())
    {
        sql.push_str(
            " AND EXISTS (\
             SELECT 1 FROM sample_tags st_filter \
             JOIN tags t_filter ON t_filter.id = st_filter.tag_id \
             WHERE st_filter.sample_id = s.id AND t_filter.name = ? COLLATE NOCASE)",
        );
        values.push(tag.to_string());
    }

    if let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) {
        let pattern = sqlite_like_contains_pattern(text);
        sql.push_str(
            " AND (COALESCE(s.title, '') COLLATE NOCASE LIKE ? ESCAPE '\\' \
             OR s.hash COLLATE NOCASE LIKE ? ESCAPE '\\' \
             OR EXISTS (\
                 SELECT 1 FROM sample_tags st_text \
                 JOIN tags t_text ON t_text.id = st_text.tag_id \
                 WHERE st_text.sample_id = s.id \
                 AND t_text.name COLLATE NOCASE LIKE ? ESCAPE '\\'))",
        );
        values.push(pattern.clone());
        values.push(pattern.clone());
        values.push(pattern);
    }
}

fn normalized_tag_set(tags: &[&str]) -> HashSet<String> {
    tags.iter()
        .map(|tag| tag.trim().to_lowercase())
        .filter(|tag| !tag.is_empty())
        .collect()
}

fn clean_display_title(title: String) -> Option<String> {
    clean_display_title_str(&title)
}

fn clean_display_title_str(title: &str) -> Option<String> {
    let without_controls: String = title.chars().filter(|ch| !ch.is_control()).collect();
    let title = without_controls.trim();
    (!title.is_empty()).then(|| title.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_only_browser_connection_observes_commits_without_replaying_the_journal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("samples.db");
        let mut writer = SampleDb::open(&path).unwrap();
        writer.insert_sample_with_tags("abc123", Some("Kick"), &["drum".to_string()]).unwrap();
        // Opening a reader must not interpret or rewrite the import journal.
        let journal = dir.path().join("samples.jsonl");
        fs::write(&journal, "not a journal record\n").unwrap();
        let reader = SampleDb::open_read_only(&path).unwrap();
        assert_eq!(reader.query_samples_for_browser(&[], Some("Kick")).unwrap().len(), 1);
        assert!(reader.connection().execute("DELETE FROM samples", []).is_err());
        writer.connection().execute("UPDATE samples SET title = 'Snare'", []).unwrap();
        assert!(reader.query_samples_for_browser(&[], Some("Kick")).unwrap().is_empty());
        assert_eq!(reader.query_samples_for_browser(&[], Some("Snare")).unwrap().len(), 1);
        assert_eq!(fs::read_to_string(journal).unwrap(), "not a journal record\n");
    }

    fn insert_sample(db: &SampleDb, hash: &str, title: Option<&str>, favorited: bool) {
        db.connection()
            .execute(
                "INSERT INTO samples(hash, title, favorited) VALUES (?, ?, ?)",
                params![hash, title, if favorited { 1 } else { 0 }],
            )
            .expect("insert sample");
    }

    #[test]
    fn sample_db_schema_initializes_with_foreign_keys() {
        let db = SampleDb::open_in_memory().expect("open db");
        let foreign_keys: i64 = db
            .connection()
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .expect("foreign key pragma");
        assert_eq!(foreign_keys, 1);

        let table_count: i64 = db
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'source_refs'",
                [],
                |row| row.get(0),
            )
            .expect("source refs table");
        assert_eq!(table_count, 1);
    }

    #[test]
    fn sample_db_query_filters_tags_text_and_favorites() {
        let db = SampleDb::open_in_memory().expect("open db");
        insert_sample(&db, "aaa111", Some("Dark 909 Kick"), true);
        insert_sample(&db, "bbb222", Some("Bright Snare"), false);
        insert_sample(&db, "ccc333", Some("Dark Pad"), true);
        db.add_tag("aaa111", "drums").expect("tag");
        db.add_tag("aaa111", "dark").expect("tag");
        db.add_tag("bbb222", "drums").expect("tag");
        db.add_tag("ccc333", "instruments").expect("tag");
        db.add_tag("ccc333", "dark").expect("tag");

        let rows = db
            .query(&["dark"], &["instruments"], Some("kick"), true, &[])
            .expect("query");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].hash, "aaa111");
        assert_eq!(rows[0].tags, vec!["dark".to_string(), "drums".to_string()]);
    }

    #[test]
    fn sample_db_browser_query_matches_tags_and_returns_adjacent_facets() {
        let db = SampleDb::open_in_memory().expect("open db");
        insert_sample(&db, "aaa111", Some("Deep Kick"), false);
        insert_sample(&db, "bbb222", Some("Round Kick"), false);
        insert_sample(&db, "ccc333", Some("Bright Snare"), false);
        db.add_tag("aaa111", "kick").expect("tag");
        db.add_tag("aaa111", "808").expect("tag");
        db.add_tag("bbb222", "kick").expect("tag");
        db.add_tag("bbb222", "909").expect("tag");
        db.add_tag("ccc333", "snare").expect("tag");
        db.add_tag("ccc333", "909").expect("tag");

        let rows = db
            .query_samples_for_browser(&["kick"], Some("808"))
            .expect("browser samples");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].hash, "aaa111");

        let facets = db
            .adjacent_tags(&["kick"], None, 16)
            .expect("adjacent tags");
        let names: Vec<_> = facets.iter().map(|facet| facet.name.as_str()).collect();
        assert!(names.contains(&"kick"));
        assert!(names.contains(&"808"));
        assert!(names.contains(&"909"));
        assert!(facets
            .iter()
            .any(|facet| facet.name == "kick" && facet.selected && facet.count == 2));
    }

    #[test]
    fn sample_db_browser_text_search_matches_tag_names() {
        let db = SampleDb::open_in_memory().expect("open db");
        insert_sample(&db, "aaa111", Some("Plain One"), false);
        insert_sample(&db, "bbb222", Some("Plain Two"), false);
        db.add_tag("aaa111", "vocals").expect("tag");
        db.add_tag("bbb222", "kick").expect("tag");

        let rows = db
            .query_samples_for_browser(&[], Some("vocal"))
            .expect("browser samples");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].hash, "aaa111");
    }

    #[test]
    fn sample_db_tag_mutations_are_idempotent_and_case_insensitive() {
        let db = SampleDb::open_in_memory().expect("open db");
        insert_sample(&db, "aaa111", Some("Kick"), false);

        db.add_tag("aaa111", "Drums").expect("add tag");
        db.add_tag("aaa111", "drums").expect("add duplicate tag");
        assert_eq!(
            db.list_tags().expect("list tags"),
            vec!["Drums".to_string()]
        );
        assert_eq!(db.tags_for("aaa111").expect("sample tags").len(), 1);

        db.remove_tag("aaa111", "DRUMS").expect("remove tag");
        assert!(db.tags_for("aaa111").expect("sample tags").is_empty());
    }

    #[test]
    fn sample_db_title_lookup_trims_empty_titles() {
        let db = SampleDb::open_in_memory().expect("open db");
        insert_sample(&db, "aaa111", Some("\u{0006}  Kick  \u{0007}"), false);
        insert_sample(&db, "bbb222", Some("   "), false);
        insert_sample(&db, "ccc333", None, false);

        assert_eq!(
            db.title_for_hash("aaa111").expect("title"),
            Some("Kick".to_string())
        );
        assert_eq!(db.title_for_hash("bbb222").expect("empty title"), None);
        assert_eq!(db.title_for_hash("ccc333").expect("null title"), None);
        assert_eq!(db.title_for_hash("missing").expect("missing title"), None);
    }

    #[test]
    fn sample_db_set_favorite_updates_only_target_sample() {
        let db = SampleDb::open_in_memory().expect("open db");
        insert_sample(&db, "aaa111", Some("Kick"), false);
        insert_sample(&db, "bbb222", Some("Snare"), false);

        db.set_favorite("bbb222", true).expect("favorite");
        let rows = db.query(&[], &[], None, true, &[]).expect("favorites");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].hash, "bbb222");
        assert!(rows[0].favorited);
    }

    #[test]
    fn deleting_index_rebuilds_user_curation_from_store_and_journal() {
        let root = std::env::temp_dir().join(format!(
            "eseq-sample-db-rebuild-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("samples")).unwrap();
        fs::write(root.join("samples/abc123.wav"), b"stored transcode bytes").unwrap();
        let db_path = root.join("samples.db");
        {
            let db = SampleDb::open(&db_path).unwrap();
            db.append_user_fact(&UserFact::Sample {
                hash: "abc123".to_string(),
                title: None,
                tags: Vec::new(),
                favorited: false,
                region: None,
            })
            .unwrap();
        }
        {
            let db = SampleDb::open(&db_path).unwrap();
            db.set_title("abc123", Some("My Kick")).unwrap();
            db.add_tag("abc123", "Drums").unwrap();
            db.set_favorite("abc123", true).unwrap();
        }
        fs::remove_file(&db_path).unwrap();
        let rebuilt = SampleDb::open(&db_path).unwrap();
        let rows = rebuilt.query(&[], &[], None, false, &[]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title.as_deref(), Some("My Kick"));
        assert_eq!(rows[0].tags, vec!["Drums"]);
        assert!(rows[0].favorited);
        assert_eq!(rows[0].origins, vec!["user"]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn opening_existing_index_replays_facts_appended_before_a_crash() {
        let root = std::env::temp_dir().join(format!(
            "eseq-sample-db-pending-journal-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("samples")).unwrap();
        fs::write(root.join("samples/abc123.wav"), b"stored transcode bytes").unwrap();
        let db_path = root.join("samples.db");
        {
            let db = SampleDb::open(&db_path).unwrap();
            db.append_user_fact(&UserFact::Sample {
                hash: "abc123".to_string(),
                title: None,
                tags: Vec::new(),
                favorited: false,
                region: None,
            })
            .unwrap();
            db.append_user_fact(&UserFact::AddTag {
                hash: "abc123".to_string(),
                tag: "Recovered".to_string(),
            })
            .unwrap();
            assert!(db.tags_for("abc123").unwrap().is_empty());
        }
        let reopened = SampleDb::open(&db_path).unwrap();
        assert_eq!(reopened.tags_for("abc123").unwrap(), vec!["Recovered"]);
        let _ = fs::remove_dir_all(root);
    }

    fn region_of(parent: &str) -> RegionOrigin {
        RegionOrigin {
            parent_hash: parent.to_string(),
            parent_title: Some("Think".to_string()),
            start_frame: 22_050,
            end_frame: 44_100,
            sample_rate: 44_100,
        }
    }

    #[test]
    fn regions_filter_through_the_region_origin_facet() {
        let mut db = SampleDb::open_in_memory().unwrap();
        db.insert_sample_with_tags("parent", Some("Think"), &[]).unwrap();
        db.insert_region_sample("cut", Some("Snare"), &[], &region_of("parent")).unwrap();

        let rows = db.query(&[], &[], None, false, &[REGION_METHOD]).unwrap();
        assert_eq!(rows.iter().map(|row| row.hash.as_str()).collect::<Vec<_>>(), vec!["cut"]);
        // The "from" line's jump filters to the parent alone.
        let rows = db.query(&[], &[], None, false, &["sample/PARENT"]).unwrap();
        assert_eq!(rows.iter().map(|row| row.hash.as_str()).collect::<Vec<_>>(), vec!["parent"]);
        let facet = db.list_origins().unwrap().into_iter().find(|o| o.name == REGION_METHOD);
        assert_eq!(facet.map(|facet| facet.count), Some(1));
        let info = db.region_for("cut").unwrap().unwrap();
        assert_eq!(info.parent_title.as_deref(), Some("Think"));
        assert!(db.region_for("parent").unwrap().is_none());
    }

    #[test]
    fn a_region_keeps_its_saved_parent_title_when_the_parent_is_gone() {
        let mut db = SampleDb::open_in_memory().unwrap();
        db.insert_region_sample("cut", None, &[], &region_of("missing")).unwrap();
        let info = db.region_for("cut").unwrap().unwrap();
        assert!(!info.parent_in_library);
        assert_eq!(info.parent_title.as_deref(), Some("Think"));
    }

    #[test]
    fn rebuilding_the_index_from_the_journal_restores_regions_and_skips_unknown_facts() {
        let root = std::env::temp_dir().join(format!(
            "eseq-sample-db-region-rebuild-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("samples")).unwrap();
        let db_path = root.join("samples.db");
        {
            let mut db = SampleDb::open(&db_path).unwrap();
            db.insert_sample_with_tags("parent", Some("Think"), &[]).unwrap();
            db.insert_region_sample("cut", Some("Snare"), &[], &region_of("parent")).unwrap();
        }
        let mut journal = OpenOptions::new().append(true).open(root.join("samples.jsonl")).unwrap();
        journal.write_all(b"{\"kind\":\"from_the_future\",\"x\":1}\n").unwrap();
        fs::remove_file(&db_path).unwrap();
        let rebuilt = SampleDb::open(&db_path).unwrap();
        let info = rebuilt.region_for("cut").unwrap().expect("region replayed");
        assert_eq!(info.origin, region_of("parent"));
        assert!(info.parent_in_library);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn packs_persist_in_their_own_file_and_filter_the_browser() {
        let root = std::env::temp_dir().join(format!(
            "eseq-sample-db-packs-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("samples")).unwrap();
        let db_path = root.join("samples.db");
        {
            let mut db = SampleDb::open(&db_path).unwrap();
            for hash in ["a", "b", "c"] {
                db.insert_sample_with_tags(hash, None, &[]).unwrap();
            }
            db.add_to_pack("Training Set 1", "c").unwrap();
            db.add_to_pack("training set 1", "a").unwrap();
            db.add_to_pack("training set 1", "a").unwrap();
            db.add_to_pack("Kit", "b").unwrap();
            db.remove_from_pack("Kit", "b").unwrap();
            let rows = db.query(&[], &[], None, false, &["pack/training set 1"]).unwrap();
            assert_eq!(rows.iter().map(|r| r.hash.as_str()).collect::<Vec<_>>(), vec!["a", "c"]);
            assert_eq!(db.packs_for("a").unwrap(), vec!["Training Set 1"]);
            assert!(db.tags_for("a").unwrap().is_empty(), "packs are not tags");
        }
        let file: PacksFile =
            serde_json::from_slice(&fs::read(root.join(PACKS_FILE)).unwrap()).unwrap();
        assert_eq!(
            file.packs,
            vec![
                Pack { name: "Kit".into(), samples: vec![] },
                Pack { name: "Training Set 1".into(), samples: vec!["c".into(), "a".into()] },
            ]
        );
        // The file is the source of truth: a rebuilt index reads it back.
        fs::remove_file(&db_path).unwrap();
        let rebuilt = SampleDb::open(&db_path).unwrap();
        assert_eq!(rebuilt.packs().unwrap(), file.packs);
        rebuilt.delete_pack("kit").unwrap();
        assert_eq!(rebuilt.packs().unwrap().len(), 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn sample_db_query_order_is_deterministic() {
        let db = SampleDb::open_in_memory().expect("open db");
        insert_sample(&db, "ccc333", None, false);
        insert_sample(&db, "bbb222", Some("Alpha"), false);
        insert_sample(&db, "aaa111", Some("alpha"), false);

        let rows = db.query(&[], &[], None, false, &[]).expect("query");
        let hashes: Vec<_> = rows.into_iter().map(|row| row.hash).collect();
        assert_eq!(hashes, vec!["aaa111", "bbb222", "ccc333"]);
    }

    #[test]
    fn browser_rows_query_matches_full_query_and_batch_availability() {
        let root = std::env::temp_dir().join(format!(
            "eseq-sample-db-browser-rows-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = root.join("samples");
        fs::create_dir_all(&store).unwrap();
        let db_path = root.join("samples.db");
        {
            let mut db = SampleDb::open(&db_path).unwrap();
            // Insert > 32 rows so batch read_dir availability kicks in.
            for idx in 0..40 {
                let hash = format!("h{idx:03}");
                let title = format!("Sample {idx:03}");
                db.insert_sample_with_tags(&hash, Some(&title), &["kick".to_string()]).unwrap();
                if idx % 2 == 0 {
                    fs::write(store.join(format!("{hash}.wav")), b"RIFF").unwrap();
                }
            }
            // Add a second origin on one sample to verify sorted origin aggregation.
            db.contribute_sample("h000", Some("Sample 000"), &[], "pkg:alpha").unwrap();
        }

        let reader = SampleDb::open_read_only(&db_path).unwrap();
        for sort in [
            SampleSort::NameAscending,
            SampleSort::NameDescending,
            SampleSort::Newest,
            SampleSort::Oldest,
        ] {
            let full = reader.query_samples_for_browser_sorted(&[], &[], None, 100, sort).unwrap();
            let fast = reader.query_browser_rows_sorted(&[], &[], None, 100, sort).unwrap();
            assert_eq!(fast.len(), full.len());
            for (fast_row, full_row) in fast.iter().zip(full.iter()) {
                assert_eq!(fast_row.hash, full_row.hash);
                assert_eq!(fast_row.title, full_row.title);
                assert_eq!(fast_row.origins, full_row.origins);
                assert_eq!(fast_row.available, full_row.available);
            }
        }
        let available_count = reader
            .query_browser_rows_sorted(&[], &[], None, 100, SampleSort::NameAscending)
            .unwrap()
            .into_iter()
            .filter(|r| r.available)
            .count();
        assert_eq!(available_count, 20);

        // Removing a file from the store updates availability on the next query.
        fs::remove_file(store.join("h000.wav")).unwrap();
        let after_remove = reader
            .query_browser_rows_sorted(&[], &[], None, 100, SampleSort::NameAscending)
            .unwrap();
        assert!(!after_remove.iter().find(|r| r.hash == "h000").unwrap().available);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn tag_facets_for_names_matches_adjacent_tags_case_insensitively() {
        let db = SampleDb::open_in_memory().expect("open db");
        insert_sample(&db, "a1", Some("A1"), false);
        insert_sample(&db, "a2", Some("A2"), false);
        insert_sample(&db, "a3", Some("A3"), false);
        db.add_tag("a1", "Kick").unwrap();
        db.add_tag("a2", "kick").unwrap();
        db.add_tag("a3", "Snare").unwrap();

        let facets = db.tag_facets_for_names(&["kick", "snare", "missing"]).unwrap();
        assert_eq!(facets.len(), 2);
        let kick = facets.iter().find(|f| f.name.eq_ignore_ascii_case("kick")).unwrap();
        let snare = facets.iter().find(|f| f.name.eq_ignore_ascii_case("snare")).unwrap();
        assert_eq!(kick.count, 2);
        assert_eq!(snare.count, 1);

        let global = db.adjacent_tags(&[], None, 16).unwrap();
        assert_eq!(global.len(), 2);
        assert_eq!(global[0].count, 2);
        assert_eq!(global[1].count, 1);
    }

    #[test]
    fn derived_slices_and_resamples_stay_out_of_library_and_promote_cleanly() {
        let root = std::env::temp_dir().join(format!(
            "eseq-sample-db-derived-categories-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let db_path = root.join("samples.db");
        {
            let mut db = SampleDb::open(&db_path).unwrap();
            db.insert_sample_with_tags("lib1", Some("Kick 909"), &["kick".into()]).unwrap();
            db.insert_derived_sample("slc1", Some("Vocal slice"), &["kick".into()], SLICE_METHOD, Some("lib1"), None)
                .unwrap();
            db.insert_derived_sample("res1", Some("Drums (fx)"), &[], RESAMPLE_METHOD, Some("lib1"), None)
                .unwrap();

            // Default Library query excludes slices and resamples (and their tags).
            let lib_rows = db.query_browser_rows_sorted(&[], &[], None, 100, SampleSort::NameAscending).unwrap();
            assert_eq!(lib_rows.iter().map(|r| r.hash.as_str()).collect::<Vec<_>>(), vec!["lib1"]);
            let kick_facets = db.tag_facets_for_names(&["kick"]).unwrap();
            assert_eq!(kick_facets[0].count, 1, "hidden slice must not inflate Library tag counts");
            assert_eq!(db.adjacent_tags(&[], None, 16).unwrap()[0].count, 1);

            // Category filters return each derived category cleanly.
            let slice_rows = db
                .query_browser_rows_sorted(&[], &["made/slice"], None, 100, SampleSort::NameAscending)
                .unwrap();
            assert_eq!(slice_rows.iter().map(|r| r.hash.as_str()).collect::<Vec<_>>(), vec!["slc1"]);
            let res_rows = db
                .query_browser_rows_sorted(&[], &["made/resample"], None, 100, SampleSort::NameAscending)
                .unwrap();
            assert_eq!(res_rows.iter().map(|r| r.hash.as_str()).collect::<Vec<_>>(), vec!["res1"]);

            // Packs still surface slices added to them explicitly.
            db.add_to_pack("Burial Chops", "slc1").unwrap();
            let pack_rows = db
                .query_browser_rows_sorted(&[], &["pack/Burial Chops"], None, 100, SampleSort::NameAscending)
                .unwrap();
            assert_eq!(pack_rows.iter().map(|r| r.hash.as_str()).collect::<Vec<_>>(), vec!["slc1"]);

            assert_eq!(
                db.category_counts().unwrap(),
                SampleCategoryCounts { library: 1, slices: 1, resamples: 1 }
            );

            // Saved sampler regions merge into Slices (excluded from Sample library).
            db.insert_region_sample("reg1", Some("Kick region"), &[], &region_of("lib1")).unwrap();
            assert_eq!(
                db.category_counts().unwrap(),
                SampleCategoryCounts { library: 1, slices: 2, resamples: 1 }
            );
            let slice_with_region: Vec<String> = db
                .query_browser_rows_sorted(&[], &["made/slice"], None, 100, SampleSort::NameAscending)
                .unwrap()
                .into_iter()
                .map(|r| r.hash)
                .collect();
            assert_eq!(slice_with_region, vec!["reg1", "slc1"]);

            // Promoting a slice moves it into Library durably across journal replay.
            assert!(db.promote_to_library("slc1").unwrap());
            assert_eq!(
                db.category_counts().unwrap(),
                SampleCategoryCounts { library: 2, slices: 1, resamples: 1 }
            );
        }
        // Rebuild SQLite index from journal -> promotion & remaining derivation replay cleanly.
        fs::remove_file(&db_path).unwrap();
        let rebuilt = SampleDb::open(&db_path).unwrap();
        assert_eq!(
            rebuilt.category_counts().unwrap(),
            SampleCategoryCounts { library: 2, slices: 1, resamples: 1 }
        );
        let lib_hashes: Vec<String> = rebuilt
            .query_browser_rows_sorted(&[], &[], None, 100, SampleSort::NameAscending)
            .unwrap()
            .into_iter()
            .map(|r| r.hash)
            .collect();
        assert_eq!(lib_hashes, vec!["lib1", "slc1"]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn legacy_slice_and_resample_migration_converts_only_generated_clip_rows() {
        let root = std::env::temp_dir().join(format!(
            "eseq-sample-db-legacy-slice-mig-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let db_path = root.join("samples.db");
        {
            let mut db = SampleDb::open(&db_path).unwrap();
            db.insert_sample_with_tags("old_slc", Some("Vocal slice"), &["Slice".into()]).unwrap();
            db.insert_sample_with_tags("old_res", Some("Loop (fx)"), &["Resampled".into()]).unwrap();
            // User-imported sample that happens to carry a "Slice" tag + other tags stays in Library.
            db.insert_sample_with_tags("real_loop", Some("Breakbeat slice"), &["Slice".into(), "drums".into()])
                .unwrap();
            db.insert_sample_with_tags("real_hit", Some("My Pad"), &["Slice".into()]).unwrap();
            // Simulate a pre-v5 database before reopening.
            db.conn.execute("DELETE FROM schema_migrations WHERE version = 5", []).unwrap();
        }
        let migrated = SampleDb::open(&db_path).unwrap();
        assert_eq!(
            migrated.category_counts().unwrap(),
            SampleCategoryCounts { library: 2, slices: 1, resamples: 1 }
        );
        assert!(migrated.tags_for("old_slc").unwrap().is_empty(), "synthetic Slice tag removed");
        assert!(migrated.tags_for("old_res").unwrap().is_empty(), "synthetic Resampled tag removed");
        assert_eq!(
            migrated
                .query_browser_rows_sorted(&[], &["made/slice"], None, 100, SampleSort::NameAscending)
                .unwrap()
                .into_iter()
                .map(|r| r.hash)
                .collect::<Vec<_>>(),
            vec!["old_slc"]
        );
        assert_eq!(
            migrated
                .query_browser_rows_sorted(&[], &["made/resample"], None, 100, SampleSort::NameAscending)
                .unwrap()
                .into_iter()
                .map(|r| r.hash)
                .collect::<Vec<_>>(),
            vec!["old_res"]
        );
        let _ = fs::remove_dir_all(root);
    }
}
