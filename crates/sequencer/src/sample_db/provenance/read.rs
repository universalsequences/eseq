//! Reading provenance for the browser (spec §10): what a sample is from, the
//! sources of a kind, and where a source's image is on disk.

use std::path::PathBuf;

use rusqlite::{params, OptionalExtension, Result};

use super::{source_row, CaptureRow, SourceRow, CAPTURE_ROW_SQL, SOURCE_ROW_COLUMNS};
use crate::sample_db::{SampleDb, ASSETS_DIR};

/// Everything a sample is from: one source per kind (its own link, its
/// capture's, or the one it inherits from the sample it was cut from), and
/// the capture the audio came through.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SampleSources {
    pub sources: Vec<SourceRow>,
    pub capture: Option<CaptureRow>,
    /// Where in the capture this sample starts, in milliseconds, when its
    /// own link says. A region does not inherit its parent's position.
    pub capture_start_ms: Option<i64>,
}

impl SampleSources {
    pub fn is_empty(&self) -> bool {
        self.sources.is_empty() && self.capture.is_none()
    }
}

/// A source with how many samples resolve to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceListing {
    pub source: SourceRow,
    pub samples: usize,
}

/// The order of a grid of sources.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SourceSort {
    /// Newest year first, then by name.
    #[default]
    YearDescending,
    YearAscending,
    /// The source whose sample was most recently added to the index first.
    Newest,
    Oldest,
    NameAscending,
    NameDescending,
}

impl SourceSort {
    /// The browser's name for the order; anything unknown is newest year
    /// first.
    pub fn parse(name: &str) -> Self {
        match name {
            "year" => Self::YearAscending,
            "added-desc" => Self::Newest,
            "added" => Self::Oldest,
            "name" => Self::NameAscending,
            "name-desc" => Self::NameDescending,
            _ => Self::YearDescending,
        }
    }

    // A source's name is its creator (or its title, when it has none); the
    // nameless go last in either direction. Under the sample filters `s` is
    // only the samples that pass, so "newest" is the newest of those. `id`
    // breaks ties in `added_at`, as it does for the list of samples.
    fn order_by(self) -> String {
        const NAME: &str = "COALESCE(so.creator_sort, so.creator, so.title)";
        let by_name = |direction: &str| {
            format!("{NAME} IS NULL, LOWER({NAME}){direction}, LOWER(COALESCE(so.title, '')){direction}")
        };
        const YEAR: &str = "COALESCE(so.original_year, so.year)";
        match self {
            Self::YearDescending => format!("{YEAR} IS NULL, {YEAR} DESC, {}", by_name("")),
            Self::YearAscending => format!("{YEAR} IS NULL, {YEAR}, {}", by_name("")),
            Self::Newest => "MAX(s.added_at) DESC, MAX(s.id) DESC".to_string(),
            Self::Oldest => "MAX(s.added_at), MAX(s.id)".to_string(),
            Self::NameAscending => by_name(""),
            Self::NameDescending => by_name(" DESC"),
        }
    }
}

impl SampleDb {
    /// What the sample `hash` is from. Records come first, then the other
    /// kinds by name.
    pub fn provenance_for(&self, hash: &str) -> Result<SampleSources> {
        let hash = hash.trim();
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {SOURCE_ROW_COLUMNS} FROM sources WHERE id IN (\
             SELECT e.source_id FROM sample_effective e JOIN samples s ON s.id = e.sample_id WHERE s.hash = ?) \
             ORDER BY kind != 'record', kind"
        ))?;
        let sources = stmt.query_map(params![hash], source_row)?.collect::<Result<_>>()?;
        let capture = self
            .conn
            .query_row(
                &format!(
                    "{CAPTURE_ROW_SQL} WHERE c.id = (\
                     SELECT e.capture_id FROM sample_effective e JOIN samples s ON s.id = e.sample_id \
                     WHERE s.hash = ? AND e.kind = '')"
                ),
                params![hash],
                super::capture_row,
            )
            .optional()?;
        let capture_start_ms = self
            .conn
            .query_row(
                &format!(
                    "SELECT c.start_ms FROM sample_captures c JOIN samples s ON s.id = c.sample_id \
                     WHERE s.hash = ? AND c.start_ms IS NOT NULL ORDER BY {}, c.origin LIMIT 1",
                    super::ORIGIN_RANK_SQL.replace("origin", "c.origin")
                ),
                params![hash],
                |row| row.get(0),
            )
            .optional()?;
        Ok(SampleSources { sources, capture, capture_start_ms })
    }

    /// The sources of `kind` that at least one sample resolves to, newest
    /// year first and then by creator (or title, for a source with no
    /// creator), with the nameless last.
    pub fn list_sources(&self, kind: &str) -> Result<Vec<SourceListing>> {
        self.list_sources_matching(kind, &[], &[], None, SourceSort::default())
    }

    /// [`Self::list_sources`] narrowed the way the browser's list is: only
    /// the samples carrying every one of `tags` and passing every one of
    /// `origins` count, and a source with none of them is left out. `text`
    /// keeps a source whose own name contains it, or that has a sample whose
    /// title or tag does. `sort` orders them.
    pub fn list_sources_matching(
        &self,
        kind: &str,
        tags: &[&str],
        origins: &[&str],
        text: Option<&str>,
        sort: SourceSort,
    ) -> Result<Vec<SourceListing>> {
        let columns: String =
            SOURCE_ROW_COLUMNS.split(", ").map(|column| format!("so.{column}")).collect::<Vec<_>>().join(", ");
        let mut sql = format!(
            "SELECT {columns}, COUNT(DISTINCT s.id) FROM sources so \
             JOIN sample_effective e ON e.source_id = so.id \
             JOIN samples s ON s.id = e.sample_id \
             WHERE so.kind = ?"
        );
        let mut values = vec![kind.to_string()];
        crate::sample_db::append_browser_sample_filter(&mut sql, &mut values, tags, None);
        crate::sample_db::append_origin_filter(&mut sql, &mut values, origins);
        if let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) {
            let pattern = crate::sample_db::sqlite_like_contains_pattern(text);
            sql.push_str(
                " AND (COALESCE(so.title, '') LIKE ? ESCAPE '\\' OR COALESCE(so.creator, '') LIKE ? ESCAPE '\\' \
                 OR COALESCE(s.title, '') LIKE ? ESCAPE '\\' \
                 OR EXISTS (SELECT 1 FROM sample_tags st_text JOIN tags t_text ON t_text.id = st_text.tag_id \
                            WHERE st_text.sample_id = s.id AND t_text.name LIKE ? ESCAPE '\\'))",
            );
            values.extend(std::iter::repeat(pattern).take(4));
        }
        sql.push_str(&format!(" GROUP BY so.id ORDER BY {}", sort.order_by()));
        let mut stmt = self.conn.prepare(&sql)?;
        let listings = stmt
            .query_map(rusqlite::params_from_iter(values.iter()), |row| {
                Ok(SourceListing { source: source_row(row)?, samples: row.get::<_, i64>(11)?.max(0) as usize })
            })?
            .collect();
        listings
    }

    /// How many sources of each kind have samples, records first.
    pub fn source_kinds(&self) -> Result<Vec<(String, usize)>> {
        let mut stmt = self.conn.prepare(
            "SELECT so.kind, COUNT(DISTINCT so.id) FROM sources so \
             JOIN sample_effective e ON e.source_id = so.id GROUP BY so.kind \
             ORDER BY so.kind != 'record', so.kind",
        )?;
        let kinds = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get::<_, i64>(1)?.max(0) as usize)))?
            .collect();
        kinds
    }

    /// A copy of the image `hash` no larger than `size` pixels a side, for a
    /// grid of many: `sample-assets/thumbs/<hash>-<size>.jpg`, made on first
    /// use. Falls back to the image itself when it cannot be scaled.
    pub fn asset_thumbnail_path(&self, hash: &str, size: u32) -> Option<PathBuf> {
        // The thumbnail's name needs nothing from the index, so a grid of
        // covers already made costs one stat each.
        let dir = self.store_path.as_ref()?.parent()?.join(ASSETS_DIR).join("thumbs");
        let thumb = dir.join(format!("{hash}-{size}.jpg"));
        if thumb.is_file() {
            return Some(thumb);
        }
        let original = self.asset_path(hash)?;
        let made = (|| {
            let image = image::ImageReader::open(&original).ok()?.with_guessed_format().ok()?.decode().ok()?;
            std::fs::create_dir_all(&dir).ok()?;
            // Written under a name of this process's own and renamed, so a
            // reader never sees half a file.
            let partial = dir.join(format!("{hash}-{size}.{}.tmp", std::process::id()));
            image
                .thumbnail(size, size)
                .to_rgb8()
                .save_with_format(&partial, image::ImageFormat::Jpeg)
                .ok()?;
            std::fs::rename(&partial, &thumb).ok()
        })();
        Some(if made.is_some() { thumb } else { original })
    }

    /// The file holding the image `hash`, when it is in `sample-assets/`.
    pub fn asset_path(&self, hash: &str) -> Option<PathBuf> {
        let ext: Option<String> = self
            .conn
            .query_row("SELECT ext FROM assets WHERE hash = ?", params![hash], |row| row.get(0))
            .optional()
            .ok()??;
        let dir = self.store_path.as_ref()?.parent()?.join(ASSETS_DIR);
        let path = dir.join(format!("{hash}.{}", ext.as_deref().unwrap_or("jpg")));
        path.is_file().then_some(path)
    }
}
