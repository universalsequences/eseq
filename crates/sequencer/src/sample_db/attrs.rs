//! Sample attributes (sample-provenance-spec §3.5): named, typed values per
//! origin, resolved by the layer precedence of §3.4 into
//! `sample_attr_resolved`.
//!
//! The `user` layer is journaled (`set_attr` facts). Detected layers
//! (`detect:<method>`) are recomputable and are not: the stem analysis
//! documents project theirs again whenever the index is rebuilt.
//!
//! Attributes do not inherit through derivations, except that a definition
//! may opt in for `method = 'stem'` (spores-spec §3.4): a stem is
//! sample-aligned with its song, so its tempo and key are the song's.

use rusqlite::{params, Connection, OptionalExtension, Result};

use super::provenance::origin_rank;
use super::stems::STEM_METHOD;
use super::{SampleDb, UserFact};

pub(super) const ATTRS_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS sample_attrs (
    sample_id  INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    origin     TEXT NOT NULL,
    name       TEXT NOT NULL,
    num        REAL,
    text       TEXT,
    confidence REAL,
    PRIMARY KEY (sample_id, origin, name)
);
CREATE TABLE IF NOT EXISTS sample_attr_resolved (
    sample_id INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE,
    name      TEXT NOT NULL,
    num       REAL,
    text      TEXT,
    origin    TEXT NOT NULL,
    PRIMARY KEY (sample_id, name)
);
CREATE INDEX IF NOT EXISTS idx_attr_num  ON sample_attr_resolved(name, num);
CREATE INDEX IF NOT EXISTS idx_attr_text ON sample_attr_resolved(name, text);
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrType {
    Number,
    Text,
}

/// How the browser filters on an attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrFilter {
    Range,
    Chips,
    Contains,
}

/// One attribute's definition. The storage is generic: a new attribute is a
/// row here and a detector, not a migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttrDef {
    pub name: &'static str,
    pub kind: AttrType,
    pub unit: Option<&'static str>,
    pub filter: AttrFilter,
    /// A stem (`method = 'stem'`) with no layer of its own takes its song's
    /// resolved value.
    pub inherit_through_stem: bool,
}

pub const ATTR_DEFS: &[AttrDef] = &[
    AttrDef { name: "bpm", kind: AttrType::Number, unit: Some("bpm"), filter: AttrFilter::Range, inherit_through_stem: true },
    AttrDef { name: "key", kind: AttrType::Text, unit: None, filter: AttrFilter::Chips, inherit_through_stem: true },
    AttrDef { name: "root", kind: AttrType::Number, unit: Some("midi"), filter: AttrFilter::Range, inherit_through_stem: false },
    AttrDef { name: "pc_set", kind: AttrType::Number, unit: None, filter: AttrFilter::Contains, inherit_through_stem: false },
    AttrDef { name: "duration_ms", kind: AttrType::Number, unit: Some("ms"), filter: AttrFilter::Range, inherit_through_stem: false },
    // Comma list of the stem roles a song has, so the browser can filter
    // "has stems" (spores-spec §3.4).
    AttrDef { name: "stems", kind: AttrType::Text, unit: None, filter: AttrFilter::Chips, inherit_through_stem: false },
];

pub fn attr_def(name: &str) -> Option<&'static AttrDef> {
    ATTR_DEFS.iter().find(|def| def.name == name)
}

#[derive(Debug, Clone, PartialEq)]
pub enum AttrValue {
    Num(f64),
    Text(String),
}

impl AttrValue {
    fn columns(&self) -> (Option<f64>, Option<&str>) {
        match self {
            Self::Num(num) => (Some(*num), None),
            Self::Text(text) => (None, Some(text.as_str())),
        }
    }

    fn from_columns(num: Option<f64>, text: Option<String>) -> Option<Self> {
        match (num, text) {
            (Some(num), _) => Some(Self::Num(num)),
            (None, Some(text)) => Some(Self::Text(text)),
            (None, None) => None,
        }
    }

    pub fn as_num(&self) -> Option<f64> {
        match self {
            Self::Num(num) => Some(*num),
            Self::Text(_) => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Num(_) => None,
        }
    }
}

/// An attribute's winning value and the layer it came from. `inherited`
/// when a stem took it from its song.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedAttr {
    pub name: String,
    pub value: AttrValue,
    pub origin: String,
    pub inherited: bool,
}

/// Run `write` so that all of it lands or none does. A savepoint, unlike
/// BEGIN, also nests: replaying the journal writes these from inside its own
/// transaction.
fn in_savepoint(conn: &Connection, write: impl FnOnce(&Connection) -> Result<()>) -> Result<()> {
    conn.execute_batch("SAVEPOINT attrs")?;
    let written = write(conn);
    if written.is_err() {
        let _ = conn.execute_batch("ROLLBACK TO attrs");
    }
    conn.execute_batch("RELEASE attrs")?;
    written
}

impl SampleDb {
    /// The user's value of `name` on `hash` (the `user` layer, which wins);
    /// `None` clears it so a lower layer shows through. Journaled.
    pub fn set_attr(&mut self, hash: &str, name: &str, value: Option<AttrValue>) -> Result<()> {
        let hash = hash.trim();
        if hash.is_empty() || name.trim().is_empty() {
            return Ok(());
        }
        let (num, text) = match &value {
            Some(value) => {
                let (num, text) = value.columns();
                (num, text.map(str::to_string))
            }
            None => (None, None),
        };
        let fact = UserFact::SetAttr { hash: hash.to_string(), name: name.trim().to_string(), num, text };
        self.append_user_fact(&fact)?;
        self.apply_user_fact(fact)
    }

    /// Replace what detector `origin` says about `hash`: each named value is
    /// written (with its confidence), and a name given `None` loses that
    /// origin's layer. Not journaled; detected values are recomputable.
    pub fn put_detected_attrs(
        &self,
        hash: &str,
        origin: &str,
        values: &[(&str, Option<AttrValue>, Option<f64>)],
    ) -> Result<()> {
        let Some(sample_id) = sample_id(&self.conn, hash.trim())? else {
            return Ok(());
        };
        in_savepoint(&self.conn, |conn| {
            for (name, value, confidence) in values {
                write_layer(conn, sample_id, origin, name, value.as_ref(), *confidence)?;
            }
            refresh_resolved(conn, sample_id)
        })
    }

    /// Drop every layer of `hash` whose origin starts with `prefix` for the
    /// given names (a re-projection clears what an older recipe said).
    pub fn clear_attr_layers(&self, hash: &str, origin_prefix: &str, names: &[&str]) -> Result<()> {
        let Some(sample_id) = sample_id(&self.conn, hash.trim())? else {
            return Ok(());
        };
        in_savepoint(&self.conn, |conn| {
            for name in names {
                conn.execute(
                    "DELETE FROM sample_attrs WHERE sample_id = ? AND name = ? AND origin LIKE ? || '%'",
                    params![sample_id, name, origin_prefix],
                )?;
            }
            refresh_resolved(conn, sample_id)
        })
    }

    /// The resolved value of `name` on `hash`.
    pub fn attr(&self, hash: &str, name: &str) -> Result<Option<ResolvedAttr>> {
        Ok(self.attrs(hash)?.into_iter().find(|attr| attr.name == name))
    }

    /// Every resolved attribute of `hash`, by name.
    pub fn attrs(&self, hash: &str) -> Result<Vec<ResolvedAttr>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT r.name, r.num, r.text, r.origin, \
             NOT EXISTS(SELECT 1 FROM sample_attrs a WHERE a.sample_id = r.sample_id AND a.name = r.name) \
             FROM sample_attr_resolved r JOIN samples s ON s.id = r.sample_id \
             WHERE s.hash = ? ORDER BY r.name",
        )?;
        let rows = stmt
            .query_map(params![hash.trim()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<f64>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>>>()?;
        Ok(rows
            .into_iter()
            .filter_map(|(name, num, text, origin, inherited)| {
                AttrValue::from_columns(num, text).map(|value| ResolvedAttr { name, value, origin, inherited })
            })
            .collect())
    }
}

/// Apply a journaled `set_attr` fact to the `user` layer.
pub(super) fn apply_set_attr(conn: &Connection, hash: &str, name: &str, num: Option<f64>, text: Option<&str>) -> Result<()> {
    let Some(sample_id) = sample_id(conn, hash)? else {
        return Ok(());
    };
    let value = match (num, text) {
        (Some(num), _) => Some(AttrValue::Num(num)),
        (None, Some(text)) => Some(AttrValue::Text(text.to_string())),
        (None, None) => None,
    };
    write_layer(conn, sample_id, "user", name, value.as_ref(), None)?;
    refresh_resolved(conn, sample_id)
}

fn write_layer(
    conn: &Connection,
    sample_id: i64,
    origin: &str,
    name: &str,
    value: Option<&AttrValue>,
    confidence: Option<f64>,
) -> Result<()> {
    match value {
        Some(value) => {
            let (num, text) = value.columns();
            conn.execute(
                "INSERT INTO sample_attrs(sample_id, origin, name, num, text, confidence) VALUES (?, ?, ?, ?, ?, ?) \
                 ON CONFLICT(sample_id, origin, name) DO UPDATE SET num = excluded.num, text = excluded.text, \
                 confidence = excluded.confidence",
                params![sample_id, origin, name, num, text, confidence],
            )?;
        }
        None => {
            conn.execute(
                "DELETE FROM sample_attrs WHERE sample_id = ? AND origin = ? AND name = ?",
                params![sample_id, origin, name],
            )?;
        }
    }
    Ok(())
}

fn sample_id(conn: &Connection, hash: &str) -> Result<Option<i64>> {
    conn.query_row("SELECT id FROM samples WHERE hash = ?", params![hash], |row| row.get(0)).optional()
}

/// Recompute `sample_attr_resolved` for `sample_id`, then for the stems
/// derived from it (they may inherit).
pub(super) fn refresh_resolved(conn: &Connection, sample_id: i64) -> Result<()> {
    resolve_one(conn, sample_id)?;
    let hash: Option<String> =
        conn.query_row("SELECT hash FROM samples WHERE id = ?", params![sample_id], |row| row.get(0)).optional()?;
    if let Some(hash) = hash {
        let children: Vec<i64> = {
            let mut stmt = conn.prepare_cached(
                "SELECT sample_id FROM sample_derivations WHERE parent_hash = ? AND method = ?",
            )?;
            let rows = stmt.query_map(params![hash, STEM_METHOD], |row| row.get(0))?.collect::<Result<_>>()?;
            rows
        };
        for child in children {
            resolve_one(conn, child)?;
        }
    }
    Ok(())
}

fn resolve_one(conn: &Connection, sample_id: i64) -> Result<()> {
    conn.execute("DELETE FROM sample_attr_resolved WHERE sample_id = ?", params![sample_id])?;
    let layers: Vec<(String, String, Option<f64>, Option<String>)> = {
        let mut stmt =
            conn.prepare_cached("SELECT name, origin, num, text FROM sample_attrs WHERE sample_id = ?")?;
        let rows = stmt
            .query_map(params![sample_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
            .collect::<Result<_>>()?;
        rows
    };
    let mut best: std::collections::BTreeMap<String, (u8, String, Option<f64>, Option<String>)> =
        std::collections::BTreeMap::new();
    for (name, origin, num, text) in layers {
        if num.is_none() && text.is_none() {
            continue;
        }
        let rank = origin_rank(&origin);
        let better = best
            .get(&name)
            .is_none_or(|(held, held_origin, ..)| (rank, origin.as_str()) < (*held, held_origin.as_str()));
        if better {
            best.insert(name, (rank, origin, num, text));
        }
    }
    let mut insert = conn.prepare_cached(
        "INSERT INTO sample_attr_resolved(sample_id, name, num, text, origin) VALUES (?, ?, ?, ?, ?)",
    )?;
    for (name, (_, origin, num, text)) in &best {
        insert.execute(params![sample_id, name, num, text, origin])?;
    }
    // A stem takes what its song resolved for the names that opt in and
    // that it says nothing about itself.
    let parent: Option<i64> = conn
        .query_row(
            "SELECT p.id FROM sample_derivations d JOIN samples p ON p.hash = d.parent_hash \
             WHERE d.sample_id = ? AND d.method = ?",
            params![sample_id, STEM_METHOD],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(parent) = parent {
        for def in ATTR_DEFS.iter().filter(|def| def.inherit_through_stem && !best.contains_key(def.name)) {
            conn.execute(
                "INSERT INTO sample_attr_resolved(sample_id, name, num, text, origin) \
                 SELECT ?, name, num, text, origin FROM sample_attr_resolved WHERE sample_id = ? AND name = ?",
                params![sample_id, parent, def.name],
            )?;
        }
    }
    Ok(())
}
