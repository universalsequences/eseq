//! Songs and stems in the library (spores-spec §3.2-3.3).
//!
//! A stem is a sample derived from a song: a `sample_derivations` row with
//! `method = 'stem'`, its `role` (vocals, drums, …) and the `recipe` that
//! produced it. A song's stem set is the query `parent_hash = ? AND
//! method = 'stem' AND recipe = ?`; there is no table of sets.

use rusqlite::{params, Connection, OptionalExtension, Result};

use super::{attrs, clean_display_title, provenance, SampleDb, UserFact};

/// The `sample_derivations.method` of a stem.
pub const STEM_METHOD: &str = "stem";

/// The canonical roles, in display order. Roles are an open string.
pub const CANONICAL_STEM_ROLES: [&str; 4] = ["vocals", "drums", "bass", "other"];

/// Schema migration 4: `role` and `recipe` on derivations.
const STEM_COLUMNS_VERSION: i64 = 4;

/// Where a derived sample came from, as the library knows it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Derivation {
    pub method: String,
    pub parent_hash: Option<String>,
    /// The parent's current title, else the one saved with the derivation.
    pub parent_title: Option<String>,
    pub parent_in_library: bool,
    pub role: Option<String>,
    pub recipe: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StemRow {
    pub role: String,
    pub hash: String,
    pub recipe: String,
}

/// A song that has at least one stem set.
#[derive(Debug, Clone, PartialEq)]
pub struct SongRow {
    pub hash: String,
    pub title: Option<String>,
    /// Newest first; the first is the current set.
    pub recipes: Vec<String>,
    /// Roles of the current set, canonical order first.
    pub roles: Vec<String>,
    pub bpm: Option<f64>,
    pub key: Option<String>,
    pub duration_ms: Option<f64>,
}

impl SampleDb {
    /// Add a stem of `parent_hash` to the library: a `sample` fact and a
    /// `derivation` fact carrying role and recipe. A sample already in the
    /// library gets the derivation if it has none. False when nothing changed.
    pub fn insert_stem_sample(
        &mut self,
        hash: &str,
        title: Option<&str>,
        tags: &[String],
        parent_hash: &str,
        role: &str,
        recipe: &str,
    ) -> Result<bool> {
        let hash = hash.trim();
        if hash.is_empty() {
            return Ok(false);
        }
        let inserted = self.insert_sample_with_tags(hash, title, tags)?;
        if self.derivation_for(hash)?.is_some_and(|derivation| derivation.method == STEM_METHOD) {
            return Ok(inserted);
        }
        let fact = UserFact::Derivation {
            hash: hash.to_string(),
            method: STEM_METHOD.to_string(),
            parent: Some(parent_hash.trim().to_string()),
            parent_title: self.title_for_hash(parent_hash)?,
            role: Some(role.trim().to_string()),
            recipe: Some(recipe.trim().to_string()),
        };
        self.append_user_fact(&fact)?;
        self.apply_user_fact(fact)?;
        provenance::refresh_effective(&self.conn)?;
        Ok(true)
    }

    /// How `hash` was made, when it was derived from something.
    pub fn derivation_for(&self, hash: &str) -> Result<Option<Derivation>> {
        let row = self
            .conn
            .query_row(
                "SELECT d.method, d.parent_hash, d.parent_title, d.role, d.recipe, p.title, p.id IS NOT NULL \
                 FROM sample_derivations d JOIN samples s ON s.id = d.sample_id \
                 LEFT JOIN samples p ON p.hash = d.parent_hash WHERE s.hash = ?",
                params![hash.trim()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, bool>(6)?,
                    ))
                },
            )
            .optional()?;
        Ok(row.map(|(method, parent_hash, saved_title, role, recipe, title, in_library)| Derivation {
            method,
            parent_hash,
            parent_title: title.and_then(clean_display_title).or(saved_title),
            parent_in_library: in_library,
            role,
            recipe,
        }))
    }

    /// The recipes `parent_hash` has stems from: the user's chosen set
    /// first, then newest first. The first is the current set.
    pub fn stem_recipes(&self, parent_hash: &str) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT d.recipe FROM sample_derivations d JOIN samples s ON s.id = d.sample_id \
             LEFT JOIN stem_set_prefs p ON p.parent_hash = d.parent_hash AND p.recipe = d.recipe \
             WHERE d.parent_hash = ? AND d.method = ? AND d.recipe IS NOT NULL \
             GROUP BY d.recipe ORDER BY MAX(p.recipe IS NOT NULL) DESC, MAX(s.id) DESC",
        )?;
        let recipes = stmt.query_map(params![parent_hash.trim(), STEM_METHOD], |row| row.get(0))?.collect();
        recipes
    }

    /// Make `recipe` the current stem set of `song` (`None`: the newest).
    /// Journaled.
    pub fn choose_stem_set(&mut self, song: &str, recipe: Option<&str>) -> Result<()> {
        let fact = UserFact::StemSet {
            song: song.trim().to_string(),
            recipe: recipe.map(str::trim).filter(|recipe| !recipe.is_empty()).map(str::to_string),
        };
        self.append_user_fact(&fact)?;
        self.apply_user_fact(fact)
    }

    /// Take `song` and every stem derived from it out of the library and
    /// the store. Journaled; returns the hashes removed.
    pub fn delete_song_and_stems(&mut self, song: &str) -> Result<Vec<String>> {
        let song = song.trim().to_string();
        let mut hashes: Vec<String> = {
            let mut stmt = self.conn.prepare(
                "SELECT s.hash FROM sample_derivations d JOIN samples s ON s.id = d.sample_id \
                 WHERE d.parent_hash = ? AND d.method = ?",
            )?;
            let rows = stmt.query_map(params![song, STEM_METHOD], |row| row.get(0))?.collect::<Result<_>>()?;
            rows
        };
        hashes.push(song);
        let fact = UserFact::Forget { hashes: hashes.clone() };
        self.append_user_fact(&fact)?;
        self.apply_user_fact(fact)?;
        if let Some(store) = self.store_path.clone() {
            for hash in &hashes {
                if !self.contains_sample(hash)? {
                    super::store::remove_stored_sample(&store, hash);
                }
            }
        }
        Ok(hashes)
    }

    /// The stem set of `parent_hash` from `recipe`, or from its current
    /// recipe (the newest) when `None`; canonical roles first.
    pub fn song_stems(&self, parent_hash: &str, recipe: Option<&str>) -> Result<Vec<StemRow>> {
        let recipe = match recipe.map(str::trim).filter(|recipe| !recipe.is_empty()) {
            Some(recipe) => recipe.to_string(),
            None => match self.stem_recipes(parent_hash)?.into_iter().next() {
                Some(recipe) => recipe,
                None => return Ok(Vec::new()),
            },
        };
        stems_of(&self.conn, parent_hash.trim(), &recipe)
    }

    /// The current stem set of every song with stems, keyed by `parent_hash`,
    /// in a single SQL query (canonical roles first, matching `song_stems`).
    pub fn all_current_song_stems(&self) -> Result<std::collections::HashMap<String, Vec<StemRow>>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT d.parent_hash, COALESCE(d.role, ''), s.hash, d.recipe, s.id, \
             (p.recipe IS NOT NULL) \
             FROM sample_derivations d \
             JOIN samples s ON s.id = d.sample_id \
             LEFT JOIN stem_set_prefs p ON p.parent_hash = d.parent_hash AND p.recipe = d.recipe \
             WHERE d.method = ? AND d.parent_hash IS NOT NULL AND d.recipe IS NOT NULL",
        )?;
        let rows = stmt
            .query_map(params![STEM_METHOD], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, bool>(5)?,
                ))
            })?
            .collect::<Result<Vec<_>>>()?;

        // Pick each song's winning recipe with the same ordering as `stem_recipes`:
        // user-preferred recipe first, then newest sample id.
        let mut recipe_rank: std::collections::HashMap<(&str, &str), (bool, i64)> =
            std::collections::HashMap::new();
        for (parent, _, _, recipe, sample_id, preferred) in &rows {
            let entry = recipe_rank
                .entry((parent.as_str(), recipe.as_str()))
                .or_insert((*preferred, *sample_id));
            entry.0 |= *preferred;
            if *sample_id > entry.1 {
                entry.1 = *sample_id;
            }
        }
        let mut winning_recipe: std::collections::HashMap<&str, (&str, (bool, i64))> =
            std::collections::HashMap::new();
        for ((parent, recipe), rank) in recipe_rank {
            winning_recipe
                .entry(parent)
                .and_modify(|current| {
                    if rank > current.1 {
                        *current = (recipe, rank);
                    }
                })
                .or_insert((recipe, rank));
        }

        let mut by_song: std::collections::HashMap<String, Vec<StemRow>> =
            std::collections::HashMap::new();
        for (parent, role, hash, recipe, _, _) in &rows {
            if winning_recipe
                .get(parent.as_str())
                .is_some_and(|(winner, _)| *winner == recipe.as_str())
            {
                by_song.entry(parent.clone()).or_default().push(StemRow {
                    role: role.clone(),
                    hash: hash.clone(),
                    recipe: recipe.clone(),
                });
            }
        }
        for stems in by_song.values_mut() {
            stems.sort_by_key(|stem| {
                let rank = CANONICAL_STEM_ROLES
                    .iter()
                    .position(|role| *role == stem.role)
                    .unwrap_or(usize::MAX);
                (rank, stem.role.clone(), stem.hash.clone())
            });
        }
        Ok(by_song)
    }

    /// Songs with stems, by title, optionally narrowed to titles containing
    /// `query`, with what the browser and Spores sort and filter on.
    pub fn songs_with_stems(&self, query: Option<&str>) -> Result<Vec<SongRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT d.parent_hash, p.title FROM sample_derivations d \
             JOIN samples p ON p.hash = d.parent_hash WHERE d.method = ? \
             ORDER BY LOWER(COALESCE(NULLIF(p.title, ''), p.hash)), p.hash",
        )?;
        let songs: Vec<(String, Option<String>)> =
            stmt.query_map(params![STEM_METHOD], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_>>()?;
        let needle = query.map(str::trim).filter(|query| !query.is_empty()).map(str::to_lowercase);
        let mut out = Vec::new();
        for (hash, title) in songs {
            let title = title.and_then(clean_display_title);
            if let Some(needle) = &needle {
                let haystack = title.as_deref().unwrap_or(&hash).to_lowercase();
                if !haystack.contains(needle.as_str()) {
                    continue;
                }
            }
            let recipes = self.stem_recipes(&hash)?;
            let roles = match recipes.first() {
                Some(recipe) => stems_of(&self.conn, &hash, recipe)?.into_iter().map(|stem| stem.role).collect(),
                None => Vec::new(),
            };
            let attrs = self.attrs(&hash)?;
            let get = |name: &str| attrs.iter().find(|attr| attr.name == name).map(|attr| attr.value.clone());
            out.push(SongRow {
                bpm: get("bpm").and_then(|value| value.as_num()),
                key: get("key").and_then(|value| value.as_text().map(str::to_string)),
                duration_ms: get("duration_ms").and_then(|value| value.as_num()),
                hash,
                title,
                recipes,
                roles,
            });
        }
        Ok(out)
    }
}

fn stems_of(conn: &Connection, parent_hash: &str, recipe: &str) -> Result<Vec<StemRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT COALESCE(d.role, ''), s.hash, d.recipe FROM sample_derivations d \
         JOIN samples s ON s.id = d.sample_id \
         WHERE d.parent_hash = ? AND d.method = ? AND d.recipe = ?",
    )?;
    let mut stems: Vec<StemRow> = stmt
        .query_map(params![parent_hash, STEM_METHOD, recipe], |row| {
            Ok(StemRow { role: row.get(0)?, hash: row.get(1)?, recipe: row.get(2)? })
        })?
        .collect::<Result<_>>()?;
    stems.sort_by_key(|stem| {
        let rank = CANONICAL_STEM_ROLES.iter().position(|role| *role == stem.role).unwrap_or(usize::MAX);
        (rank, stem.role.clone(), stem.hash.clone())
    });
    Ok(stems)
}

/// Record a derivation with its parent (a stem, or anything else that names
/// one). A derivation already recorded for the sample is restated.
pub(super) fn apply_derivation(
    conn: &Connection,
    hash: &str,
    method: &str,
    parent: Option<&str>,
    parent_title: Option<&str>,
    role: Option<&str>,
    recipe: Option<&str>,
) -> Result<()> {
    let Some(parent) = parent.map(str::trim).filter(|parent| !parent.is_empty()) else {
        return provenance::insert_unparented_derivation(conn, hash, method);
    };
    let Some(sample_id) =
        conn.query_row("SELECT id FROM samples WHERE hash = ?", params![hash], |row| row.get::<_, i64>(0)).optional()?
    else {
        return Ok(());
    };
    conn.execute(
        "INSERT INTO sample_derivations(sample_id, method, parent_hash, parent_title, role, recipe) \
         VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT(sample_id) DO UPDATE SET method = excluded.method, parent_hash = excluded.parent_hash, \
         parent_title = excluded.parent_title, role = excluded.role, recipe = excluded.recipe",
        params![sample_id, method.trim(), parent, parent_title, role, recipe],
    )?;
    attrs::refresh_resolved(conn, sample_id)
}

pub(super) fn apply_stem_set(conn: &Connection, song: &str, recipe: Option<&str>) -> Result<()> {
    match recipe {
        Some(recipe) => conn.execute(
            "INSERT INTO stem_set_prefs(parent_hash, recipe) VALUES (?, ?) \
             ON CONFLICT(parent_hash) DO UPDATE SET recipe = excluded.recipe",
            params![song, recipe],
        )?,
        None => conn.execute("DELETE FROM stem_set_prefs WHERE parent_hash = ?", params![song])?,
    };
    Ok(())
}

/// Forget the user's say-so on `hashes`; a sample nobody else (a package)
/// contributes leaves the index.
pub(super) fn apply_forget(conn: &Connection, hashes: &[String]) -> Result<()> {
    for hash in hashes {
        let Some(id) =
            conn.query_row("SELECT id FROM samples WHERE hash = ?", params![hash], |row| row.get::<_, i64>(0)).optional()?
        else {
            continue;
        };
        conn.execute("DELETE FROM sample_provenance WHERE sample_id = ? AND origin = 'user'", params![id])?;
        let others: bool =
            conn.query_row("SELECT EXISTS(SELECT 1 FROM sample_provenance WHERE sample_id = ?)", params![id], |row| row.get(0))?;
        if !others {
            conn.execute("DELETE FROM samples WHERE id = ?", params![id])?;
        }
    }
    Ok(())
}

/// Schema migration 4, once per database: `role` and `recipe` columns and the
/// stem-set index. Guarded by the columns themselves too, so a database an
/// older build recreated the table in still gets them.
pub(super) fn migrate_stem_columns(conn: &Connection) -> Result<()> {
    let has_column = |name: &str| -> Result<bool> {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('sample_derivations') WHERE name = ?)",
            params![name],
            |row| row.get(0),
        )
    };
    let tx = conn.unchecked_transaction()?;
    if !has_column("role")? {
        tx.execute_batch("ALTER TABLE sample_derivations ADD COLUMN role TEXT")?;
    }
    if !has_column("recipe")? {
        tx.execute_batch("ALTER TABLE sample_derivations ADD COLUMN recipe TEXT")?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_sample_derivations_stems \
         ON sample_derivations(parent_hash, method, recipe); \
         CREATE TABLE IF NOT EXISTS stem_set_prefs (parent_hash TEXT PRIMARY KEY, recipe TEXT NOT NULL);",
    )?;
    tx.execute("INSERT OR IGNORE INTO schema_migrations(version) VALUES (?)", params![STEM_COLUMNS_VERSION])?;
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample_db::attrs::AttrValue;
    use crate::sample_db::{RegionOrigin, SampleSort};

    fn hash(c: char) -> String {
        c.to_string().repeat(64)
    }

    #[test]
    fn stems_nest_out_of_the_flat_list_and_only_stems_inherit_tempo() {
        let mut db = SampleDb::open_in_memory().unwrap();
        let (song, stem, region) = (hash('a'), hash('b'), hash('c'));
        db.insert_sample_with_tags(&song, Some("Think"), &[]).unwrap();
        db.insert_stem_sample(&stem, Some("Think (drums)"), &[], &song, "drums", "r@1").unwrap();
        let cut = RegionOrigin { parent_hash: song.clone(), parent_title: None, start_frame: 0, end_frame: 10, sample_rate: 44_100 };
        db.insert_region_sample(&region, Some("Think chop"), &[], &cut).unwrap();
        db.put_detected_attrs(&song, "detect:r@1", &[("bpm", Some(AttrValue::Num(98.0)), Some(0.9))]).unwrap();

        assert_eq!(db.attr(&stem, "bpm").unwrap().unwrap().value, AttrValue::Num(98.0));
        assert!(db.attr(&region, "bpm").unwrap().is_none(), "regions do not inherit");

        let listed = |origins: &[&str]| -> Vec<String> {
            db.query_browser_rows_sorted(&[], origins, None, 100, SampleSort::default())
                .unwrap()
                .into_iter()
                .map(|row| row.hash)
                .collect()
        };
        assert_eq!(listed(&[]), [song.clone()], "stems and regions are under their own types");
        assert_eq!(listed(&["region"]), [region.clone()]);
        assert_eq!(listed(&["made/stem"]), [stem.clone()]);

        assert_eq!(db.song_stems(&song, None).unwrap()[0].role, "drums");
        db.insert_stem_sample(&hash('d'), None, &[], &song, "drums", "r@2").unwrap();
        assert_eq!(db.stem_recipes(&song).unwrap(), ["r@2", "r@1"]);
        db.choose_stem_set(&song, Some("r@1")).unwrap();
        assert_eq!(db.stem_recipes(&song).unwrap(), ["r@1", "r@2"]);
        assert_eq!(db.song_stems(&song, None).unwrap()[0].hash, stem);

        let removed = db.delete_song_and_stems(&song).unwrap();
        assert_eq!(removed.len(), 3);
        assert!(!db.contains_sample(&song).unwrap());
        assert!(!db.contains_sample(&stem).unwrap());
        assert!(db.contains_sample(&region).unwrap(), "a region of the song stays");
    }
}
