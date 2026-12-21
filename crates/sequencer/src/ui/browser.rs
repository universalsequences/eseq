use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eseqlisp::vm::Value;

use sequencer::sample_db::{BrowserSampleRow, SampleDb, SampleRow, SampleSort, TagFacet};
use sequencer::app;

use super::current_custom_instrument_name;
use super::values::{build_icon_tree_items, list_value, map_value};

pub(crate) const SAMPLE_BROWSER_MAX_RESULTS: usize = 2000;

#[derive(Clone)]
pub(crate) struct SampleTreeNode {
    label: String,
    label_lower: String,
    path: Option<String>,
    origins: Vec<String>,
    available: bool,
    children: Vec<SampleTreeNode>,
    /// Nested stem leaves `(role, path)` when this sample is a split song.
    /// Kept separate from `children` so the song row preserves its leaf
    /// waveform icon, collection swatch, and activate-parent behavior.
    stems: Vec<(String, String)>,
}

#[derive(Clone)]
pub(crate) struct InstrumentTreeNode {
    label: String,
    name: Option<String>,
    folder: Option<String>,
    /// Marked `"deprecated": true` in its `instrument.json`: pruned from
    /// the tree unless favorited (instrument-versioning spec §Deprecation).
    deprecated: bool,
    children: Vec<InstrumentTreeNode>,
}

#[derive(Clone)]
pub(crate) struct EffectTreeNode {
    label: String,
    name: Option<String>,
    folder: Option<String>,
    children: Vec<EffectTreeNode>,
}

#[derive(Clone)]
pub(crate) struct ScriptTreeNode {
    label: String,
    path: Option<String>,
    children: Vec<ScriptTreeNode>,
}

struct BuiltinInstrumentDescriptor {
    label: &'static str,
    name: &'static str,
    icon: &'static str,
}

const BUILTIN_INSTRUMENTS: &[BuiltinInstrumentDescriptor] = &[
    BuiltinInstrumentDescriptor {
        label: "Sampler",
        name: "sampler",
        icon: "sampler",
    },
    BuiltinInstrumentDescriptor {
        label: "Modulator",
        name: "modulator",
        icon: "sine",
    },
    BuiltinInstrumentDescriptor {
        label: "Drum Rack",
        name: "rack",
        icon: "sampler",
    },
    BuiltinInstrumentDescriptor {
        label: "Instrument Rack",
        name: "layer-rack",
        icon: "sampler",
    },
];

pub(crate) fn build_sample_tree_node(dir: &std::path::Path) -> Vec<SampleTreeNode> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut dirs: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut files: Vec<(String, String)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            dirs.push((name, path));
        } else if let Some(ext) = path.extension() {
            if ext.eq_ignore_ascii_case("wav") {
                files.push((name, path.to_string_lossy().to_string()));
            }
        }
    }
    dirs.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    files.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));

    let mut items = Vec::new();

    for (label, path) in dirs {
        let children = build_sample_tree_node(&path);
        if children.is_empty() {
            continue;
        }
        items.push(SampleTreeNode {
            label_lower: label.to_lowercase(),
            label,
            path: None,
            origins: Vec::new(),
            available: true,
            children,
            stems: Vec::new(),
        });
    }

    for (label, full_path) in files {
        items.push(SampleTreeNode {
            label_lower: label.to_lowercase(),
            label,
            path: Some(full_path),
            origins: Vec::new(),
            available: true,
            children: Vec::new(),
            stems: Vec::new(),
        });
    }

    items
}

fn sample_origin_label(origin: &str) -> &str {
    match origin {
        sequencer::sample_db::REGION_METHOD => "Regions",
        "made/freeze" => "Freezes",
        "made/slice" => "Slices",
        "made/resample" => "Resamples",
        "unsourced/record" => "No record",
        _ if origin.starts_with(sequencer::sample_db::SAMPLE_FILTER_PREFIX) => "Original",
        _ => origin.strip_prefix("pkg:").unwrap_or(origin),
    }
}

/// A source as one line: "Creator — Title", or whichever half it has.
pub(crate) fn source_line(source: &sequencer::sample_db::SourceRow) -> String {
    match (source.creator.as_deref(), source.title.as_deref()) {
        (Some(creator), Some(title)) => format!("{creator} — {title}"),
        (Some(only), None) | (None, Some(only)) => only.to_string(),
        (None, None) => "(untitled)".to_string(),
    }
}

/// A source for Lisp: `:uid :kind :line :meta :image :creator :title :year`.
/// `:meta` is the year and label on one line; `:image` is a file path or nil.
pub(crate) fn source_value(db: &SampleDb, source: &sequencer::sample_db::SourceRow) -> Value {
    let year = source.original_year.or(source.year);
    let meta: Vec<String> =
        year.map(|year| year.to_string()).into_iter().chain(source.label.clone()).collect();
    let text = |value: &Option<String>| value.clone().map(Value::String).unwrap_or(Value::Nil);
    map_value([
        ("uid", Value::String(source.uid.clone())),
        ("kind", Value::String(source.kind.clone())),
        ("line", Value::String(source_line(source))),
        ("meta", Value::String(meta.join(" · "))),
        ("image", asset_value(db, source.image_hash.as_deref())),
        ("creator", text(&source.creator)),
        ("title", text(&source.title)),
        ("year", year.map(|year| Value::Number(year as f64)).unwrap_or(Value::Nil)),
    ])
}

/// Covers are shown small (a preview line, a grid tile), so Lisp is handed
/// the scaled copy: a grid of full-size covers would hold hundreds of
/// megabytes of texture.
const SOURCE_IMAGE_SIZE: u32 = 256;

fn asset_value(db: &SampleDb, hash: Option<&str>) -> Value {
    hash.and_then(|hash| db.asset_thumbnail_path(hash, SOURCE_IMAGE_SIZE))
        .map(|path| Value::String(path.to_string_lossy().into_owned()))
        .unwrap_or(Value::Nil)
}

/// What a sample is from, for its preview: `:sources` (one per kind, records
/// first) and `:capture` (`:uid :medium :title :uploader :url :at :image`;
/// `:at` is the position in the video as "m:ss" when known), or nil when it
/// is from nothing known.
pub(crate) fn sample_sources_value(db: &SampleDb, hash: &str) -> rusqlite::Result<Value> {
    let found = db.provenance_for(hash)?;
    if found.is_empty() {
        return Ok(Value::Nil);
    }
    let text = |value: &Option<String>| value.clone().map(Value::String).unwrap_or(Value::Nil);
    let capture = found.capture.as_ref().map_or(Value::Nil, |capture| {
        let seconds = found.capture_start_ms.map(|ms| ms / 1000);
        // A YouTube link opens at the moment the sample was taken.
        let url = match (&capture.url, seconds) {
            (Some(url), Some(seconds)) if capture.medium == "youtube" => {
                Some(format!("{url}{}t={seconds}s", if url.contains('?') { '&' } else { '?' }))
            }
            (url, _) => url.clone(),
        };
        map_value([
            ("uid", Value::String(capture.uid.clone())),
            ("medium", Value::String(capture.medium.clone())),
            ("title", text(&capture.title)),
            ("uploader", text(&capture.uploader)),
            ("url", text(&url)),
            (
                "at",
                seconds.map_or(Value::Nil, |seconds| Value::String(format!("{}:{:02}", seconds / 60, seconds % 60))),
            ),
            ("image", asset_value(db, capture.thumb_hash.as_deref())),
        ])
    });
    Ok(map_value([
        ("sources", list_value(found.sources.iter().map(|source| source_value(db, source)))),
        ("capture", capture),
    ]))
}

/// The record or video a `source/<uid>` or `capture/<uid>` filter names, for
/// the header over its samples: `:line :meta :image`. nil for another filter.
pub(crate) fn filter_source_value(db: &SampleDb, filter: &str) -> rusqlite::Result<Value> {
    if let Some(uid) = filter.strip_prefix(sequencer::sample_db::SOURCE_FILTER_PREFIX) {
        return Ok(db.source(uid)?.map_or(Value::Nil, |source| source_value(db, &source)));
    }
    if let Some(uid) = filter.strip_prefix(sequencer::sample_db::CAPTURE_FILTER_PREFIX) {
        return Ok(db.capture(uid)?.map_or(Value::Nil, |capture| {
            let medium = if capture.medium == "youtube" { "YouTube".to_string() } else { capture.medium.clone() };
            let meta = match &capture.uploader {
                Some(uploader) => format!("{medium} · {uploader}"),
                None => medium,
            };
            map_value([
                ("uid", Value::String(capture.uid.clone())),
                ("kind", Value::String("capture".to_string())),
                ("line", Value::String(capture.title.clone().unwrap_or_else(|| "(untitled)".to_string()))),
                ("meta", Value::String(meta)),
                ("image", asset_value(db, capture.thumb_hash.as_deref())),
            ])
        }));
    }
    Ok(Value::Nil)
}

/// The kinds of source that have samples: `:kind :label :count`.
pub(crate) fn source_kinds_value(db: &SampleDb) -> rusqlite::Result<Value> {
    Ok(list_value(db.source_kinds()?.into_iter().map(|(kind, count)| {
        let label = match kind.as_str() {
            "record" => "Records".to_string(),
            "gear" => "Gear".to_string(),
            // "Packs" already names the user's own lists in this tab.
            "pack" => "Sample packs".to_string(),
            other => other.to_string(),
        };
        map_value([
            ("kind", Value::String(kind)),
            ("label", Value::String(label)),
            ("count", Value::Number(count as f64)),
        ])
    })))
}

/// The sources of a kind for the cover grid, each with its `:count`,
/// narrowed by the same search text, tags and filters as the sample list.
pub(crate) fn source_listing_value(
    db: &SampleDb,
    kind: &str,
    query: &str,
    tags: &[&str],
    origins: &[&str],
    sort: sequencer::sample_db::SourceSort,
) -> rusqlite::Result<Value> {
    let listings = db.list_sources_matching(kind, tags, origins, Some(query), sort)?;
    Ok(list_value(listings.iter().map(|listing| {
        let Value::Map(mut source) = source_value(db, &listing.source) else {
            unreachable!("source_value builds a map");
        };
        source.insert(
            "count".to_string(),
            std::rc::Rc::new(std::cell::RefCell::new(Value::Number(listing.samples as f64))),
        );
        Value::Map(source)
    })))
}

/// The shipped library and the user's own imports are one list in the
/// browser: neither is offered as a source filter.
fn sample_origin_is_a_source(origin: &str) -> bool {
    !matches!(origin, "user" | "factory" | sequencer::package_samples::FACTORY_SAMPLES_ORIGIN)
}

fn current_track_palette_rgb() -> Vec<[f32; 3]> {
    sequencer::track_color::TRACK_COLOR_PALETTE
        .iter()
        .map(|color| crate::state_values::themed_track_rgb([color.r, color.g, color.b]))
        .collect()
}

fn sample_color_rgb_value(palette: &[[f32; 3]], color: u8) -> Option<Value> {
    let [r, g, b] = *palette.get(usize::from(color))?;
    Some(eseqlisp::vm::tagged_list(
        "rgb",
        vec![Value::Number(r as f64), Value::Number(g as f64), Value::Number(b as f64)],
    ))
}

pub(crate) fn sample_tree_nodes_to_value(items: &[SampleTreeNode]) -> Value {
    sample_tree_nodes_to_value_with_colors(items, &[], |_| None, |_| None)
}

fn sample_tree_nodes_to_value_with_colors<'a>(
    items: &[SampleTreeNode],
    palette: &[[f32; 3]],
    color_for_path: impl Fn(&str) -> Option<u8> + Copy,
    job_detail_for_path: impl Fn(&str) -> Option<&'a str> + Copy,
) -> Value {
    Value::List(
        items
            .iter()
            .map(|item| {
                let mut map = std::collections::HashMap::new();
                map.insert(
                    "label".to_string(),
                    Rc::new(RefCell::new(Value::String(item.label.clone()))),
                );
                let collection = item
                    .children
                    .is_empty()
                    .then(|| item.path.as_deref().and_then(color_for_path))
                    .flatten();
                let swatch = collection.and_then(|color| sample_color_rgb_value(palette, color));
                if let Some(swatch) = swatch {
                    map.insert("swatch".to_string(), Rc::new(RefCell::new(swatch)));
                } else {
                    // Category groups read as folders; sample leaves get the
                    // waveform glyph so search results are not bare text.
                    let icon = if item.children.is_empty() { "waveform" } else { "folder" };
                    map.insert(
                        "icon".to_string(),
                        Rc::new(RefCell::new(Value::Keyword(icon.to_string()))),
                    );
                }
                if item.children.is_empty() {
                    map.insert(
                        "collection".to_string(),
                        Rc::new(RefCell::new(Value::Number(collection.map_or(-1.0, f64::from)))),
                    );
                }
                if !item.children.is_empty() {
                    map.insert(
                        "children".to_string(),
                        Rc::new(RefCell::new(sample_tree_nodes_to_value_with_colors(
                            &item.children,
                            palette,
                            color_for_path,
                            job_detail_for_path,
                        ))),
                    );
                } else if !item.stems.is_empty() {
                    let stem_children = list_value(item.stems.iter().map(|(role, path)| {
                        map_value([
                            ("label", Value::String(role.clone())),
                            ("path", Value::String(path.clone())),
                            ("role", Value::String(role.clone())),
                            ("icon", Value::Keyword("waveform".into())),
                        ])
                    }));
                    map.insert("children".to_string(), Rc::new(RefCell::new(stem_children)));
                    map.insert("activate-parent".to_string(), Rc::new(RefCell::new(Value::Bool(true))));
                    map.insert("auto-expand".to_string(), Rc::new(RefCell::new(Value::Bool(false))));
                    map.insert(
                        "tags".to_string(),
                        Rc::new(RefCell::new(list_value([Value::String("stems".to_string())]))),
                    );
                }
                if let Some(job_detail) = item.path.as_deref().and_then(job_detail_for_path) {
                    map.insert(
                        "detail".to_string(),
                        Rc::new(RefCell::new(Value::String(job_detail.to_string()))),
                    );
                } else if !item.available {
                    map.insert(
                        "detail".to_string(),
                        Rc::new(RefCell::new(Value::String("Unavailable".to_string()))),
                    );
                }
                if !item.origins.is_empty() {
                    map.insert(
                        "origins".to_string(),
                        Rc::new(RefCell::new(list_value(
                            item.origins.iter().cloned().map(Value::String),
                        ))),
                    );
                }
                if let Some(path) = &item.path {
                    map.insert(
                        "path".to_string(),
                        Rc::new(RefCell::new(Value::String(path.clone()))),
                    );
                }
                Rc::new(RefCell::new(Value::Map(map)))
            })
            .collect(),
    )
}

fn sample_path_hash(path: &str) -> Option<&str> {
    Path::new(path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| sequencer::sample_db::is_content_hash(stem))
}

fn sample_path_exists(db: &SampleDb, path: &str) -> bool {
    if let Some(hash) = sample_path_hash(path) {
        if db.contains_sample(hash).unwrap_or(false) {
            return true;
        }
    }
    sequencer::app_paths::resolve_sample_ref(Path::new(path)).exists()
}

fn collection_sample_colors_from(db: &SampleDb, entries: &[(String, u8)]) -> Vec<u8> {
    let mut colors: Vec<u8> = entries
        .iter()
        .filter(|(path, _)| sample_path_exists(db, path))
        .map(|(_, color)| *color)
        .collect();
    colors.sort_unstable();
    colors.dedup();
    colors
}

/// Track-palette color indices that hold at least one collected sample.
pub(crate) fn collection_sample_colors(db: &SampleDb) -> Vec<u8> {
    let entries = super::collections::entries_with_prefix("sample:");
    collection_sample_colors_from(db, &entries)
}

fn collection_sample_nodes_from(
    db: &SampleDb,
    paths: &[String],
    query: &str,
) -> Vec<SampleTreeNode> {
    let query_lower = query.trim().to_lowercase();
    let mut nodes: Vec<SampleTreeNode> = paths
        .iter()
        .filter_map(|path| {
            let (label, available) = if let Some(hash) = sample_path_hash(path) {
                if !db.contains_sample(hash).unwrap_or(false) {
                    return None;
                }
                let label = db
                    .title_for_hash(hash)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| hash.to_string());
                let available = sequencer::app_paths::resolve_sample_ref(Path::new(path)).exists();
                (label, available)
            } else {
                let resolved = sequencer::app_paths::resolve_sample_ref(Path::new(path));
                if !resolved.exists() {
                    return None;
                }
                let label = Path::new(path)
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .filter(|stem| !stem.is_empty())
                    .unwrap_or(path)
                    .to_string();
                (label, true)
            };
            let label_lower = label.to_lowercase();
            if !query_lower.is_empty() && !label_lower.contains(&query_lower) {
                return None;
            }
            Some(SampleTreeNode {
                label,
                label_lower,
                path: Some(path.clone()),
                origins: Vec::new(),
                available,
                children: Vec::new(),
                stems: Vec::new(),
            })
        })
        .collect();
    nodes.sort_by(|a, b| a.label_lower.cmp(&b.label_lower).then_with(|| a.path.cmp(&b.path)));
    nodes
}

/// Samples assigned to colored collection `color`, filtered by `query`,
/// keeping their waveform icons (the collection tab itself carries the color).
pub(crate) fn collection_sample_nodes(db: &SampleDb, color: u8, query: &str) -> Vec<SampleTreeNode> {
    let paths = super::collections::keys_for_prefix_and_color("sample:", color);
    collection_sample_nodes_from(db, &paths, query)
}

pub(crate) fn build_sample_tree_nodes_from_db(
    db: &SampleDb,
    query: &str,
    include_tags: &[&str],
    exclude_tags: &[&str],
) -> rusqlite::Result<Vec<SampleTreeNode>> {
    let query = query.trim();
    let rows = db.query(
        include_tags,
        exclude_tags,
        (!query.is_empty()).then_some(query),
        false,
        &[],
    )?;
    let grouped = query.is_empty() && include_tags.is_empty() && exclude_tags.is_empty();
    Ok(sample_rows_to_tree_nodes(rows, grouped))
}

pub(crate) fn build_sample_tree_value_from_db(
    db: &SampleDb,
    query: &str,
    include_tags: &[&str],
    exclude_tags: &[&str],
) -> rusqlite::Result<Value> {
    let nodes = build_sample_tree_nodes_from_db(db, query, include_tags, exclude_tags)?;
    Ok(sample_tree_nodes_to_value(&nodes))
}

pub(crate) fn build_sample_browser_value_from_db(
    db: &SampleDb,
    query: &str,
    selected_tags: &[&str],
) -> rusqlite::Result<Value> {
    build_sample_browser_value_with_origins_from_db(db, query, selected_tags, &[])
}

#[cfg(test)]
fn build_sorted_sample_browser_value_from_db(
    db: &SampleDb,
    query: &str,
    selected_tags: &[&str],
    sort: SampleSort,
) -> rusqlite::Result<Value> {
    query_sample_browser(db, query, selected_tags, &[], sort).map(SampleBrowserData::into_value)
}

pub(crate) fn build_sample_browser_value_with_origins_from_db(
    db: &SampleDb,
    query: &str,
    selected_tags: &[&str],
    selected_origins: &[&str],
) -> rusqlite::Result<Value> {
    query_sample_browser(db, query, selected_tags, selected_origins, SampleSort::default())
        .map(SampleBrowserData::into_value)
}

// Only owned, Send data crosses the worker boundary. Lisp Values contain
// mutable Rc cells and must be created and retained on the UI thread.
struct SampleBrowserData {
    tags: Vec<TagFacet>,
    origins: Vec<TagFacet>,
    /// Packs, named by their `pack/<name>` origin filter.
    packs: Vec<TagFacet>,
    /// Counts for the Samples browser Type categories (`Sample`, `Slices`,
    /// `Resamples`); saved sampler regions count as slices.
    categories: sequencer::sample_db::SampleCategoryCounts,
    items: Vec<SampleTreeNode>,
    /// Chip labels for the origins whose name is a wire id (a selected
    /// `source/…` or `capture/…` filter): the source's or capture's title.
    origin_labels: HashMap<String, String>,
}

impl SampleBrowserData {
    fn to_value(&self, palette: &[[f32; 3]], stem_jobs: &HashMap<String, String>) -> Value {
        let categories = vec![
            map_value([
                ("name", Value::String("library".into())),
                ("label", Value::String("Sample".into())),
                ("count", Value::Number(self.categories.library as f64)),
            ]),
            map_value([
                ("name", Value::String(format!("{}{}", sequencer::sample_db::MADE_FILTER_PREFIX, sequencer::sample_db::SLICE_METHOD))),
                ("label", Value::String("Slices".into())),
                ("count", Value::Number(self.categories.slices as f64)),
            ]),
            map_value([
                ("name", Value::String(format!("{}{}", sequencer::sample_db::MADE_FILTER_PREFIX, sequencer::sample_db::RESAMPLE_METHOD))),
                ("label", Value::String("Resamples".into())),
                ("count", Value::Number(self.categories.resamples as f64)),
            ]),
        ];
        map_value([
            ("tags", tag_facets_to_value(&self.tags)),
            ("origins", list_value(self.origins.iter().map(|origin| map_value([
                ("name", Value::String(origin.name.clone())),
                ("label", Value::String(
                    self.origin_labels
                        .get(&origin.name)
                        .cloned()
                        .unwrap_or_else(|| sample_origin_label(&origin.name).to_string()),
                )),
                ("count", Value::Number(origin.count as f64)),
                ("selected", Value::Bool(origin.selected)),
            ])))),
            ("packs", list_value(self.packs.iter().map(|pack| map_value([
                ("name", Value::String(pack.name.clone())),
                ("label", Value::String(
                    pack.name.strip_prefix(sequencer::sample_db::PACK_FILTER_PREFIX)
                        .unwrap_or(&pack.name).to_string(),
                )),
                ("count", Value::Number(pack.count as f64)),
                ("selected", Value::Bool(pack.selected)),
            ])))),
            ("categories", list_value(categories)),
            (
                "items",
                sample_tree_nodes_to_value_with_colors(
                    &self.items,
                    palette,
                    |path| super::collections::color_of(&format!("sample:{path}")),
                    |path| stem_jobs.get(path).map(String::as_str),
                ),
            ),
            ("loading", Value::Bool(false)),
        ])
    }

    fn into_value(self) -> Value {
        let palette = current_track_palette_rgb();
        let (_, stem_jobs) = live_stem_job_details();
        self.to_value(&palette, &stem_jobs)
    }
}

fn live_stem_job_details() -> (u64, HashMap<String, String>) {
    let Some(host) = sequencer::stem_jobs::try_host() else {
        return (0, HashMap::new());
    };
    let generation = host.generation();
    let mut details = HashMap::new();
    for job in host.jobs() {
        let text = match job.state.status {
            sequencer::stem_jobs::JobStatus::Running => {
                format!("splitting {}%", (job.state.progress.clamp(0.0, 1.0) * 100.0).round() as i64)
            }
            sequencer::stem_jobs::JobStatus::Queued => "queued for stems".to_string(),
            sequencer::stem_jobs::JobStatus::Failed => "stems failed".to_string(),
            sequencer::stem_jobs::JobStatus::Done => continue,
        };
        details.insert(format!("samples/{}.wav", job.request.song), text);
    }
    (generation, details)
}

fn query_sample_browser(
    db: &SampleDb,
    query: &str,
    selected_tags: &[&str],
    selected_origins: &[&str],
    sort: SampleSort,
) -> rusqlite::Result<SampleBrowserData> {
    let query = query.trim();
    let has_active_filter = !query.is_empty()
        || selected_tags.iter().any(|tag| !tag.trim().is_empty())
        || selected_origins.iter().any(|origin| !origin.trim().is_empty());
    let tags = if has_active_filter {
        db.adjacent_tags_with_origins(
            selected_tags,
            selected_origins,
            (!query.is_empty()).then_some(query),
            32,
        )?
    } else {
        default_sample_tag_facets(db, 16)?
    };
    // Unfiltered, the list is the whole library (up to the cap) in the
    // chosen order, so "newest first" answers "what did I just import".
    let rows = db.query_browser_rows_sorted(
        selected_tags,
        selected_origins,
        (!query.is_empty()).then_some(query),
        SAMPLE_BROWSER_MAX_RESULTS,
        sort,
    )?;
    let mut items = browser_rows_to_flat_nodes(rows, sort);
    let song_stems = db.all_current_song_stems()?;
    if !song_stems.is_empty() {
        for item in &mut items {
            if let Some(stems) = item
                .path
                .as_deref()
                .and_then(sample_path_hash)
                .and_then(|hash| song_stems.get(hash))
            {
                item.stems = stems
                    .iter()
                    .map(|stem| (stem.role.clone(), format!("samples/{}.wav", stem.hash)))
                    .collect();
            }
        }
    }
    let selected_origin_names: HashSet<_> = selected_origins
        .iter()
        .map(|origin| origin.to_lowercase())
        .collect();
    let mut origins = db.list_origins()?;
    origins.retain(|origin| sample_origin_is_a_source(&origin.name));
    for origin in &mut origins {
        origin.selected = selected_origin_names.contains(&origin.name.to_lowercase());
    }
    // A one-sample filter (a region's "from" jump) is not a facet of the
    // library; list it while selected so it shows as a chip to remove.
    origins.extend(selected_origins.iter()
        .filter(|origin| origin.starts_with(sequencer::sample_db::SAMPLE_FILTER_PREFIX))
        .map(|origin| TagFacet { name: origin.to_string(), count: 1, selected: true }));
    // Likewise a source or capture filter (set from the preview line or a cover):
    // a chip named for the record or video, there to be removed.
    let mut origin_labels = HashMap::new();
    for origin in selected_origins {
        let label = if let Some(uid) = origin.strip_prefix(sequencer::sample_db::SOURCE_FILTER_PREFIX) {
            db.source(uid)?.map(|source| source_line(&source))
        } else if let Some(uid) = origin.strip_prefix(sequencer::sample_db::CAPTURE_FILTER_PREFIX) {
            db.capture(uid)?.map(|capture| capture.title.unwrap_or_else(|| "(untitled)".to_string()))
        } else if origin.starts_with(sequencer::sample_db::UNSOURCED_FILTER_PREFIX) {
            Some(sample_origin_label(origin).to_string())
        } else {
            continue;
        };
        origin_labels.insert(origin.to_string(), label.unwrap_or_else(|| "(unknown source)".to_string()));
        origins.push(TagFacet { name: origin.to_string(), count: items.len(), selected: true });
    }
    let packs = db
        .packs()?
        .into_iter()
        .map(|pack| {
            let name = format!("{}{}", sequencer::sample_db::PACK_FILTER_PREFIX, pack.name);
            let selected = selected_origin_names.contains(&name.to_lowercase());
            TagFacet { name, count: pack.samples.len(), selected }
        })
        .collect();
    let categories = db.category_counts()?;
    Ok(SampleBrowserData { tags, origins, packs, categories, items, origin_labels })
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SampleBrowserRequest {
    query: String,
    selected_tags: Vec<String>,
    selected_origins: Vec<String>,
    sort: SampleSort,
}

impl SampleBrowserRequest {
    fn new(query: &str, selected_tags: &[&str], selected_origins: &[&str], sort: SampleSort) -> Self {
        Self {
            sort,
            query: query.trim().to_string(),
            selected_tags: selected_tags
                .iter()
                .map(|tag| tag.trim().to_string())
                .filter(|tag| !tag.is_empty())
                .collect(),
            selected_origins: selected_origins
                .iter()
                .map(|origin| origin.trim().to_string())
                .filter(|origin| !origin.is_empty())
                .collect(),
        }
    }

    fn selected_tag_refs(&self) -> Vec<&str> {
        self.selected_tags.iter().map(String::as_str).collect()
    }

    fn selected_origin_refs(&self) -> Vec<&str> {
        self.selected_origins.iter().map(String::as_str).collect()
    }
}

pub(crate) struct DebouncedSampleBrowser {
    debounce: Duration,
    last_requested: Option<SampleBrowserRequest>,
    last_stem_library_version: u64,
    generation: u64,
    pending: bool,
    has_loaded: bool,
    cached_data: Option<SampleBrowserData>,
    cached_collections_epoch: u64,
    cached_stem_jobs_generation: u64,
    cached_palette: Vec<[f32; 3]>,
    cached_value: Value,
    waker: Arc<Mutex<Option<eseqlisp::backend::EventLoopWaker>>>,
    requests: Sender<SampleBrowserWork>,
    results: Receiver<(u64, Result<SampleBrowserData, String>)>,
}

struct SampleBrowserWork {
    generation: u64,
    request: SampleBrowserRequest,
    ready_at: Instant,
}

/// Sample packs as a folder tree (one folder per pack, with its member samples
/// as waveform leaves carrying collection color swatches), filtered by `query`.
pub(crate) fn build_sample_pack_tree_value(db: &SampleDb, query: &str) -> rusqlite::Result<Value> {
    let query_lower = query.trim().to_lowercase();
    let palette = current_track_palette_rgb();
    let packs = db.pack_browser_rows()?;
    let mut folders = Vec::with_capacity(packs.len());
    for (name, rows) in packs {
        let mut children = browser_rows_to_flat_nodes(rows, SampleSort::NameAscending);
        children.truncate(SAMPLE_BROWSER_MAX_RESULTS);
        if !query_lower.is_empty() && !name.to_lowercase().contains(&query_lower) {
            children.retain(|node| node.label_lower.contains(&query_lower));
            if children.is_empty() {
                continue;
            }
        }
        let child_values = sample_tree_nodes_to_value_with_colors(
            &children,
            &palette,
            |path| super::collections::color_of(&format!("sample:{path}")),
            |_| None,
        );
        folders.push(map_value([
            ("kind", Value::String("pack".into())),
            ("label", Value::String(name.clone())),
            ("folder", Value::String(name)),
            ("icon", Value::Keyword("folder".into())),
            ("children", child_values),
        ]));
    }
    Ok(list_value(folders))
}

pub(crate) fn register_sample_browser_native(
    runtime: &mut eseqlisp::Runtime,
    browser: Rc<RefCell<DebouncedSampleBrowser>>,
) {
    runtime.register_reactive("SAMPLE_BROWSER", vec![("generation", Value::Number(0.0))], false);
    runtime.register_native("seq-sample-browser", move |args, ctx| {
        if args.is_empty() {
            ctx.track_reactive_read("SAMPLE_BROWSER", "generation");
            return Ok(browser.borrow_mut().current_value());
        }
        if matches!(args.first(), Some(Value::Keyword(k)) if k == "request") {
            let query = match args.get(1) { Some(Value::String(s)) => s.as_str(), _ => "" };
            let tags = super::natives::value_string_list(args.get(2));
            let origins = super::natives::value_string_list(args.get(3));
            let sort = match args.get(4) {
                Some(Value::String(sort)) => SampleSort::parse(sort),
                _ => SampleSort::default(),
            };
            browser.borrow_mut().submit_request(
                query,
                &tags.iter().map(String::as_str).collect::<Vec<_>>(),
                &origins.iter().map(String::as_str).collect::<Vec<_>>(),
                sort,
                Instant::now(),
            )?;
            return Ok(Value::Nil);
        }
        ctx.track_reactive_read("SAMPLE_BROWSER", "generation");
        let query = match args.first() { Some(Value::String(s)) => s.as_str(), _ => "" };
        let tags = super::natives::value_string_list(args.get(1));
        let origins = super::natives::value_string_list(args.get(2));
        let sort = match args.get(3) {
            Some(Value::String(sort)) => SampleSort::parse(sort),
            _ => SampleSort::default(),
        };
        browser.borrow_mut().query_sorted(
            query,
            &tags.iter().map(String::as_str).collect::<Vec<_>>(),
            &origins.iter().map(String::as_str).collect::<Vec<_>>(),
            sort,
        )
    });
}

fn notify_sample_browser_generation(editor: &mut eseqlisp::Editor, generation: u64) {
    // Notify every reader, including the embedded learning-target browser.
    // A direct refresh of *samples* alone would leave other consumers stale.
    let runtime = editor.runtime_mut();
    runtime.set_reactive("SAMPLE_BROWSER", "generation", Value::Number(generation as f64));
    runtime.run_reactive_cycle();
    editor.refresh_runtime_side_effects();
    editor.mark_needs_redraw();
}

pub(crate) fn publish_sample_browser_results(
    editor: &mut eseqlisp::Editor,
    browser: &RefCell<DebouncedSampleBrowser>,
) -> Result<bool, String> {
    let generation = {
        let mut browser = browser.borrow_mut();
        if !browser.poll_ready()? { return Ok(false); }
        browser.generation
    };
    notify_sample_browser_generation(editor, generation);
    Ok(true)
}

/// Wait up to `timeout` for the initial startup query to land so Frame 1
/// renders the populated sample browser instead of an empty placeholder.
pub(crate) fn settle_initial_sample_browser(
    editor: &mut eseqlisp::Editor,
    browser: &RefCell<DebouncedSampleBrowser>,
    timeout: Duration,
) -> Result<bool, String> {
    let generation = {
        let mut browser = browser.borrow_mut();
        if !browser.wait_initial_ready(timeout)? { return Ok(false); }
        browser.generation
    };
    notify_sample_browser_generation(editor, generation);
    Ok(true)
}

impl DebouncedSampleBrowser {
    pub(crate) fn new(db: SampleDb, debounce: Duration) -> Self {
        Self::with_query(debounce, move |request| {
            query_sample_browser(
                &db, &request.query, &request.selected_tag_refs(), &request.selected_origin_refs(),
                request.sort,
            ).map_err(|error| error.to_string())
        })
    }

    fn with_query(
        debounce: Duration,
        mut query: impl FnMut(&SampleBrowserRequest) -> Result<SampleBrowserData, String> + Send + 'static,
    ) -> Self {
        let (requests, receiver) = mpsc::channel::<SampleBrowserWork>();
        let (sender, results) = mpsc::channel();
        let waker: Arc<Mutex<Option<eseqlisp::backend::EventLoopWaker>>> = Arc::new(Mutex::new(None));
        let worker_waker = Arc::clone(&waker);
        std::thread::Builder::new().name("sample-browser".to_string()).spawn(move || {
            while let Ok(mut work) = receiver.recv() {
                // Coalesce edits before starting SQL. Edits arriving during a
                // query replace its result by generation on the UI thread.
                loop {
                    match receiver.recv_timeout(work.ready_at.saturating_duration_since(Instant::now())) {
                        Ok(newer) => work = newer,
                        Err(mpsc::RecvTimeoutError::Timeout) => break,
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                let result = query(&work.request);
                if sender.send((work.generation, result)).is_err() { return; }
                if let Some(waker) = worker_waker.lock().unwrap().as_ref() {
                    waker.wake();
                }
            }
        }).expect("start sample browser query worker");
        Self {
            debounce,
            last_requested: None,
            last_stem_library_version: crate::sample_import_ui::stems::stem_library_version(),
            generation: 0,
            pending: false,
            has_loaded: false,
            cached_data: None,
            cached_collections_epoch: 0,
            cached_stem_jobs_generation: 0,
            cached_palette: Vec::new(),
            cached_value: empty_sample_browser_value(),
            waker,
            requests,
            results,
        }
    }

    /// Enqueue the default unfiltered listing immediately so the worker runs
    /// in parallel with Lisp UI and renderer startup.
    pub(crate) fn prefetch_default(&mut self) {
        let _ = self.query_at("", &[], &[], SampleSort::default(), Instant::now());
    }

    /// Wake the host event loop the instant a background query completes
    /// instead of waiting for the next idle poll tick.
    pub(crate) fn set_waker(&self, waker: Option<eseqlisp::backend::EventLoopWaker>) {
        *self.waker.lock().unwrap() = waker;
    }

    pub(crate) fn query(&mut self, query: &str, selected_tags: &[&str]) -> Result<Value, String> {
        self.query_with_origins(query, selected_tags, &[])
    }

    pub(crate) fn query_with_origins(
        &mut self,
        query: &str,
        selected_tags: &[&str],
        selected_origins: &[&str],
    ) -> Result<Value, String> {
        self.query_sorted(query, selected_tags, selected_origins, SampleSort::default())
    }

    pub(crate) fn query_sorted(
        &mut self,
        query: &str,
        selected_tags: &[&str],
        selected_origins: &[&str],
        sort: SampleSort,
    ) -> Result<Value, String> {
        self.query_at(query, selected_tags, selected_origins, sort, Instant::now())
    }

    fn store_data(&mut self, data: SampleBrowserData) {
        let epoch = super::collections::epoch();
        let palette = current_track_palette_rgb();
        let (stem_jobs_gen, stem_jobs) = live_stem_job_details();
        self.cached_value = data.to_value(&palette, &stem_jobs);
        self.cached_collections_epoch = epoch;
        self.cached_stem_jobs_generation = stem_jobs_gen;
        self.cached_palette = palette;
        self.cached_data = Some(data);
        self.has_loaded = true;
    }

    fn refresh_cached_collections(&mut self) {
        let Some(data) = self.cached_data.as_ref() else {
            return;
        };
        let epoch = super::collections::epoch();
        let palette = current_track_palette_rgb();
        let stem_jobs_gen = sequencer::stem_jobs::try_host().map_or(0, |host| host.generation());
        if epoch != self.cached_collections_epoch
            || palette != self.cached_palette
            || stem_jobs_gen != self.cached_stem_jobs_generation
        {
            let (gen, stem_jobs) = live_stem_job_details();
            self.cached_value = data.to_value(&palette, &stem_jobs);
            self.cached_collections_epoch = epoch;
            self.cached_stem_jobs_generation = gen;
            self.cached_palette = palette;
        }
    }

    pub(crate) fn poll_ready(&mut self) -> Result<bool, String> {
        loop {
            match self.results.try_recv() {
                Ok((generation, result)) if generation == self.generation => {
                    self.pending = false;
                    self.store_data(result?);
                    return Ok(true);
                }
                Ok(_) => continue,
                Err(mpsc::TryRecvError::Empty) => return Ok(false),
                Err(mpsc::TryRecvError::Disconnected) => {
                    let pending = std::mem::replace(&mut self.pending, false);
                    return if pending { Err("sample browser worker stopped".to_string()) } else { Ok(false) };
                }
            }
        }
    }

    pub(crate) fn wait_initial_ready(&mut self, timeout: Duration) -> Result<bool, String> {
        if self.has_loaded || !self.pending {
            return Ok(false);
        }
        if self.poll_ready()? {
            return Ok(true);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(false);
            }
            match self.results.recv_timeout(remaining) {
                Ok((generation, result)) if generation == self.generation => {
                    self.pending = false;
                    self.store_data(result?);
                    return Ok(true);
                }
                Ok(_) => continue,
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(false),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.pending = false;
                    return Err("sample browser worker stopped".to_string());
                }
            }
        }
    }

    pub(crate) fn is_pending(&self) -> bool { self.pending }

    pub(crate) fn current_value(&mut self) -> Value {
        if self.last_requested.is_none() {
            self.prefetch_default();
        }
        self.refresh_cached_collections();
        self.cached_value.clone()
    }

    pub(crate) fn submit_request(
        &mut self,
        query: &str,
        selected_tags: &[&str],
        selected_origins: &[&str],
        sort: SampleSort,
        now: Instant,
    ) -> Result<(), String> {
        let request = SampleBrowserRequest::new(query, selected_tags, selected_origins, sort);
        let stem_library_version = crate::sample_import_ui::stems::stem_library_version();
        if self.last_requested.as_ref() != Some(&request)
            || self.last_stem_library_version != stem_library_version
        {
            let text_edit = self.last_stem_library_version == stem_library_version
                && self.last_requested.as_ref().is_some_and(|previous| {
                    previous.query != request.query && !request.query.is_empty()
                });
            self.generation += 1;
            self.requests.send(SampleBrowserWork {
                generation: self.generation,
                ready_at: now + if text_edit { self.debounce } else { Duration::ZERO },
                request: request.clone(),
            }).map_err(|_| "sample browser worker stopped".to_string())?;
            self.last_requested = Some(request);
            self.last_stem_library_version = stem_library_version;
            self.pending = true;
        }
        Ok(())
    }

    fn query_at(
        &mut self,
        query: &str,
        selected_tags: &[&str],
        selected_origins: &[&str],
        sort: SampleSort,
        now: Instant,
    ) -> Result<Value, String> {
        self.submit_request(query, selected_tags, selected_origins, sort, now)?;
        Ok(self.current_value())
    }
}

fn empty_sample_browser_value() -> Value {
    map_value([
        ("tags", Value::List(vec![])),
        ("origins", Value::List(vec![])),
        ("packs", Value::List(vec![])),
        ("categories", Value::List(vec![])),
        ("items", Value::List(vec![])),
        ("loading", Value::Bool(true)),
    ])
}

fn default_sample_tag_facets(db: &SampleDb, max_tags: usize) -> rusqlite::Result<Vec<TagFacet>> {
    // Fast path: fetch counts only for the curated default tags using the
    // `tags(name)` index. Only scan the full tag table if fewer than `max_tags`
    // default tags exist in the library.
    let curated = db.tag_facets_for_names(DEFAULT_SAMPLE_BROWSER_TAGS)?;
    let mut by_name: HashMap<String, TagFacet> = curated
        .into_iter()
        .map(|facet| (facet.name.to_lowercase(), facet))
        .collect();
    let mut tags = Vec::new();
    for name in DEFAULT_SAMPLE_BROWSER_TAGS {
        if let Some(facet) = by_name.remove(*name) {
            tags.push(facet);
        }
        if tags.len() >= max_tags {
            return Ok(tags);
        }
    }
    let global = db.adjacent_tags(&[], None, 256)?;
    for facet in global {
        if tags
            .iter()
            .any(|tag| tag.name.eq_ignore_ascii_case(&facet.name))
        {
            continue;
        }
        tags.push(facet);
        if tags.len() >= max_tags {
            break;
        }
    }
    Ok(tags)
}

fn tag_facets_to_value(tags: &[TagFacet]) -> Value {
    list_value(tags.iter().map(|tag| {
        map_value([
            ("name", Value::String(tag.name.clone())),
            ("count", Value::Number(tag.count as f64)),
            ("selected", Value::Bool(tag.selected)),
        ])
    }))
}

const DEFAULT_SAMPLE_BROWSER_TAGS: &[&str] = &[
    "kick", "snare", "clap", "hat", "hi-hat", "break", "breaks", "bass", "keys", "synth", "pad",
    "vocals", "fx", "808", "909", "misc",
];

/// The browser's flat list. Rows arrive in `sort` order from SQL; by name
/// they are ordered again on the cleaned display title, which is what shows.
fn browser_rows_to_flat_nodes(rows: Vec<BrowserSampleRow>, sort: SampleSort) -> Vec<SampleTreeNode> {
    let mut nodes: Vec<SampleTreeNode> = rows
        .into_iter()
        .map(|row| {
            let label = row
                .title
                .as_deref()
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .unwrap_or(&row.hash)
                .to_string();
            SampleTreeNode {
                label_lower: label.to_lowercase(),
                label,
                path: Some(format!("samples/{}.wav", row.hash)),
                origins: row.origins,
                available: row.available,
                children: Vec::new(),
                stems: Vec::new(),
            }
        })
        .collect();
    if sort.by_name() {
        nodes.sort_by(|a, b| {
            a.label_lower
                .cmp(&b.label_lower)
                .then_with(|| a.path.cmp(&b.path))
        });
        if sort == SampleSort::NameDescending {
            nodes.reverse();
        }
    }
    nodes
}

fn sample_row_to_leaf(row: SampleRow) -> (String, SampleTreeNode) {
    let label = row
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or(&row.hash)
        .to_string();
    let category = primary_category(&row.tags);
    let node = SampleTreeNode {
        label_lower: label.to_lowercase(),
        label,
        path: Some(format!("samples/{}.wav", row.hash)),
        origins: row.origins,
        available: row.available,
        children: Vec::new(),
        stems: Vec::new(),
    };
    (category.to_string(), node)
}

fn sample_rows_to_tree_nodes(rows: Vec<SampleRow>, grouped: bool) -> Vec<SampleTreeNode> {
    let mut leaves: Vec<(String, SampleTreeNode)> =
        rows.into_iter().map(sample_row_to_leaf).collect();

    leaves.sort_by(|a, b| {
        a.1.label_lower
            .cmp(&b.1.label_lower)
            .then_with(|| a.1.path.cmp(&b.1.path))
    });

    if !grouped {
        return leaves.into_iter().map(|(_, node)| node).collect();
    }

    let mut grouped_nodes = Vec::new();
    for category in SAMPLE_CATEGORY_ORDER {
        let children: Vec<SampleTreeNode> = leaves
            .iter()
            .filter(|(row_category, _)| row_category == category)
            .map(|(_, node)| node.clone())
            .collect();
        if children.is_empty() {
            continue;
        }
        grouped_nodes.push(SampleTreeNode {
            label: (*category).to_string(),
            label_lower: (*category).to_string(),
            path: None,
            origins: Vec::new(),
            available: true,
            children,
            stems: Vec::new(),
        });
    }
    grouped_nodes
}

const SAMPLE_CATEGORY_ORDER: &[&str] = &[
    "drums",
    "instruments",
    "manufacturers",
    "producers",
    "genres",
    "fx",
    "vocals",
    "hardware",
    "other",
];

fn primary_category(tags: &[String]) -> &'static str {
    for category in SAMPLE_CATEGORY_ORDER.iter().copied() {
        if category == "other" {
            continue;
        }
        if tags.iter().any(|tag| tag.eq_ignore_ascii_case(category)) {
            return category;
        }
    }
    "other"
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InstrumentCategories {
    version: u32,
    groups: Vec<InstrumentCategory>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct InstrumentCategory {
    label: String,
    instruments: Vec<String>,
}

/// Categories organize browser rows without changing the storage paths used
/// by projects, presets, custom UIs and asset resolution. Unlisted instruments
/// remain visible beside the groups so adding an instrument never hides it.
fn group_instrument_tree_nodes(
    items: Vec<InstrumentTreeNode>,
    categories: InstrumentCategories,
) -> Result<Vec<InstrumentTreeNode>, String> {
    if categories.version != 1 {
        return Err(format!("unsupported category version {}", categories.version));
    }
    let mut labels = HashSet::new();
    let mut assigned = HashSet::new();
    for group in &categories.groups {
        if group.label.trim().is_empty() || group.label.trim() != group.label
            || group.label.contains(['/', '\\']) {
            return Err(format!("invalid category label {:?}", group.label));
        }
        if !labels.insert(group.label.to_lowercase())
            || items.iter().any(|item| item.label.eq_ignore_ascii_case(&group.label)) {
            return Err(format!("duplicate category or instrument label {:?}", group.label));
        }
        if group.instruments.is_empty() {
            return Err(format!("category {:?} has no instruments", group.label));
        }
        for name in &group.instruments {
            if !assigned.insert(name.clone()) {
                return Err(format!("instrument {name:?} belongs to more than one category"));
            }
            let matches = items.iter().filter(|item| item.name.is_some() && item.label == *name).count();
            if matches != 1 {
                return Err(format!("category {:?}: expected one instrument {name:?}, found {matches}", group.label));
            }
        }
    }

    let mut remaining = items;
    let mut grouped = Vec::new();
    for group in categories.groups {
        let (children, rest) = remaining.into_iter()
            .partition(|item: &InstrumentTreeNode| item.name.is_some() && group.instruments.contains(&item.label));
        remaining = rest;
        grouped.push(InstrumentTreeNode {
            label: group.label,
            name: None,
            folder: None,
            deprecated: false,
            children,
        });
    }
    grouped.extend(remaining);
    Ok(grouped)
}

fn apply_instrument_categories(
    items: Vec<InstrumentTreeNode>,
    dir: &Path,
) -> Result<Vec<InstrumentTreeNode>, String> {
    let path = dir.join(".categories.json");
    let source = match std::fs::read_to_string(&path) {
        Ok(source) => source,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(items),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let categories = serde_json::from_str(&source)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    group_instrument_tree_nodes(items, categories)
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn build_instrument_tree_nodes(
    dir: &std::path::Path,
    root: &std::path::Path,
    categorized: bool,
) -> Result<Vec<InstrumentTreeNode>, String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(Vec::new());
    };

    let mut dirs: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut files: Vec<(String, String, bool)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            dirs.push((name, path));
        } else if path.extension().map(|ext| ext == "lisp").unwrap_or(false) {
            let label = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if matches!(label.as_str(), "dsp" | "ui" | "presets") {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(root) {
                let instrument_name = rel.with_extension("").to_string_lossy().replace('\\', "/");
                let deprecated = sequencer::lisp_host::instrument_source_is_deprecated(&path);
                files.push((label, instrument_name, deprecated));
            }
        }
    }
    dirs.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    files.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));

    let mut items = Vec::new();
    for (label, path) in dirs {
        if path.join("dsp.lisp").exists() {
            if let Ok(rel) = path.strip_prefix(root) {
                let instrument_name = format!("{}/", rel.to_string_lossy().replace('\\', "/"));
                items.push(InstrumentTreeNode {
                    label,
                    name: Some(instrument_name),
                    folder: None,
                    deprecated: sequencer::lisp_host::instrument_metadata_is_deprecated(
                        &path.join("instrument.json"),
                    ),
                    children: Vec::new(),
                });
            }
            continue;
        }

        let children = build_instrument_tree_nodes(&path, root, categorized)?;
        if !children.is_empty() {
            let folder = path
                .strip_prefix(root)
                .ok()
                .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                .filter(|folder| !folder.is_empty());
            items.push(InstrumentTreeNode {
                label,
                name: None,
                folder,
                deprecated: false,
                children,
            });
        }
    }
    for (label, name, deprecated) in files {
        items.push(InstrumentTreeNode {
            label,
            name: Some(name),
            folder: None,
            deprecated,
            children: Vec::new(),
        });
    }
    if categorized {
        apply_instrument_categories(items, dir)
    } else {
        Ok(items)
    }
}

/// Drop deprecated instruments (instrument-versioning spec §Deprecation),
/// except those `keep` names (favorites), and the folders and categories
/// left empty by that. Runs after category grouping, so a deprecated name a
/// `.categories.json` still lists validates and then leaves its group.
#[cfg(test)]
fn instrument_tier_nodes(
    root: &std::path::Path,
    movable: bool,
    tier: &sequencer::app_paths::ContentTier,
    qualify: Option<&sequencer::app_paths::ContentTier>,
    favorites: &std::collections::BTreeSet<String>,
) -> Result<Vec<InstrumentTreeNode>, String> {
    let mut nodes = build_instrument_tree_nodes(root, root, !movable)?;
    if !movable {
        clear_instrument_folder_ids(&mut nodes);
    }
    if let Some(tier) = qualify {
        qualify_instrument_tree_names(&mut nodes, tier);
    }
    Ok(prune_deprecated_instrument_nodes(nodes, &|name| {
        favorites.contains(&super::instrument_favorites::canonical_instrument_id(Some(tier), name))
    }))
}

#[cfg(test)]
fn prune_deprecated_instrument_nodes(
    items: Vec<InstrumentTreeNode>,
    keep: &dyn Fn(&str) -> bool,
) -> Vec<InstrumentTreeNode> {
    items
        .into_iter()
        .filter_map(|mut item| match &item.name {
            Some(name) => (!item.deprecated || keep(name)).then_some(item),
            None => {
                let had_children = !item.children.is_empty();
                item.children = prune_deprecated_instrument_nodes(std::mem::take(&mut item.children), keep);
                (!had_children || !item.children.is_empty()).then_some(item)
            }
        })
        .collect()
}

#[cfg(test)]
fn instrument_tree_nodes_to_value(items: &[InstrumentTreeNode]) -> Value {
    Value::List(
        items
            .iter()
            .map(|item| {
                let mut map = std::collections::HashMap::new();
                // Only a favorited deprecated instrument survives pruning;
                // the suffix says why it is missing from the rest of the tree.
                let label = if item.deprecated {
                    format!("{} (deprecated)", item.label)
                } else {
                    item.label.clone()
                };
                map.insert(
                    "label".to_string(),
                    Rc::new(RefCell::new(Value::String(label))),
                );
                if let Some(name) = &item.name {
                    map.insert(
                        "name".to_string(),
                        Rc::new(RefCell::new(Value::String(name.clone()))),
                    );
                    map.insert(
                        "kind".to_string(),
                        Rc::new(RefCell::new(Value::String("instrument".to_string()))),
                    );
                    map.insert(
                        "icon".to_string(),
                        Rc::new(RefCell::new(Value::Keyword("piano".to_string()))),
                    );
                } else if item.folder.is_some() || !item.children.is_empty() {
                    // Factory folders have no movable folder id (see
                    // `clear_instrument_folder_ids`) but are still folders:
                    // they keep the kind and icon, only the drop id is absent.
                    // Without an id the row is not a drop target either, so
                    // the tree never resolves a drop onto it.
                    match &item.folder {
                        Some(folder) => {
                            map.insert(
                                "folder".to_string(),
                                Rc::new(RefCell::new(Value::String(folder.clone()))),
                            );
                        }
                        None => {
                            map.insert(
                                "drop-target".to_string(),
                                Rc::new(RefCell::new(Value::Bool(false))),
                            );
                        }
                    }
                    map.insert(
                        "kind".to_string(),
                        Rc::new(RefCell::new(Value::String("folder".to_string()))),
                    );
                    map.insert(
                        "icon".to_string(),
                        Rc::new(RefCell::new(Value::Keyword("folder".to_string()))),
                    );
                }
                if !item.children.is_empty() {
                    map.insert(
                        "children".to_string(),
                        Rc::new(RefCell::new(instrument_tree_nodes_to_value(&item.children))),
                    );
                }
                Rc::new(RefCell::new(Value::Map(map)))
            })
            .collect(),
    )
}

fn tree_header(label: &'static str) -> Value {
    tree_header_owned(label.to_string())
}

fn tree_header_owned(label: String) -> Value {
    map_value([
        ("label", Value::String(label)),
        ("kind", Value::String("header".to_string())),
        ("draggable", Value::Bool(false)),
        ("drop-target", Value::Bool(false)),
    ])
}

fn builtin_instrument_matches(item: &BuiltinInstrumentDescriptor, query_lower: &str) -> bool {
    query_lower.is_empty()
        || item.label.to_lowercase().contains(query_lower)
        || item.name.contains(query_lower)
}

fn builtin_instrument_leaf(item: &BuiltinInstrumentDescriptor) -> Value {
    map_value([
        ("label", Value::String(item.label.to_string())),
        ("name", Value::String(item.name.to_string())),
        ("kind", Value::String("builtin-instrument".to_string())),
        ("instrument-id", Value::String(builtin_instrument_id(item.name))),
        ("icon", Value::Keyword(item.icon.to_string())),
        // Every builtin row drags, not just Sampler: the drop zones dispatch on
        // the "builtin-instrument" kind, so Modulator/Drum Rack/Instrument Rack
        // reach their own add-track host commands (eseq-mj8).
        ("draggable", Value::Bool(true)),
        ("drop-target", Value::Bool(false)),
    ])
}

/// `:instrument-id` of a builtin row, matched against `track.instrument-id`.
pub(crate) fn builtin_instrument_id(name: &str) -> String {
    format!("builtin:{name}")
}

fn builtin_instrument_values(query_lower: &str) -> Vec<Value> {
    BUILTIN_INSTRUMENTS
        .iter()
        .filter(|item| builtin_instrument_matches(item, query_lower))
        .map(builtin_instrument_leaf)
        .collect()
}

fn list_items(value: Value) -> Vec<Value> {
    match value {
        Value::List(items) => items
            .into_iter()
            .map(|item| item.borrow().clone())
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    }
}

fn append_tree_section(items: &mut Vec<Value>, label: &'static str, children: Vec<Value>) {
    append_tree_section_owned(items, label.to_string(), children);
}

fn append_tree_section_owned(items: &mut Vec<Value>, label: String, mut children: Vec<Value>) {
    if children.is_empty() {
        return;
    }
    items.push(tree_header_owned(label));
    items.append(&mut children);
}

#[cfg(test)]
fn filter_instrument_tree_nodes(
    items: &[InstrumentTreeNode],
    query_lower: &str,
) -> Vec<InstrumentTreeNode> {
    filter_instrument_tree_nodes_matching(items, query_lower, &|_| false)
}

/// [`filter_instrument_tree_nodes`], also keeping an instrument when
/// `extra_match` accepts its name (one of its presets matches the search).
#[cfg(test)]
fn filter_instrument_tree_nodes_matching(
    items: &[InstrumentTreeNode],
    query_lower: &str,
    extra_match: &dyn Fn(&str) -> bool,
) -> Vec<InstrumentTreeNode> {
    if query_lower.is_empty() {
        return items.to_vec();
    }

    items
        .iter()
        .filter_map(|item| {
            let label_matches = item.label.to_lowercase().contains(query_lower);
            // Matching a category selects its contents as well. Otherwise a
            // search for "Gamelan" would produce an empty category row.
            if label_matches {
                return Some(item.clone());
            }
            let children = filter_instrument_tree_nodes_matching(&item.children, query_lower, extra_match);
            let name_matches = item
                .name
                .as_ref()
                .map(|name| name.to_lowercase().contains(query_lower) || extra_match(name))
                .unwrap_or(false);
            if name_matches || !children.is_empty() {
                let mut filtered = item.clone();
                filtered.children = children;
                Some(filtered)
            } else {
                None
            }
        })
        .collect()
}

fn project_engine_nodes(engine_names: &[String]) -> Vec<InstrumentTreeNode> {
    let mut seen = HashSet::new();
    engine_names
        .iter()
        .filter(|name| seen.insert((*name).clone()))
        .map(|name| InstrumentTreeNode {
            label: instrument_display_name(name),
            name: Some(name.clone()),
            folder: None,
            deprecated: false,
            children: Vec::new(),
        })
        .collect()
}

/// Which saved-instrument tier the browser shows. `""` shows all.
/// `"factory"` is the shipped tree, `"user"` the user's library, `"pkg"`
/// every installed package.
fn instrument_origin_visible(origin_filter: &str, origin: &str) -> bool {
    origin_filter.is_empty() || origin_filter == origin
}

/// Package rows carry their tier-qualified id (`pkg:author.name/<path>/`):
/// the bare relative path would resolve factory-first and land elsewhere.
fn qualify_instrument_tree_names(items: &mut [InstrumentTreeNode], tier: &sequencer::app_paths::ContentTier) {
    for item in items {
        if let Some(name) = &item.name {
            item.name = Some(tier.qualify(name));
        }
        qualify_instrument_tree_names(&mut item.children, tier);
    }
}

/// Factory folders cannot receive a move: `move-saved-instrument` only writes
/// the user tier, so a folder id on a factory node would promise a move that
/// fails. Clearing the id also makes `instrument_tree_nodes_to_value` mark
/// the row `drop-target false`, so the tree refuses the drop outright.
fn clear_instrument_folder_ids(items: &mut [InstrumentTreeNode]) {
    for item in items {
        item.folder = None;
        clear_instrument_folder_ids(&mut item.children);
    }
}

pub(crate) fn build_instrument_tree_value(
    query: &str,
    project_engines: &[String],
    origin_filter: &str,
) -> Result<Value, String> {
    build_instrument_tree_value_with_favorites(
        query,
        project_engines,
        origin_filter,
        &std::collections::BTreeSet::new(),
        false,
    )
}

/// Keep only favorited instrument leaves, plus the folders that still hold
/// one, so the favorites filter shows each favorite in its usual place.
/// `section_tier` qualifies bare names (see `canonical_instrument_id`).
#[cfg(test)]
fn retain_favorite_instrument_nodes(
    items: &[InstrumentTreeNode],
    favorites: &std::collections::BTreeSet<String>,
    section_tier: Option<&sequencer::app_paths::ContentTier>,
) -> Vec<InstrumentTreeNode> {
    items
        .iter()
        .filter_map(|item| match &item.name {
            Some(name) => favorites
                .contains(&super::instrument_favorites::canonical_instrument_id(section_tier, name))
                .then(|| item.clone()),
            None => {
                let children = retain_favorite_instrument_nodes(&item.children, favorites, section_tier);
                (!children.is_empty()).then(|| InstrumentTreeNode {
                    children,
                    ..item.clone()
                })
            }
        })
        .collect()
}

#[derive(Clone)]
struct CatalogPreset {
    name: String,
    name_lower: String,
    /// Effective tags (instrument ∪ preset, overlaid) with implications
    /// expanded, for tag filtering (docs/instrument-tags-spec.md).
    tags: std::collections::BTreeSet<String>,
}

#[derive(Clone)]
struct CatalogInstrumentNode {
    label: String,
    label_lower: String,
    /// Raw row `:name` (bare for Factory/Library, qualified for Packages).
    name: Option<String>,
    name_lower: String,
    /// Pre-computed canonical id (`factory:...`, `user:...`, `pkg:...`).
    canonical_id: Option<String>,
    folder: Option<String>,
    deprecated: bool,
    /// The `instrument.json` this leaf reads its tags from.
    metadata_path: Option<std::path::PathBuf>,
    /// Effective instrument tags, implications expanded.
    tags: std::collections::BTreeSet<String>,
    description: Option<String>,
    /// Dense index into the thread-local preset row cache for this catalog
    /// generation, assigned to instrument leaves with at least one preset.
    preset_slot: Option<usize>,
    presets: Vec<CatalogPreset>,
    children: Vec<CatalogInstrumentNode>,
}

#[derive(Clone, PartialEq, Eq)]
struct InstrumentCatalogKey {
    factory_dir: std::path::PathBuf,
    user_dir: std::path::PathBuf,
    package_roots: Vec<(String, std::path::PathBuf)>,
    content_library_epoch: u64,
    lisp_library_epoch: Option<(u64, u64)>,
    resolution_generation: u64,
    preset_index_generation: u64,
    tag_overlay_epoch: u64,
}

struct InstrumentCatalog {
    generation: u64,
    preset_slot_count: usize,
    factory: Vec<CatalogInstrumentNode>,
    library: Vec<CatalogInstrumentNode>,
    packages: Vec<(String, Vec<CatalogInstrumentNode>)>,
}

struct CachedInstrumentCatalog {
    key: InstrumentCatalogKey,
    catalog: Arc<InstrumentCatalog>,
}

fn instrument_catalog_cache() -> &'static Mutex<Option<CachedInstrumentCatalog>> {
    static CACHE: std::sync::OnceLock<Mutex<Option<CachedInstrumentCatalog>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

static NEXT_CATALOG_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

struct CachedPresetRows {
    rows: Vec<Rc<RefCell<Value>>>,
    all_list: Rc<RefCell<Value>>,
}

struct ThreadPresetRowCache {
    generation: u64,
    slots: Vec<Option<CachedPresetRows>>,
}

thread_local! {
    static PRESET_ROW_CACHE: RefCell<ThreadPresetRowCache> = RefCell::new(ThreadPresetRowCache {
        generation: 0,
        slots: Vec::new(),
    });
}

fn build_preset_row_value(name: &str, canonical_id: &str, preset: &str) -> Rc<RefCell<Value>> {
    let cell = |value: Value| Rc::new(RefCell::new(value));
    let text = |value: &str| cell(Value::String(value.to_string()));
    let mut row = HashMap::with_capacity(7);
    row.insert("label".to_string(), text(preset));
    row.insert("kind".to_string(), text("instrument-preset"));
    row.insert("name".to_string(), text(name));
    row.insert("instrument".to_string(), text(canonical_id));
    row.insert("preset".to_string(), text(preset));
    // Identity for the tree's open/selection state, apart from the
    // instrument row's `:name`.
    row.insert(
        "path".to_string(),
        text(&format!("preset:{canonical_id}/{preset}")),
    );
    row.insert("drag-type".to_string(), text("instrument-preset"));
    cell(Value::Map(row))
}

fn cached_preset_children_value(
    catalog: &InstrumentCatalog,
    node: &CatalogInstrumentNode,
    query_lower: &str,
    found_by_name: bool,
    tag_filter: &[String],
) -> Option<Rc<RefCell<Value>>> {
    let slot = node.preset_slot?;
    let name = node.name.as_deref()?;
    let canonical_id = node.canonical_id.as_deref()?;
    PRESET_ROW_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.generation != catalog.generation {
            cache.generation = catalog.generation;
            cache.slots = (0..catalog.preset_slot_count).map(|_| None).collect();
        }
        let entry = cache.slots[slot].get_or_insert_with(|| {
            let rows: Vec<Rc<RefCell<Value>>> = node
                .presets
                .iter()
                .map(|preset| build_preset_row_value(name, canonical_id, &preset.name))
                .collect();
            let all_list = Rc::new(RefCell::new(Value::List(rows.clone())));
            CachedPresetRows { rows, all_list }
        });
        if found_by_name && tag_filter.is_empty() {
            Some(Rc::clone(&entry.all_list))
        } else {
            let matching: Vec<Rc<RefCell<Value>>> = node
                .presets
                .iter()
                .enumerate()
                .filter(|(_, preset)| found_by_name || preset.name_lower.contains(query_lower))
                .filter(|(_, preset)| tag_filter.iter().all(|tag| preset.tags.contains(tag)))
                .map(|(i, _)| Rc::clone(&entry.rows[i]))
                .collect();
            (!matching.is_empty()).then(|| Rc::new(RefCell::new(Value::List(matching))))
        }
    })
}

fn convert_tree_nodes_to_catalog(
    nodes: Vec<InstrumentTreeNode>,
    tier: &sequencer::app_paths::ContentTier,
    root: &std::path::Path,
    canonical_ids: &mut Vec<String>,
) -> Vec<CatalogInstrumentNode> {
    nodes
        .into_iter()
        .map(|item| {
            let label_lower = item.label.to_lowercase();
            let (name_lower, canonical_id) = match &item.name {
                Some(name) => {
                    let id = super::instrument_favorites::canonical_instrument_id(Some(tier), name);
                    canonical_ids.push(id.clone());
                    (name.to_lowercase(), Some(id))
                }
                None => (String::new(), None),
            };
            let children = convert_tree_nodes_to_catalog(item.children, tier, root, canonical_ids);
            let metadata_path = item.name.as_deref().map(|name| {
                let logical = sequencer::app_paths::ContentTier::parse_id(name)
                    .ok()
                    .flatten()
                    .map(|(_, path)| path)
                    .unwrap_or(name);
                let bare = logical.trim_end_matches('/');
                if root.join(bare).join("dsp.lisp").is_file() {
                    root.join(bare).join("instrument.json")
                } else {
                    root.join(format!("{bare}.instrument.json"))
                }
            });
            CatalogInstrumentNode {
                label: item.label,
                label_lower,
                name: item.name,
                name_lower,
                canonical_id,
                folder: item.folder,
                deprecated: item.deprecated,
                metadata_path,
                tags: std::collections::BTreeSet::new(),
                description: None,
                preset_slot: None,
                presets: Vec::new(),
                children,
            }
        })
        .collect()
}

fn populate_catalog_presets(
    nodes: &mut [CatalogInstrumentNode],
    preset_lists: &[Arc<Vec<String>>],
    cursor: &mut usize,
    next_slot: &mut usize,
    overlay: &sequencer::instrument_tags::TagOverlayStore,
) {
    use sequencer::instrument_tags as tags;
    for node in nodes {
        if let Some(canonical_id) = node.canonical_id.clone() {
            let raw = &preset_lists[*cursor];
            *cursor += 1;
            let info = node
                .metadata_path
                .as_deref()
                .and_then(|path| sequencer::lisp_host::read_instrument_tag_info(path).ok())
                .unwrap_or_default();
            let logical = node.name.as_deref().map(|name| {
                sequencer::app_paths::ContentTier::parse_id(name)
                    .ok()
                    .flatten()
                    .map(|(_, path)| path.to_string())
                    .unwrap_or_else(|| name.to_string())
            });
            let instrument_tags = tags::instrument_effective_tags(
                overlay,
                &canonical_id,
                logical.as_deref().unwrap_or_default(),
                &info.tags,
            );
            node.tags = tags::expand(&instrument_tags);
            node.description = info.description;
            if !raw.is_empty() {
                // The bank is warm once the name index has listed it, so this
                // is an Arc clone, not a parse.
                let shipped: HashMap<String, Vec<String>> =
                    sequencer::lisp_host::load_instrument_presets_shared(&canonical_id)
                        .map(|presets| {
                            presets
                                .iter()
                                .filter(|preset| !preset.tags.is_empty())
                                .map(|preset| (preset.name.clone(), preset.tags.clone()))
                                .collect()
                        })
                        .unwrap_or_default();
                let mut presets: Vec<CatalogPreset> = raw
                    .iter()
                    .map(|name| CatalogPreset {
                        name: name.clone(),
                        name_lower: name.to_lowercase(),
                        tags: tags::expand(&tags::preset_effective_tags(
                            overlay,
                            &canonical_id,
                            name,
                            &instrument_tags,
                            shipped.get(name).map(Vec::as_slice).unwrap_or_default(),
                        )),
                    })
                    .collect();
                presets.sort_by(|a, b| a.name_lower.cmp(&b.name_lower));
                node.preset_slot = Some(*next_slot);
                *next_slot += 1;
                node.presets = presets;
            }
        }
        populate_catalog_presets(&mut node.children, preset_lists, cursor, next_slot, overlay);
    }
}

fn load_or_build_instrument_catalog(
    lisp_library_epoch: Option<(u64, u64)>,
) -> Result<Arc<InstrumentCatalog>, String> {
    let paths = sequencer::app_paths::app_paths();
    let factory_dir = paths.instruments_dir();
    let user_dir = paths.user_instruments_dir();
    let mut package_roots_tiered: Vec<(sequencer::app_paths::ContentTier, std::path::PathBuf)> =
        Vec::new();
    let mut package_roots_key: Vec<(String, std::path::PathBuf)> = Vec::new();
    for root in paths.instrument_roots() {
        if root.tier.is_package() {
            package_roots_key.push((root.tier.label(), root.path.clone()));
            package_roots_tiered.push((root.tier, root.path));
        }
    }
    let key = InstrumentCatalogKey {
        factory_dir: factory_dir.clone(),
        user_dir: user_dir.clone(),
        package_roots: package_roots_key,
        content_library_epoch: crate::content_library_epoch(),
        lisp_library_epoch,
        resolution_generation: sequencer::lisp_host::instrument_resolution_generation(),
        preset_index_generation: sequencer::lisp_host::preset_name_index_generation(),
        tag_overlay_epoch: sequencer::instrument_tags::overlay_epoch(),
    };
    {
        let guard = instrument_catalog_cache().lock().unwrap();
        if let Some(cached) = guard.as_ref() {
            if cached.key == key {
                return Ok(Arc::clone(&cached.catalog));
            }
        }
    }

    let build_tier = |root: &std::path::Path,
                      movable: bool,
                      tier: &sequencer::app_paths::ContentTier,
                      qualify: Option<&sequencer::app_paths::ContentTier>,
                      canonical_ids: &mut Vec<String>|
     -> Result<Vec<CatalogInstrumentNode>, String> {
        let mut nodes = build_instrument_tree_nodes(root, root, !movable)?;
        if !movable {
            clear_instrument_folder_ids(&mut nodes);
        }
        if let Some(tier) = qualify {
            qualify_instrument_tree_names(&mut nodes, tier);
        }
        Ok(convert_tree_nodes_to_catalog(nodes, tier, root, canonical_ids))
    };

    let mut canonical_ids = Vec::new();
    let mut factory = build_tier(
        &factory_dir,
        false,
        &sequencer::app_paths::ContentTier::Factory,
        None,
        &mut canonical_ids,
    )?;
    let mut library = build_tier(
        &user_dir,
        true,
        &sequencer::app_paths::ContentTier::User,
        None,
        &mut canonical_ids,
    )?;
    let mut packages = Vec::with_capacity(package_roots_tiered.len());
    for (tier, root) in &package_roots_tiered {
        let nodes = build_tier(root, false, tier, Some(tier), &mut canonical_ids)?;
        packages.push((tier.label(), nodes));
    }

    let id_refs: Vec<&str> = canonical_ids.iter().map(String::as_str).collect();
    let preset_lists = sequencer::lisp_host::indexed_instrument_preset_names_batch(&id_refs);
    let mut cursor = 0usize;
    let mut next_slot = 0usize;
    let overlay = sequencer::instrument_tags::overlay();
    populate_catalog_presets(&mut factory, &preset_lists, &mut cursor, &mut next_slot, &overlay);
    populate_catalog_presets(&mut library, &preset_lists, &mut cursor, &mut next_slot, &overlay);
    for (_, nodes) in &mut packages {
        populate_catalog_presets(nodes, &preset_lists, &mut cursor, &mut next_slot, &overlay);
    }

    let generation = NEXT_CATALOG_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let catalog = Arc::new(InstrumentCatalog {
        generation,
        preset_slot_count: next_slot,
        factory,
        library,
        packages,
    });
    let mut guard = instrument_catalog_cache().lock().unwrap();
    *guard = Some(CachedInstrumentCatalog {
        key,
        catalog: Arc::clone(&catalog),
    });
    Ok(catalog)
}

fn filter_catalog_nodes_to_values(
    catalog: &InstrumentCatalog,
    nodes: &[CatalogInstrumentNode],
    query_lower: &str,
    ancestor_matched: bool,
    favorites: &std::collections::BTreeSet<String>,
    favorites_only: bool,
    tag_filter: &[String],
) -> Vec<Value> {
    let cell = |value: Value| Rc::new(RefCell::new(value));
    let mut out = Vec::new();
    for node in nodes {
        if let (Some(name), Some(canonical_id)) = (&node.name, &node.canonical_id) {
            let is_fav = favorites.contains(canonical_id);
            if (node.deprecated && !is_fav) || (favorites_only && !is_fav) {
                continue;
            }
            let label_matches = !query_lower.is_empty() && node.label_lower.contains(query_lower);
            let name_matches = !query_lower.is_empty() && node.name_lower.contains(query_lower);
            let found_by_name = query_lower.is_empty() || label_matches || name_matches;
            let preset_children =
                cached_preset_children_value(catalog, node, query_lower, found_by_name, tag_filter);
            if !tag_filter.is_empty() {
                // A tag filter lists the presets it matched; an instrument
                // with no presets stands for itself.
                let matched = if node.presets.is_empty() {
                    (found_by_name || ancestor_matched)
                        && tag_filter.iter().all(|tag| node.tags.contains(tag))
                } else {
                    preset_children.is_some()
                };
                if !matched {
                    continue;
                }
            } else if !ancestor_matched && !found_by_name && preset_children.is_none() {
                continue;
            }
            let label = if node.deprecated {
                format!("{} (deprecated)", node.label)
            } else {
                node.label.clone()
            };
            let mut map = HashMap::with_capacity(10);
            map.insert("label".to_string(), cell(Value::String(label)));
            map.insert("name".to_string(), cell(Value::String(name.clone())));
            map.insert("kind".to_string(), cell(Value::String("instrument".to_string())));
            map.insert("icon".to_string(), cell(Value::Keyword("piano".to_string())));
            if is_fav {
                map.insert("status-icon".to_string(), cell(Value::Keyword("heart".to_string())));
            }
            map.insert("instrument-id".to_string(), cell(Value::String(canonical_id.clone())));
            map.insert("favorite-id".to_string(), cell(Value::String(canonical_id.clone())));
            if let Some(description) = &node.description {
                map.insert("description".to_string(), cell(Value::String(description.clone())));
            }
            if let Some(children) = preset_children {
                map.insert("children".to_string(), children);
                map.insert("activate-parent".to_string(), cell(Value::Bool(true)));
                if found_by_name && tag_filter.is_empty() {
                    map.insert("auto-expand".to_string(), cell(Value::Bool(false)));
                }
            }
            out.push(Value::Map(map));
        } else if node.folder.is_some() || !node.children.is_empty() {
            let folder_matches = !query_lower.is_empty() && node.label_lower.contains(query_lower);
            let children = filter_catalog_nodes_to_values(
                catalog,
                &node.children,
                query_lower,
                ancestor_matched || folder_matches,
                favorites,
                favorites_only,
                tag_filter,
            );
            if !node.children.is_empty() && children.is_empty() {
                continue;
            }
            let mut map = HashMap::with_capacity(5);
            map.insert("label".to_string(), cell(Value::String(node.label.clone())));
            match &node.folder {
                Some(folder) => {
                    map.insert("folder".to_string(), cell(Value::String(folder.clone())));
                }
                None => {
                    map.insert("drop-target".to_string(), cell(Value::Bool(false)));
                }
            }
            map.insert("kind".to_string(), cell(Value::String("folder".to_string())));
            map.insert("icon".to_string(), cell(Value::Keyword("folder".to_string())));
            if !children.is_empty() {
                map.insert("children".to_string(), cell(list_value(children)));
            }
            out.push(Value::Map(map));
        }
    }
    out
}

fn build_project_engine_values(
    project_engines: &[String],
    query_lower: &str,
    favorites: &std::collections::BTreeSet<String>,
    favorites_only: bool,
) -> Vec<Value> {
    if project_engines.is_empty() {
        return Vec::new();
    }
    let nodes = project_engine_nodes(project_engines);
    let mut entries: Vec<(String, String, String, bool)> = Vec::new();
    let mut id_strings: Vec<String> = Vec::new();
    for node in nodes {
        let Some(name) = node.name else { continue };
        let id = super::instrument_favorites::canonical_instrument_id(None, &name);
        let is_fav = favorites.contains(&id);
        if favorites_only && !is_fav {
            continue;
        }
        id_strings.push(id.clone());
        entries.push((node.label, name, id, is_fav));
    }
    if entries.is_empty() {
        return Vec::new();
    }
    let id_refs: Vec<&str> = id_strings.iter().map(String::as_str).collect();
    let preset_lists = sequencer::lisp_host::indexed_instrument_preset_names_batch(&id_refs);
    let cell = |value: Value| Rc::new(RefCell::new(value));
    let mut out = Vec::new();
    for ((label, name, id, is_fav), raw_presets) in entries.into_iter().zip(preset_lists) {
        let found_by_name = query_lower.is_empty()
            || label.to_lowercase().contains(query_lower)
            || name.to_lowercase().contains(query_lower);
        let mut presets: Vec<String> = if found_by_name {
            raw_presets.as_ref().clone()
        } else {
            raw_presets
                .iter()
                .filter(|preset| preset.to_lowercase().contains(query_lower))
                .cloned()
                .collect()
        };
        if !found_by_name && presets.is_empty() {
            continue;
        }
        presets.sort_by_key(|preset| preset.to_lowercase());
        let mut map = HashMap::with_capacity(10);
        map.insert("label".to_string(), cell(Value::String(label)));
        map.insert("name".to_string(), cell(Value::String(name.clone())));
        map.insert("kind".to_string(), cell(Value::String("instrument".to_string())));
        map.insert("icon".to_string(), cell(Value::Keyword("piano".to_string())));
        if is_fav {
            map.insert("status-icon".to_string(), cell(Value::Keyword("heart".to_string())));
        }
        map.insert("instrument-id".to_string(), cell(Value::String(id.clone())));
        map.insert("favorite-id".to_string(), cell(Value::String(id.clone())));
        if !presets.is_empty() {
            let children: Vec<Rc<RefCell<Value>>> = presets
                .iter()
                .map(|preset| build_preset_row_value(&name, &id, preset))
                .collect();
            map.insert("children".to_string(), cell(Value::List(children)));
            map.insert("activate-parent".to_string(), cell(Value::Bool(true)));
            if found_by_name {
                map.insert("auto-expand".to_string(), cell(Value::Bool(false)));
            }
        }
        out.push(Value::Map(map));
    }
    out
}

/// The Instruments tab tree. `favorites` puts a heart on those rows;
/// `favorites_only` narrows every section to them and drops the builtins,
/// which cannot be favorited.
pub(crate) fn build_instrument_tree_value_with_favorites(
    query: &str,
    project_engines: &[String],
    origin_filter: &str,
    favorites: &std::collections::BTreeSet<String>,
    favorites_only: bool,
) -> Result<Value, String> {
    build_instrument_tree_value_for_epoch(
        query,
        project_engines,
        origin_filter,
        favorites,
        favorites_only,
        None,
        &[],
    )
}

pub(crate) fn build_instrument_tree_value_for_epoch(
    query: &str,
    project_engines: &[String],
    origin_filter: &str,
    favorites: &std::collections::BTreeSet<String>,
    favorites_only: bool,
    lisp_library_epoch: Option<(u64, u64)>,
    tag_filter: &[String],
) -> Result<Value, String> {
    let query_lower = query.trim().to_lowercase();
    let tag_filter = sequencer::instrument_tags::normalize_tags(tag_filter.iter().map(String::as_str));
    let tag_filter = tag_filter.as_slice();
    let catalog = load_or_build_instrument_catalog(lisp_library_epoch)?;

    let factory = if instrument_origin_visible(origin_filter, "factory") {
        filter_catalog_nodes_to_values(
            &catalog,
            &catalog.factory,
            &query_lower,
            false,
            favorites,
            favorites_only,
            tag_filter,
        )
    } else {
        Vec::new()
    };
    let library = if instrument_origin_visible(origin_filter, "user") {
        filter_catalog_nodes_to_values(
            &catalog,
            &catalog.library,
            &query_lower,
            false,
            favorites,
            favorites_only,
            tag_filter,
        )
    } else {
        Vec::new()
    };
    let mut packages: Vec<(String, Vec<Value>)> = Vec::new();
    if instrument_origin_visible(origin_filter, "pkg") {
        for (label, nodes) in &catalog.packages {
            let items = filter_catalog_nodes_to_values(
                &catalog,
                nodes,
                &query_lower,
                false,
                favorites,
                favorites_only,
                tag_filter,
            );
            packages.push((label.clone(), items));
        }
    }
    // Builtins and project engines carry no tags: a tag filter hides them.
    let builtin = if favorites_only || !tag_filter.is_empty() {
        Vec::new()
    } else {
        builtin_instrument_values(&query_lower)
    };
    let engines = if tag_filter.is_empty() {
        build_project_engine_values(project_engines, &query_lower, favorites, favorites_only)
    } else {
        Vec::new()
    };

    let mut items = Vec::new();
    if query_lower.is_empty() {
        append_tree_section(&mut items, "Built-in", builtin);
        append_tree_section(&mut items, "Engines", engines);
        append_tree_section(&mut items, "Factory", factory);
        append_tree_section(&mut items, "Library", library);
        for (label, children) in packages {
            append_tree_section_owned(&mut items, label, children);
        }
    } else {
        items.extend(builtin);
        items.extend(engines);
        items.extend(factory);
        items.extend(library);
        for (_, children) in packages {
            items.extend(children);
        }
    }
    Ok(list_value(items))
}

/// The Instruments tab's tag accordions, `{:facets [...] :matches n}`: one
/// facet per vocabulary facet (`{:name "role" :label "Role" :tags [...]}`)
/// plus a trailing "Tags" facet for plain and user tags; `matches` counts
/// presets (and preset-less instruments) carrying every selected tag. Each tag row is
/// `{:name "role:bass" :label "bass" :count n :selected bool}`, where `count`
/// is how many presets (or preset-less instruments) would match with the tag
/// added to `selected`; tags that would match nothing are left out unless
/// selected, so the chips narrow as filters stack (Ableton-style).
pub(crate) fn instrument_tag_facets_value(
    selected: &[String],
    origin_filter: &str,
    lisp_library_epoch: Option<(u64, u64)>,
) -> Result<Value, String> {
    use sequencer::instrument_tags as tags;
    let selected = tags::normalize_tags(selected.iter().map(String::as_str));
    let catalog = load_or_build_instrument_catalog(lisp_library_epoch)?;
    // `counts[""]` is how many items match `selected` itself.
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    fn walk(
        nodes: &[CatalogInstrumentNode],
        selected: &[String],
        counts: &mut std::collections::BTreeMap<String, usize>,
    ) {
        fn tally(
            set: &std::collections::BTreeSet<String>,
            selected: &[String],
            counts: &mut std::collections::BTreeMap<String, usize>,
        ) {
            if selected.iter().all(|tag| set.contains(tag)) {
                *counts.entry(String::new()).or_insert(0) += 1;
                for tag in set {
                    *counts.entry(tag.clone()).or_insert(0) += 1;
                }
            }
        }
        for node in nodes {
            if node.canonical_id.is_some() && !node.deprecated {
                if node.presets.is_empty() {
                    tally(&node.tags, selected, counts);
                } else {
                    for preset in &node.presets {
                        tally(&preset.tags, selected, counts);
                    }
                }
            }
            walk(&node.children, selected, counts);
        }
    }
    if instrument_origin_visible(origin_filter, "factory") {
        walk(&catalog.factory, &selected, &mut counts);
    }
    if instrument_origin_visible(origin_filter, "user") {
        walk(&catalog.library, &selected, &mut counts);
    }
    if instrument_origin_visible(origin_filter, "pkg") {
        for (_, nodes) in &catalog.packages {
            walk(nodes, &selected, &mut counts);
        }
    }
    let cell = |value: Value| Rc::new(RefCell::new(value));
    let chip = |name: &str, label: &str| -> Option<Rc<RefCell<Value>>> {
        let is_selected = selected.iter().any(|tag| tag == name);
        let count = counts.get(name).copied().unwrap_or(0);
        if count == 0 && !is_selected {
            return None;
        }
        let mut map = HashMap::with_capacity(4);
        map.insert("name".to_string(), cell(Value::String(name.to_string())));
        map.insert("label".to_string(), cell(Value::String(label.to_string())));
        map.insert("count".to_string(), cell(Value::Number(count as f64)));
        map.insert("selected".to_string(), cell(Value::Bool(is_selected)));
        Some(cell(Value::Map(map)))
    };
    let facet = |name: &str, label: &str, chips: Vec<Rc<RefCell<Value>>>| -> Value {
        let mut map = HashMap::with_capacity(3);
        map.insert("name".to_string(), cell(Value::String(name.to_string())));
        map.insert("label".to_string(), cell(Value::String(label.to_string())));
        map.insert("tags".to_string(), cell(Value::List(chips)));
        Value::Map(map)
    };
    let mut out = Vec::new();
    for spec in tags::FACETS {
        let chips: Vec<_> = spec
            .values
            .iter()
            .filter_map(|value| chip(&format!("{}:{value}", spec.name), value))
            .collect();
        out.push(facet(spec.name, spec.label, chips));
    }
    // Everything else but folders (the tree already shows those): plain
    // capability tags first, then user tags A–Z.
    let mut rest: Vec<String> = tags::vocabulary::PLAIN.iter().map(|tag| tag.to_string()).collect();
    for tag in counts.keys().chain(selected.iter()) {
        if tag.is_empty() || tag.starts_with("folder:") || tags::facet_of(tag).is_some() || rest.contains(tag) {
            continue;
        }
        rest.push(tag.clone());
    }
    let chips: Vec<_> = rest.iter().filter_map(|tag| chip(tag, tag)).collect();
    out.push(facet("tags", "Tags", chips));
    let mut result = HashMap::with_capacity(2);
    result.insert("facets".to_string(), cell(list_value(out)));
    result.insert(
        "matches".to_string(),
        cell(Value::Number(counts.get("").copied().unwrap_or(0) as f64)),
    );
    Ok(Value::Map(result))
}

struct TagEditTarget {
    /// Overlay key: the instrument id, or `<id>#<preset>`.
    key: String,
    /// Tags the source ships (before the user overlay).
    shipped: Vec<String>,
    /// For a preset, the instrument's effective tags it inherits.
    inherited: Vec<String>,
    description: Option<String>,
}

fn tag_edit_target(instrument_id: &str, preset: Option<&str>) -> TagEditTarget {
    use sequencer::instrument_tags as tags;
    let info = sequencer::lisp_host::load_instrument_tag_info(instrument_id).unwrap_or_default();
    let shipped_instrument = tags::normalize_tags(info.tags.iter().map(String::as_str));
    let instrument_key = instrument_id.trim_end_matches('/').to_string();
    match preset {
        Some(preset) => {
            let own = sequencer::lisp_host::load_instrument_presets_shared(instrument_id)
                .ok()
                .and_then(|presets| presets.iter().find(|p| p.name == preset).map(|p| p.tags.clone()))
                .unwrap_or_default();
            TagEditTarget {
                key: tags::preset_key(instrument_id, preset),
                shipped: tags::normalize_tags(own.iter().map(String::as_str)),
                inherited: tags::overlay().apply(&instrument_key, shipped_instrument),
                description: info.description,
            }
        }
        None => TagEditTarget {
            key: instrument_key,
            shipped: shipped_instrument,
            inherited: Vec::new(),
            description: info.description,
        },
    }
}

/// One instrument's or preset's tags for the tag editor:
/// `{:key :shipped :tags :inherited [:description]}`, folders left out.
pub(crate) fn instrument_tag_editor_value(instrument_id: &str, preset: Option<&str>) -> Value {
    let target = tag_edit_target(instrument_id, preset);
    let effective = sequencer::instrument_tags::overlay().apply(&target.key, target.shipped.clone());
    let cell = |value: Value| Rc::new(RefCell::new(value));
    let strings = |list: &[String]| {
        cell(Value::List(list.iter().map(|tag| cell(Value::String(tag.clone()))).collect()))
    };
    let mut map = HashMap::with_capacity(5);
    map.insert("key".to_string(), cell(Value::String(target.key)));
    map.insert("shipped".to_string(), strings(&target.shipped));
    map.insert("tags".to_string(), strings(&effective));
    map.insert("inherited".to_string(), strings(&target.inherited));
    if let Some(description) = target.description {
        map.insert("description".to_string(), cell(Value::String(description)));
    }
    Value::Map(map)
}

/// Adds (`add` true) or removes a user tag on an instrument or preset.
pub(crate) fn edit_instrument_tag(
    instrument_id: &str,
    preset: Option<&str>,
    tag: &str,
    add: bool,
) -> Result<(), String> {
    let target = tag_edit_target(instrument_id, preset);
    sequencer::instrument_tags::edit_overlay(|store| {
        if add {
            store.add(&target.key, tag, &target.shipped);
        } else {
            store.remove(&target.key, tag, &target.shipped);
        }
    })
}

pub(crate) fn project_instrument_engine_names(app: &app::App) -> Vec<String> {
    let mut engine_ids = Vec::new();
    for engine_id in app.graph.track_engine_ids.iter().flatten().copied() {
        if !engine_ids.contains(&engine_id) {
            engine_ids.push(engine_id);
        }
    }
    for engine_id in app
        .graph
        .track_node_ids
        .iter()
        .flat_map(|track| track.rack_slots.iter().filter_map(|slot| slot.engine_id))
    {
        if !engine_ids.contains(&engine_id) {
            engine_ids.push(engine_id);
        }
    }
    engine_ids
        .into_iter()
        .filter_map(|engine_id| {
            app.editor
                .engine_registry
                .get(engine_id)
                .map(|engine| engine.name.clone())
        })
        .collect()
}

pub(crate) fn script_root_dir() -> std::path::PathBuf {
    sequencer::app_paths::app_paths().scripts_dir()
}

fn build_script_tree_nodes(dir: &std::path::Path, root: &std::path::Path) -> Vec<ScriptTreeNode> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut dirs: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut files: Vec<(String, String)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            dirs.push((name, path));
        } else if path.extension().map(|ext| ext == "lisp").unwrap_or(false) {
            let label = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let stable_path = path
                .strip_prefix(root)
                .ok()
                .map(|rel| script_root_dir().join(rel))
                .unwrap_or_else(|| path.clone())
                .to_string_lossy()
                .replace('\\', "/");
            files.push((label, stable_path));
        }
    }
    dirs.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    files.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));

    let mut items = Vec::new();
    for (label, path) in dirs {
        let children = build_script_tree_nodes(&path, root);
        if !children.is_empty() {
            items.push(ScriptTreeNode {
                label,
                path: None,
                children,
            });
        }
    }
    for (label, path) in files {
        items.push(ScriptTreeNode {
            label,
            path: Some(path),
            children: Vec::new(),
        });
    }
    items
}

fn script_tree_nodes_to_value(items: &[ScriptTreeNode]) -> Value {
    Value::List(
        items
            .iter()
            .map(|item| {
                let mut map = std::collections::HashMap::new();
                map.insert(
                    "label".to_string(),
                    Rc::new(RefCell::new(Value::String(item.label.clone()))),
                );
                if let Some(path) = &item.path {
                    map.insert(
                        "path".to_string(),
                        Rc::new(RefCell::new(Value::String(path.clone()))),
                    );
                    map.insert(
                        "kind".to_string(),
                        Rc::new(RefCell::new(Value::String("script".to_string()))),
                    );
                    map.insert(
                        "icon".to_string(),
                        Rc::new(RefCell::new(Value::Keyword("sine".to_string()))),
                    );
                } else {
                    map.insert(
                        "kind".to_string(),
                        Rc::new(RefCell::new(Value::String("folder".to_string()))),
                    );
                    map.insert(
                        "icon".to_string(),
                        Rc::new(RefCell::new(Value::Keyword("folder".to_string()))),
                    );
                }
                if !item.children.is_empty() {
                    map.insert(
                        "children".to_string(),
                        Rc::new(RefCell::new(script_tree_nodes_to_value(&item.children))),
                    );
                }
                Rc::new(RefCell::new(Value::Map(map)))
            })
            .collect(),
    )
}

fn filter_script_tree_nodes(items: &[ScriptTreeNode], query_lower: &str) -> Vec<ScriptTreeNode> {
    if query_lower.is_empty() {
        return items.to_vec();
    }

    items
        .iter()
        .filter_map(|item| {
            let children = filter_script_tree_nodes(&item.children, query_lower);
            let label_matches = item.label.to_lowercase().contains(query_lower);
            let path_matches = item
                .path
                .as_ref()
                .map(|path| path.to_lowercase().contains(query_lower))
                .unwrap_or(false);
            if label_matches || path_matches || !children.is_empty() {
                let mut filtered = item.clone();
                filtered.children = children;
                Some(filtered)
            } else {
                None
            }
        })
        .collect()
}

pub(crate) fn build_script_tree(query: &str) -> Value {
    let query_lower = query.trim().to_lowercase();
    let root = script_root_dir();
    let top = build_script_tree_nodes(&root, &root);
    script_tree_nodes_to_value(&filter_script_tree_nodes(&top, &query_lower))
}

pub(crate) fn filter_sample_tree_nodes(
    items: &[SampleTreeNode],
    query_lower: &str,
) -> Vec<SampleTreeNode> {
    if query_lower.is_empty() {
        return items.to_vec();
    }

    let mut filtered = Vec::new();
    for item in items {
        if item.children.is_empty() {
            if item.label_lower.contains(query_lower) {
                filtered.push(item.clone());
            }
            continue;
        }

        let children = filter_sample_tree_nodes(&item.children, query_lower);
        if !children.is_empty() {
            filtered.push(SampleTreeNode {
                label: item.label.clone(),
                label_lower: item.label_lower.clone(),
                path: None,
                origins: Vec::new(),
                available: true,
                children,
                stems: Vec::new(),
            });
        }
    }
    filtered
}

pub(crate) fn build_project_tree(query: &str) -> Value {
    let entries = sequencer::project::list_project_entries().unwrap_or_default();
    let meta = super::project_meta::snapshot();
    let Value::Map(map) = build_project_browser_from_entries(entries, &meta, query, false, &[]) else {
        return Value::List(Vec::new());
    };
    map.get("items")
        .map(|items| items.borrow().clone())
        .unwrap_or_else(|| Value::List(Vec::new()))
}

pub(crate) fn build_project_browser(
    query: &str,
    starred_only: bool,
    selected_tags: &[String],
) -> Value {
    let entries = sequencer::project::list_project_entries().unwrap_or_default();
    let meta = super::project_meta::snapshot();
    build_project_browser_from_entries(entries, &meta, query, starred_only, selected_tags)
}

pub(crate) fn build_project_browser_from_entries(
    mut entries: Vec<sequencer::project::ProjectListEntry>,
    meta: &super::project_meta::ProjectMetaStore,
    query: &str,
    starred_only: bool,
    selected_tags: &[String],
) -> Value {
    let query = query.trim().to_lowercase();
    let selected_norm = eseqlisp::package::normalize_tags(selected_tags.iter().map(String::as_str));

    entries.sort_by(|a, b| {
        b.modified_at
            .cmp(&a.modified_at)
            .then_with(|| a.name.cmp(&b.name))
    });

    let annotated: Vec<(sequencer::project::ProjectListEntry, bool, Vec<String>)> = entries
        .into_iter()
        .map(|item| {
            let starred = meta.is_starred(&item.name);
            let tags = meta.tags_of(&item.name);
            (item, starred, tags)
        })
        .collect();

    let starred_count = annotated.iter().filter(|(_, starred, _)| *starred).count();

    let mut all_tags = eseqlisp::package::normalize_tags(
        annotated
            .iter()
            .flat_map(|(_, _, tags)| tags.iter().map(String::as_str)),
    );
    all_tags.sort();

    let matching_base: Vec<&(sequencer::project::ProjectListEntry, bool, Vec<String>)> = annotated
        .iter()
        .filter(|(item, starred, tags)| {
            if starred_only && !*starred {
                return false;
            }
            if !query.is_empty() {
                let name_matches = item.name.to_lowercase().contains(&query);
                let tag_matches = tags.iter().any(|tag| tag.contains(&query));
                if !name_matches && !tag_matches {
                    return false;
                }
            }
            true
        })
        .collect();

    let mut facet_counts: HashMap<String, usize> = HashMap::new();
    for (_, _, tags) in &matching_base {
        let matches_selected = selected_norm
            .iter()
            .all(|wanted| tags.iter().any(|tag| tag.eq_ignore_ascii_case(wanted)));
        if !matches_selected {
            continue;
        }
        for tag in tags {
            *facet_counts.entry(tag.clone()).or_insert(0) += 1;
        }
    }
    for tag in &selected_norm {
        facet_counts.entry(tag.clone()).or_insert(0);
    }
    let mut facets: Vec<(String, usize, bool)> = facet_counts
        .into_iter()
        .map(|(name, count)| {
            let is_selected = selected_norm.iter().any(|s| s.eq_ignore_ascii_case(&name));
            (name, count, is_selected)
        })
        .collect();
    facets.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.0.cmp(&b.0))
    });

    let items = list_value(
        matching_base
            .into_iter()
            .filter(|(_, _, tags)| {
                selected_norm
                    .iter()
                    .all(|wanted| tags.iter().any(|tag| tag.eq_ignore_ascii_case(wanted)))
            })
            .map(|(item, starred, tags)| {
                let mut fields: Vec<(&str, Value)> = vec![
                    ("label", Value::String(item.name.clone())),
                    ("icon", Value::Keyword("project".to_string())),
                    ("detail", Value::String(format_project_recency(item.modified_at))),
                    ("starred", Value::Bool(*starred)),
                    ("tags", list_value(tags.iter().cloned().map(Value::String))),
                ];
                if *starred {
                    fields.push(("status-icon", Value::Keyword("star".to_string())));
                }
                map_value(fields)
            }),
    );

    let tags_value = list_value(facets.into_iter().map(|(name, count, selected)| {
        map_value([
            ("name", Value::String(name)),
            ("count", Value::Number(count as f64)),
            ("selected", Value::Bool(selected)),
        ])
    }));
    let all_tags_value = list_value(all_tags.into_iter().map(Value::String));

    map_value([
        ("items", items),
        ("tags", tags_value),
        ("all-tags", all_tags_value),
        ("starred-count", Value::Number(starred_count as f64)),
    ])
}

fn format_project_recency(modified_at: Option<SystemTime>) -> String {
    format_project_recency_at(SystemTime::now(), modified_at)
}

fn format_project_recency_at(now: SystemTime, modified_at: Option<SystemTime>) -> String {
    let Some(modified_at) = modified_at else {
        return String::new();
    };
    let Ok(age) = now.duration_since(modified_at) else {
        return "just now".to_string();
    };

    let minutes = age.as_secs() / 60;
    if minutes < 60 {
        return format!("{} min ago", minutes.max(1));
    }

    let hours = age.as_secs() / 3_600;
    if hours < 48 {
        let unit = if hours == 1 { "hour" } else { "hours" };
        return format!("{hours} {unit} ago");
    }

    let days = age.as_secs() / 86_400;
    if days < 30 {
        let unit = if days == 1 { "day" } else { "days" };
        return format!("{days} {unit} ago");
    }

    format_system_date(modified_at)
}

fn format_system_date(time: SystemTime) -> String {
    let Ok(duration) = time.duration_since(UNIX_EPOCH) else {
        return String::new();
    };
    let days = (duration.as_secs() / 86_400) as i64;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

fn civil_from_days(days_since_unix_epoch: i64) -> (i32, u32, u32) {
    let z = days_since_unix_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year as i32, m as u32, d as u32)
}

/// Preset rows for the browser. With a non-empty `instrument`, each row also
/// carries `:instrument` and `:preset`, the drag payload drop targets use to
/// load (or add a track with) that instrument at that preset. With a
/// `user_items` list, rows are split under a Factory and a Library (the
/// user's own presets) header; an empty section is omitted.
pub(crate) fn build_preset_tree_from_list(
    items_value: Option<&Value>,
    query: &str,
    instrument: &str,
    user_items: Option<&Value>,
) -> Value {
    let query = query.trim().to_lowercase();
    let mut items = preset_names(items_value);
    if !query.is_empty() {
        items.retain(|item| item.to_lowercase().contains(&query));
    }
    let leaves = |names: &[String]| -> Vec<Value> {
        let Value::List(rows) = build_icon_tree_items(names, "piano") else {
            return Vec::new();
        };
        rows.into_iter()
            .map(|row| {
                let mut row = row.borrow().clone();
                if !instrument.is_empty() {
                    if let Value::Map(map) = &mut row {
                        let preset = map.get("label").map(|label| label.borrow().clone());
                        if let Some(preset) = preset {
                            map.insert("preset".to_string(), Rc::new(RefCell::new(preset)));
                        }
                        map.insert(
                            "instrument".to_string(),
                            Rc::new(RefCell::new(Value::String(instrument.to_string()))),
                        );
                    }
                }
                row
            })
            .collect()
    };
    let Some(Value::List(_)) = user_items else {
        return list_value(leaves(&items));
    };
    let user = preset_names(user_items);
    let (library, factory): (Vec<String>, Vec<String>) =
        items.into_iter().partition(|item| user.contains(item));
    let mut rows = Vec::new();
    append_tree_section(&mut rows, "Factory", leaves(&factory));
    append_tree_section(&mut rows, "Library", leaves(&library));
    list_value(rows)
}

fn preset_names(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::List(items)) => items
            .iter()
            .filter_map(|item| match &*item.borrow() {
                Value::String(name) => Some(name.clone()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn effect_leaf(label: String, kind: &'static str) -> Value {
    effect_leaf_named(label.clone(), label, kind)
}

fn effect_leaf_named(label: String, name: String, kind: &'static str) -> Value {
    let icon = if kind == "midi-effect" {
        "note-arrow"
    } else {
        "drop"
    };
    map_value([
        ("label", Value::String(label)),
        ("name", Value::String(name)),
        ("kind", Value::String(kind.to_string())),
        ("icon", Value::Keyword(icon.to_string())),
        ("drop-target", Value::Bool(false)),
    ])
}

fn filter_effect_names(names: Vec<String>, query_lower: &str) -> Vec<String> {
    if query_lower.is_empty() {
        names
    } else {
        names
            .into_iter()
            .filter(|name| name.to_lowercase().contains(query_lower))
            .collect()
    }
}

fn build_effect_tree_nodes(dir: &std::path::Path, root: &std::path::Path) -> Vec<EffectTreeNode> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut folders: Vec<EffectTreeNode> = Vec::new();
    let mut leaves: Vec<(String, String)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        if name.starts_with('.') {
            continue;
        }
        if path.is_dir() {
            if path.join("dsp.lisp").exists() {
                if let Ok(rel) = path.strip_prefix(root) {
                    let effect_name = rel.to_string_lossy().replace('\\', "/");
                    leaves.push((name, effect_name));
                }
                // A folder effect owns everything beneath it (captures,
                // research snapshots, helper Lisp); none of it is an effect.
                continue;
            }
            let children = build_effect_tree_nodes(&path, root);
            if !children.is_empty() {
                let folder = path
                    .strip_prefix(root)
                    .ok()
                    .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                    .filter(|folder| !folder.is_empty());
                folders.push(EffectTreeNode {
                    label: name,
                    name: None,
                    folder,
                    children,
                });
            }
        } else if path.extension().map(|ext| ext == "lisp").unwrap_or(false) {
            let label = path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if matches!(label.as_str(), "dsp" | "ui" | "presets") {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(root) {
                let effect_name = rel.with_extension("").to_string_lossy().replace('\\', "/");
                leaves.push((label, effect_name));
            }
        }
    }
    folders.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));
    leaves.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));

    let mut items = folders;
    for (label, name) in leaves {
        items.push(EffectTreeNode {
            label,
            name: Some(name),
            folder: None,
            children: Vec::new(),
        });
    }
    items
}

fn qualify_effect_tree_names(
    items: &mut [EffectTreeNode],
    tier: &sequencer::app_paths::ContentTier,
) {
    for item in items {
        if let Some(name) = &item.name {
            item.name = Some(tier.qualify(name));
        }
        qualify_effect_tree_names(&mut item.children, tier);
    }
}

/// Factory and package folders cannot receive a move: `move-saved-effect` only
/// writes the user tier, so clearing the folder id marks the row
/// `drop-target: false`.
fn clear_effect_folder_ids(items: &mut [EffectTreeNode]) {
    for item in items {
        item.folder = None;
        clear_effect_folder_ids(&mut item.children);
    }
}

fn filter_effect_tree_nodes(items: &[EffectTreeNode], query_lower: &str) -> Vec<EffectTreeNode> {
    if query_lower.is_empty() {
        return items.to_vec();
    }

    items
        .iter()
        .filter_map(|item| {
            let label_matches = item.label.to_lowercase().contains(query_lower);
            // Matching a folder keeps its contents as well, matching instruments.
            if label_matches {
                return Some(item.clone());
            }
            let children = filter_effect_tree_nodes(&item.children, query_lower);
            let name_matches = item
                .name
                .as_ref()
                .map(|name| name.to_lowercase().contains(query_lower))
                .unwrap_or(false);
            if name_matches || !children.is_empty() {
                let mut filtered = item.clone();
                filtered.children = children;
                Some(filtered)
            } else {
                None
            }
        })
        .collect()
}

fn effect_tree_nodes_to_value(items: &[EffectTreeNode]) -> Value {
    Value::List(
        items
            .iter()
            .map(|item| {
                let mut map = std::collections::HashMap::new();
                map.insert(
                    "label".to_string(),
                    Rc::new(RefCell::new(Value::String(item.label.clone()))),
                );
                if let Some(name) = &item.name {
                    map.insert(
                        "name".to_string(),
                        Rc::new(RefCell::new(Value::String(name.clone()))),
                    );
                    map.insert(
                        "kind".to_string(),
                        Rc::new(RefCell::new(Value::String("custom-audio-effect".to_string()))),
                    );
                    map.insert(
                        "icon".to_string(),
                        Rc::new(RefCell::new(Value::Keyword("drop".to_string()))),
                    );
                    map.insert(
                        "drop-target".to_string(),
                        Rc::new(RefCell::new(Value::Bool(false))),
                    );
                } else if item.folder.is_some() || !item.children.is_empty() {
                    match &item.folder {
                        Some(folder) => {
                            map.insert(
                                "folder".to_string(),
                                Rc::new(RefCell::new(Value::String(folder.clone()))),
                            );
                        }
                        None => {
                            map.insert(
                                "drop-target".to_string(),
                                Rc::new(RefCell::new(Value::Bool(false))),
                            );
                        }
                    }
                    map.insert(
                        "kind".to_string(),
                        Rc::new(RefCell::new(Value::String("folder".to_string()))),
                    );
                    map.insert(
                        "icon".to_string(),
                        Rc::new(RefCell::new(Value::Keyword("folder".to_string()))),
                    );
                }
                if !item.children.is_empty() {
                    map.insert(
                        "children".to_string(),
                        Rc::new(RefCell::new(effect_tree_nodes_to_value(&item.children))),
                    );
                }
                Rc::new(RefCell::new(Value::Map(map)))
            })
            .collect(),
    )
}

fn build_audio_effect_tree_in_roots(
    query: &str,
    mut builtin_names: Vec<String>,
    roots: &[sequencer::app_paths::ContentRoot],
) -> Value {
    builtin_names.sort_by_key(|name| name.to_ascii_lowercase());
    let query_lower = query.trim().to_lowercase();
    let builtin: Vec<Value> = filter_effect_names(builtin_names, &query_lower)
        .into_iter()
        .map(|name| effect_leaf(name, "builtin-audio-effect"))
        .collect();

    let mut factory = Vec::new();
    let mut library = Vec::new();
    let mut packages: Vec<(String, Vec<Value>)> = Vec::new();
    for root in roots {
        let mut nodes = build_effect_tree_nodes(&root.path, &root.path);
        match &root.tier {
            sequencer::app_paths::ContentTier::Factory => {
                clear_effect_folder_ids(&mut nodes);
                let filtered = filter_effect_tree_nodes(&nodes, &query_lower);
                factory.extend(list_items(effect_tree_nodes_to_value(&filtered)));
            }
            sequencer::app_paths::ContentTier::User => {
                let filtered = filter_effect_tree_nodes(&nodes, &query_lower);
                library.extend(list_items(effect_tree_nodes_to_value(&filtered)));
            }
            tier @ sequencer::app_paths::ContentTier::Package(_) => {
                clear_effect_folder_ids(&mut nodes);
                qualify_effect_tree_names(&mut nodes, tier);
                let filtered = filter_effect_tree_nodes(&nodes, &query_lower);
                let values = list_items(effect_tree_nodes_to_value(&filtered));
                if !values.is_empty() {
                    let label = tier.label();
                    match packages.iter_mut().find(|(existing, _)| *existing == label) {
                        Some((_, items)) => items.extend(values),
                        None => packages.push((label, values)),
                    }
                }
            }
        }
    }

    let mut items = Vec::new();
    if query_lower.is_empty() {
        append_tree_section(&mut items, "Built-in", builtin);
        append_tree_section(&mut items, "Factory", factory);
        append_tree_section(&mut items, "Library", library);
        for (label, children) in packages {
            append_tree_section_owned(&mut items, label, children);
        }
    } else {
        items.extend(builtin);
        items.extend(factory);
        items.extend(library);
        for (_, children) in packages {
            items.extend(children);
        }
    }
    list_value(items)
}

pub(crate) fn build_audio_effect_tree(query: &str) -> Value {
    let builtin_names = sequencer::effects::builtin_effect_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    build_audio_effect_tree_in_roots(
        query,
        builtin_names,
        &sequencer::app_paths::app_paths().effect_roots(),
    )
}

pub(crate) fn build_midi_effect_tree(query: &str) -> Value {
    let query_lower = query.trim().to_lowercase();
    let mut names: Vec<String> = sequencer::lisp_host::load_midi_fx_descriptors()
        .into_iter()
        .map(|desc| desc.name.clone())
        .collect();
    names.sort();
    let items: Vec<Value> = filter_effect_names(names, &query_lower)
        .into_iter()
        .map(|name| effect_leaf(name, "midi-effect"))
        .collect();
    list_value(items)
}

pub(crate) fn instrument_display_name(name: &str) -> String {
    // A pinned release id (`factory:Synths/Digi Syn@2`) displays without its pin.
    let (trimmed, _) = sequencer::app_paths::ContentTier::split_release(name);
    Path::new(trimmed)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(trimmed)
        .trim_end_matches(".lisp")
        .to_string()
}

pub(crate) fn visible_preset_items_for_track(app: &app::App, track: usize) -> Vec<String> {
    if app.graph.track_instrument_types.get(track)
        == Some(&sequencer::sequencer::InstrumentType::Rack)
    {
        return sequencer::project::list_rack_presets().unwrap_or_default();
    }
    if !has_instrument_presets(app, track) {
        return Vec::new();
    }
    let Some(name) = current_custom_instrument_name(app, track) else {
        return Vec::new();
    };
    let mut items = sequencer::lisp_host::load_instrument_preset_names(&name)
        .unwrap_or_default();
    items.sort();
    items
}

/// The subset of [`visible_preset_items_for_track`] the user saved themselves,
/// which the Presets tab lists under Library instead of Factory.
pub(crate) fn visible_user_preset_items_for_track(app: &app::App, track: usize) -> Vec<String> {
    if app.graph.track_instrument_types.get(track)
        == Some(&sequencer::sequencer::InstrumentType::Rack)
    {
        return sequencer::project::list_rack_presets_by_tier()
            .map(|(_, user)| user)
            .unwrap_or_default();
    }
    if !has_instrument_presets(app, track) {
        return Vec::new();
    }
    let Some(name) = current_custom_instrument_name(app, track) else {
        return Vec::new();
    };
    sequencer::lisp_host::load_user_instrument_preset_names(&name).unwrap_or_default()
}

/// Whether `track` plays an instrument that can have a preset bank: a custom
/// instrument, or any track with an engine. Without this an empty or
/// modulator track's NAME is looked up as an instrument, and a name with no
/// bank costs a recursive walk of every instrument directory (~30ms) on each
/// sidebar sync.
fn has_instrument_presets(app: &app::App, track: usize) -> bool {
    app.graph.track_instrument_types.get(track)
        == Some(&sequencer::sequencer::InstrumentType::Custom)
        || matches!(app.graph.track_engine_ids.get(track), Some(Some(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_project_recency_windows() {
        let now = UNIX_EPOCH + Duration::from_secs(60 * 60 * 24 * 40);

        assert_eq!(
            format_project_recency_at(now, Some(now - Duration::from_secs(25 * 60))),
            "25 min ago"
        );
        assert_eq!(
            format_project_recency_at(now, Some(now - Duration::from_secs(5 * 60 * 60))),
            "5 hours ago"
        );
        assert_eq!(
            format_project_recency_at(now, Some(now - Duration::from_secs(12 * 86_400))),
            "12 days ago"
        );
        assert_eq!(
            format_project_recency_at(now, Some(UNIX_EPOCH)),
            "1970-01-01"
        );
    }

    /// eseq-mj8: Modulator / Drum Rack / Instrument Rack drag like Sampler and
    /// every saved instrument does.
    #[test]
    fn every_builtin_instrument_row_is_draggable() {
        for item in BUILTIN_INSTRUMENTS {
            let Value::Map(leaf) = builtin_instrument_leaf(item) else {
                panic!("builtin leaf should be a map");
            };
            assert_eq!(
                leaf.get("draggable").map(|value| value.borrow().clone()),
                Some(Value::Bool(true)),
                "{} should be draggable",
                item.name
            );
            assert_eq!(
                leaf.get("kind").map(|value| value.borrow().clone()),
                Some(Value::String("builtin-instrument".to_string())),
                "{} must carry the kind the drop handlers dispatch on",
                item.name
            );
        }
    }

    fn sample_browser_db() -> SampleDb {
        let db = SampleDb::open_in_memory().expect("open db");
        db.connection()
            .execute(
                "INSERT INTO samples(hash, title) VALUES ('aaa111', 'Kick 808')",
                [],
            )
            .expect("sample");
        db.connection()
            .execute(
                "INSERT INTO samples(hash, title) VALUES ('bbb222', 'Kick 909')",
                [],
            )
            .expect("sample");
        db.connection()
            .execute(
                "INSERT INTO samples(hash, title) VALUES ('ccc333', 'Snare')",
                [],
            )
            .expect("sample");
        db.add_tag("aaa111", "kick").expect("tag");
        db.add_tag("aaa111", "808").expect("tag");
        db.add_tag("bbb222", "kick").expect("tag");
        db.add_tag("bbb222", "909").expect("tag");
        db.add_tag("ccc333", "snare").expect("tag");
        db
    }

    fn sample(hash: &str, title: Option<&str>, tags: &[&str]) -> SampleRow {
        SampleRow {
            hash: hash.to_string(),
            title: title.map(str::to_string),
            favorited: false,
            tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
            origins: Vec::new(),
            available: true,
        }
    }

    fn sample_browser_item_labels(value: &Value) -> Vec<String> {
        let Value::Map(result) = value else {
            panic!("browser result should be a map");
        };
        let items = result.get("items").expect("items").borrow();
        let Value::List(items) = &*items else {
            panic!("items should be a list");
        };
        items
            .iter()
            .filter_map(|item| {
                let item = item.borrow();
                let Value::Map(map) = &*item else {
                    return None;
                };
                map.get("label").and_then(|label| match &*label.borrow() {
                    Value::String(label) => Some(label.clone()),
                    _ => None,
                })
            })
            .collect()
    }

    fn top_level_tree_labels(value: &Value) -> Vec<String> {
        let Value::List(items) = value else {
            panic!("tree should be a list");
        };
        items
            .iter()
            .filter_map(|item| {
                let item = item.borrow();
                let Value::Map(map) = &*item else {
                    return None;
                };
                map.get("label").and_then(|label| match &*label.borrow() {
                    Value::String(label) => Some(label.clone()),
                    _ => None,
                })
            })
            .collect()
    }

    #[test]
    fn factory_instrument_categories_preserve_ids_and_hide_deprecated() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../content/instruments");
        // Deprecated instruments need no category: they never reach the tree.
        let visible = |categorized| {
            prune_deprecated_instrument_nodes(
                build_instrument_tree_nodes(&root, &root, categorized).unwrap(),
                &|_| false,
            )
        };
        let original = visible(false);
        let grouped = visible(true);
        fn names(items: &[InstrumentTreeNode]) -> Vec<String> {
            let mut result = Vec::new();
            for item in items {
                if let Some(name) = &item.name { result.push(name.clone()); }
                result.extend(names(&item.children));
            }
            result.sort();
            result
        }
        assert_eq!(names(&grouped), names(&original), "every original load/drag id occurs exactly once");
        for label in ["Drums", "Physical Models"] {
            let folder = grouped.iter().find(|item| item.label == label).unwrap();
            assert!(!folder.children.is_empty());
            for category in &folder.children {
                assert!(category.name.is_none(), "uncategorized factory instrument: {}", category.label);
                assert!(category.folder.is_none(), "categories are not filesystem drop targets");
                assert!(!category.children.is_empty());
                assert!(category.children.iter().all(|item| item.name.is_some() && item.children.is_empty()));
            }
        }
        // Synths groups only the families with a shared lineage (the
        // Mutable Instruments ports, the Monomachine-inspired machines); the
        // rest stay flat beside those groups.
        let synths = grouped.iter().find(|item| item.label == "Synths").unwrap();
        let group = |label: &str| {
            let node = synths.children.iter().find(|item| item.label == label)
                .unwrap_or_else(|| panic!("missing Synths category {label}"));
            assert!(node.name.is_none() && node.folder.is_none());
            node.children.iter().map(|item| item.label.as_str()).collect::<Vec<_>>()
        };
        assert_eq!(group("Mutable Instruments"), ["Beads", "Elements", "Plaits", "Rings"]);
        assert_eq!(group("Machines"), ["Grit", "Melt", "Vox"]);
        assert_eq!(group("Felucca"), ["Felucca CZ", "Felucca FM6"]);
        assert!(synths.children.iter().any(|item| item.label == "Digi Wave" && item.name.is_some()));
        let original_synths = original.iter().find(|item| item.label == "Synths").unwrap();
        assert_eq!(names(&synths.children), names(&original_synths.children));
        // Hidden, never deleted: still on disk, absent from the browser.
        let all = names(&grouped);
        for hidden in ["Synths/Poseidon/", "Drums/Latent Kick/", "Drums/Latent Kick Morph/",
                       "Physical Models/PM Hi-Hat/", "Physical Models/PM Ride/", "Drums/PM Tabla/"] {
            assert!(root.join(hidden).join("dsp.lisp").exists(), "{hidden} must stay on disk");
            assert!(!all.contains(&hidden.to_string()), "{hidden} should be hidden");
        }
        for kept in ["Drums/PM Ride Kit/", "Drums/PM Bongos/", "Physical Models/PM Piano/", "Physical Models/PM Flute/"] {
            assert!(all.contains(&kept.to_string()), "{kept} should stay listed");
        }
    }

    fn category_test_items() -> Vec<InstrumentTreeNode> {
        ["First", "Second", "Unlisted"].into_iter().map(|label| InstrumentTreeNode {
            label: label.into(), name: Some(format!("Drums/{label}/")),
            folder: None, deprecated: false, children: Vec::new(),
        }).collect()
    }

    #[test]
    fn instrument_categories_keep_unlisted_items_and_searchable_members() {
        let categories = serde_json::from_str(r#"{"version":1,"groups":[
            {"label":"Family","instruments":["First","Second"]}
        ]}"#).unwrap();
        let grouped = group_instrument_tree_nodes(category_test_items(), categories).unwrap();
        assert_eq!(grouped.len(), 2);
        assert_eq!(grouped[1].name.as_deref(), Some("Drums/Unlisted/"));
        let family = filter_instrument_tree_nodes(&grouped, "family");
        assert_eq!(family.len(), 1);
        assert_eq!(family[0].children.len(), 2, "category search includes its members");
        let first = filter_instrument_tree_nodes(&grouped, "first");
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].label, "Family");
        assert_eq!(first[0].children.len(), 1);
        assert_eq!(first[0].children[0].name.as_deref(), Some("Drums/First/"));
        let value = instrument_tree_nodes_to_value(&family);
        let Value::List(items) = value else { panic!("tree list"); };
        let Value::Map(folder) = &*items[0].borrow() else { panic!("category map"); };
        assert_eq!(*folder["drop-target"].borrow(), Value::Bool(false));
        assert!(!folder.contains_key("folder"));

        // A flat First.lisp and a directory First can coexist. Only the
        // instrument belongs to the category; a same-label directory stays put.
        let mut items = category_test_items();
        items.push(InstrumentTreeNode {
            label: "First".into(), name: None, folder: Some("Drums/First".into()), deprecated: false,
            children: Vec::new(),
        });
        let categories = serde_json::from_str(r#"{"version":1,"groups":[
            {"label":"Family","instruments":["First","Second"]}
        ]}"#).unwrap();
        let grouped = group_instrument_tree_nodes(items, categories).unwrap();
        assert_eq!(grouped[0].children.len(), 2);
        assert_eq!(grouped[2].folder.as_deref(), Some("Drums/First"));
    }

    #[test]
    fn instrument_categories_reject_invalid_definitions_with_file_context() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".categories.json");
        assert_eq!(apply_instrument_categories(category_test_items(), dir.path()).unwrap().len(), 3);
        let cases = [
            (r#"{"version":2,"groups":[]}"#, "unsupported category version"),
            (r#"{"version":1,"groups":[{"label":"Family","instruments":["Missing"]}]}"#, "Missing"),
            (r#"{"version":1,"groups":[{"label":"Family","instruments":["First","First"]}]}"#, "more than one category"),
            (r#"{"version":1,"groups":[{"label":"First","instruments":["Second"]}]}"#, "duplicate category"),
            (r#"{"version":1,"groups":[{"label":"Family","instruments":[]}]}"#, "no instruments"),
            (r#"{"version":1,"groups":[{"label":"../Family","instruments":["First"]}]}"#, "invalid category label"),
            (r#"{"version":1,"groups":[],"typo":true}"#, "unknown field"),
            ("{", "EOF"),
        ];
        for (source, expected) in cases {
            std::fs::write(&path, source).unwrap();
            let error = apply_instrument_categories(category_test_items(), dir.path()).err().expect("invalid categories fail");
            assert!(error.contains(expected), "{error}");
            assert!(error.contains(&path.display().to_string()), "diagnostic identifies the file: {error}");
        }
    }

    #[test]
    fn deprecated_instruments_leave_the_tree_categories_and_search_unless_favorited() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let drums = root.join("Drums");
        for name in ["Zz Old Kick", "Zz New Kick"] {
            std::fs::create_dir_all(drums.join(name)).unwrap();
            std::fs::write(drums.join(name).join("dsp.lisp"), "(out 0)").unwrap();
        }
        std::fs::write(
            drums.join("Zz Old Kick/instrument.json"),
            r#"{"version":1,"run_mode":"instrument","deprecated":true,"replaced_by":"Drums/Zz New Kick"}"#,
        )
        .unwrap();
        std::fs::write(drums.join("Zz Old Hat.lisp"), "(out 0)").unwrap();
        std::fs::write(
            drums.join("Zz Old Hat.instrument.json"),
            r#"{"version":1,"run_mode":"instrument","deprecated":true}"#,
        )
        .unwrap();
        std::fs::write(
            drums.join(".categories.json"),
            r#"{"version":1,"groups":[
                {"label":"Kicks","instruments":["Zz Old Kick","Zz New Kick"]},
                {"label":"Legacy","instruments":["Zz Old Hat"]}
            ]}"#,
        )
        .unwrap();
        let factory = sequencer::app_paths::ContentTier::Factory;
        fn labels(items: &[InstrumentTreeNode], out: &mut Vec<String>) {
            for item in items {
                out.push(item.label.clone());
                labels(&item.children, out);
            }
        }

        let none = std::collections::BTreeSet::new();
        let nodes = instrument_tier_nodes(root, false, &factory, None, &none).unwrap();
        let mut seen = Vec::new();
        labels(&nodes, &mut seen);
        assert_eq!(seen, ["Drums", "Kicks", "Zz New Kick"], "deprecated rows and emptied categories are gone");
        assert!(filter_instrument_tree_nodes(&nodes, "old").is_empty(), "search cannot find them");

        let favorites: std::collections::BTreeSet<String> =
            ["factory:Drums/Zz Old Kick".to_string()].into();
        let nodes = instrument_tier_nodes(root, false, &factory, None, &favorites).unwrap();
        let kept = retain_favorite_instrument_nodes(&nodes, &favorites, Some(&factory));
        let mut seen = Vec::new();
        labels(&kept, &mut seen);
        assert_eq!(seen, ["Drums", "Kicks", "Zz Old Kick"], "a favorite never silently disappears");
        let Value::List(items) = instrument_tree_nodes_to_value(&kept) else { panic!("tree list") };
        let drums_row = items[0].borrow();
        let Value::Map(drums_row) = &*drums_row else { panic!("folder map") };
        let Value::List(groups) = &*drums_row["children"].borrow() else { panic!("children") };
        let Value::Map(kicks) = &*groups[0].borrow() else { panic!("category map") };
        let Value::List(kicks) = &*kicks["children"].borrow() else { panic!("children") };
        let Value::Map(old) = &*kicks[0].borrow() else { panic!("leaf map") };
        assert_eq!(*old["label"].borrow(), Value::String("Zz Old Kick (deprecated)".into()));
        assert_eq!(*old["name"].borrow(), Value::String("Drums/Zz Old Kick/".into()));
    }

    #[test]
    fn instrument_tree_places_unique_project_engines_between_builtins_and_library() {
        let tree = build_instrument_tree_value(
            "",
            &["drums/3d-drum/".to_string(), "drums/3d-drum/".to_string()],
            "",
        ).unwrap();
        let labels = top_level_tree_labels(&tree);

        assert_eq!(
            &labels[..7],
            &[
                "Built-in",
                "Sampler",
                "Modulator",
                "Drum Rack",
                "Instrument Rack",
                "Engines",
                "3d-drum",
            ]
        );
        assert_eq!(labels.iter().filter(|label| *label == "3d-drum").count(), 1);
    }

    #[test]
    fn instrument_tree_favorites_only_keeps_hearted_rows_in_their_folders() {
        let nodes = vec![
            InstrumentTreeNode {
                label: "Kicks".to_string(),
                name: None,
                folder: Some("Kicks".to_string()), deprecated: false,
                children: vec![
                    InstrumentTreeNode {
                        label: "Kick 1".to_string(),
                        name: Some("Kicks/Kick 1/".to_string()),
                        folder: None, deprecated: false,
                        children: Vec::new(),
                    },
                    InstrumentTreeNode {
                        label: "Kick 2".to_string(),
                        name: Some("Kicks/Kick 2/".to_string()),
                        folder: None, deprecated: false,
                        children: Vec::new(),
                    },
                ],
            },
            InstrumentTreeNode {
                label: "Snares".to_string(),
                name: None,
                folder: Some("Snares".to_string()), deprecated: false,
                children: vec![InstrumentTreeNode {
                    label: "Snare".to_string(),
                    name: Some("Snares/Snare/".to_string()),
                    folder: None, deprecated: false,
                    children: Vec::new(),
                }],
            },
        ];
        let favorites: std::collections::BTreeSet<String> = ["user:Kicks/Kick 2".to_string()].into();
        let kept = retain_favorite_instrument_nodes(&nodes, &favorites, Some(&sequencer::app_paths::ContentTier::User));

        assert_eq!(kept.len(), 1, "a folder with no favorite disappears");
        assert_eq!(kept[0].label, "Kicks");
        assert_eq!(kept[0].children.len(), 1);
        assert_eq!(kept[0].children[0].name.as_deref(), Some("Kicks/Kick 2/"));
    }

    #[test]
    fn instrument_tree_hearts_favorites_and_favorites_only_drops_builtins() {
        // Engines rows carry the project's qualified id; the stored key is
        // the canonical one, with no trailing slash.
        let engines = ["user:Kicks/3d-drum/".to_string(), "user:Studies/Other".to_string()];
        let favorites: std::collections::BTreeSet<String> = ["user:Kicks/3d-drum".to_string()].into();
        let field = |tree: &Value, label: &str, key: &str| {
            let Value::List(items) = tree else { panic!("tree should be a list") };
            items.iter().find_map(|item| match &*item.borrow() {
                Value::Map(map)
                    if map.get("label").map(|v| v.borrow().clone())
                        == Some(Value::String(label.to_string())) =>
                {
                    Some(map.get(key).map(|v| v.borrow().clone()))
                }
                _ => None,
            })
        };

        let all = build_instrument_tree_value_with_favorites("", &engines, "", &favorites, false).unwrap();
        assert_eq!(field(&all, "3d-drum", "status-icon"), Some(Some(Value::Keyword("heart".into()))));
        assert_eq!(field(&all, "Other", "status-icon"), Some(None));
        assert_eq!(
            field(&all, "Other", "favorite-id"),
            Some(Some(Value::String("user:Studies/Other".into())))
        );

        let only = build_instrument_tree_value_with_favorites("", &engines, "", &favorites, true).unwrap();
        let labels = top_level_tree_labels(&only);
        assert!(!labels.iter().any(|label| label == "Built-in"));
        assert!(labels.iter().any(|label| label == "3d-drum"));
        assert!(!labels.iter().any(|label| label == "Other"));
    }

    /// Instrument rows carry their presets as `instrument-preset` children.
    /// Found by its own name an instrument lists every preset but stays
    /// closed; found through a preset name it lists only the matches, open.
    #[test]
    fn instrument_rows_nest_their_presets_and_search_finds_presets() {
        fn find_instrument(items: &Value, id: &str) -> Option<HashMap<String, Value>> {
            let Value::List(items) = items else { return None };
            items.iter().find_map(|item| {
                let Value::Map(map) = &*item.borrow() else { return None };
                let get = |key: &str| map.get(key).map(|v| v.borrow().clone());
                if get("instrument-id") == Some(Value::String(id.to_string())) {
                    return Some(map.iter().map(|(k, v)| (k.clone(), v.borrow().clone())).collect());
                }
                get("children").and_then(|children| find_instrument(&children, id))
            })
        }
        fn preset_labels(row: &HashMap<String, Value>) -> Vec<String> {
            let Some(Value::List(children)) = row.get("children") else { return Vec::new() };
            children
                .iter()
                .map(|child| {
                    let Value::Map(map) = &*child.borrow() else { panic!("preset row") };
                    assert_eq!(map.get("kind").map(|v| v.borrow().clone()), Some(Value::String("instrument-preset".into())));
                    match map.get("preset").map(|v| v.borrow().clone()) {
                        Some(Value::String(preset)) => preset,
                        other => panic!("preset field: {other:?}"),
                    }
                })
                .collect()
        }
        let id = "factory:Synths/Beads";
        let presets = sequencer::lisp_host::load_instrument_preset_names(id).unwrap();
        // A preset whose name the instrument's own name does not contain.
        let target = presets
            .iter()
            .find(|name| !name.to_lowercase().contains("beads") && name.len() > 4)
            .expect("Beads ships presets");
        let preset_query = target.to_lowercase();
        let matching: Vec<String> = {
            let mut names: Vec<String> =
                presets.iter().filter(|name| name.to_lowercase().contains(&preset_query)).cloned().collect();
            names.sort_by_key(|name| name.to_lowercase());
            names
        };

        let all = build_instrument_tree_value("", &[], "factory").unwrap();
        let row = find_instrument(&all, id).expect("Beads row");
        assert_eq!(row.get("activate-parent"), Some(&Value::Bool(true)));
        assert_eq!(preset_labels(&row).len(), presets.len());

        let by_name = build_instrument_tree_value("beads", &[], "factory").unwrap();
        let row = find_instrument(&by_name, id).expect("found by name");
        assert_eq!(preset_labels(&row).len(), presets.len(), "every preset");
        assert_eq!(row.get("auto-expand"), Some(&Value::Bool(false)), "closed");

        let by_preset = build_instrument_tree_value(&preset_query, &[], "factory").unwrap();
        let row = find_instrument(&by_preset, id).expect("found through its preset");
        assert_eq!(preset_labels(&row), matching, "only the matching presets");
        assert_eq!(row.get("auto-expand"), None, "open under the search");
    }

    #[test]
    fn instrument_tree_origin_filter_hides_the_other_tier() {
        let labels_for = |origin: &str| top_level_tree_labels(&build_instrument_tree_value("", &[], origin).unwrap());
        let both = labels_for("");
        let factory_only = labels_for("factory");
        let library_only = labels_for("user");

        assert!(both.iter().any(|label| label == "Factory"));
        assert!(factory_only.iter().any(|label| label == "Factory"));
        assert!(!factory_only.iter().any(|label| label == "Library"));
        assert!(!library_only.iter().any(|label| label == "Factory"));
        // Built-ins are not a tier: the filter never hides them.
        for labels in [&both, &factory_only, &library_only] {
            assert_eq!(labels[0], "Built-in");
        }
    }

    #[test]
    fn instrument_tree_factory_folders_keep_icon_without_folder_id() {
        let mut nodes = vec![InstrumentTreeNode {
            label: "Drums".to_string(),
            name: None,
            folder: Some("Drums".to_string()), deprecated: false,
            children: vec![InstrumentTreeNode {
                label: "Kick".to_string(),
                name: Some("Drums/Kick/".to_string()),
                folder: None, deprecated: false,
                children: Vec::new(),
            }],
        }];
        clear_instrument_folder_ids(&mut nodes);
        let Value::List(items) = instrument_tree_nodes_to_value(&nodes) else {
            panic!("instrument tree should be a list");
        };
        let folder = items[0].borrow();
        let Value::Map(folder) = &*folder else {
            panic!("folder should be a map");
        };
        assert!(folder.get("folder").is_none());
        assert_eq!(
            folder.get("drop-target").map(|value| value.borrow().clone()),
            Some(Value::Bool(false)),
            "a folder without a movable id must not accept drops"
        );
        assert_eq!(
            folder.get("kind").map(|value| value.borrow().clone()),
            Some(Value::String("folder".to_string()))
        );
        assert_eq!(
            folder.get("icon").map(|value| value.borrow().clone()),
            Some(Value::Keyword("folder".to_string()))
        );
    }

    #[test]
    fn instrument_tree_assigns_piano_and_folder_icons() {
        let value = instrument_tree_nodes_to_value(&[
            InstrumentTreeNode {
                label: "Folder".to_string(),
                name: None,
                folder: Some("folder".to_string()), deprecated: false,
                children: Vec::new(),
            },
            InstrumentTreeNode {
                label: "My Instrument".to_string(),
                name: Some("folder/my-instrument/".to_string()),
                folder: None, deprecated: false,
                children: Vec::new(),
            },
        ]);
        let Value::List(items) = value else {
            panic!("instrument tree should be a list");
        };
        let folder = items[0].borrow();
        let instrument = items[1].borrow();
        let Value::Map(folder) = &*folder else {
            panic!("folder should be a map");
        };
        let Value::Map(instrument) = &*instrument else {
            panic!("instrument should be a map");
        };

        assert_eq!(
            folder.get("icon").map(|value| value.borrow().clone()),
            Some(Value::Keyword("folder".to_string()))
        );
        assert_eq!(
            instrument.get("icon").map(|value| value.borrow().clone()),
            Some(Value::Keyword("piano".to_string()))
        );
    }

    #[test]
    fn preset_tree_assigns_piano_icons_to_filtered_rows() {
        let presets = list_value([
            Value::String("Brutal Fifths".to_string()),
            Value::String("Galactic Pad".to_string()),
        ]);
        let tree = build_preset_tree_from_list(Some(&presets), "brutal", "", None);
        let Value::List(items) = tree else {
            panic!("preset tree should be a list");
        };
        assert_eq!(items.len(), 1);
        let item = items[0].borrow();
        let Value::Map(item) = &*item else {
            panic!("preset row should be a map");
        };

        assert_eq!(
            item.get("icon").map(|value| value.borrow().clone()),
            Some(Value::Keyword("piano".to_string()))
        );
    }

    #[test]
    fn preset_tree_splits_factory_and_library_sections() {
        let presets = list_value(["Bright", "Dark", "Mine"].map(|name| Value::String(name.to_string())));
        let user = list_value([Value::String("Mine".to_string())]);
        let tree = build_preset_tree_from_list(Some(&presets), "", "synth", Some(&user));
        assert_eq!(
            top_level_tree_labels(&tree),
            vec!["Factory", "Bright", "Dark", "Library", "Mine"]
        );

        // Searching away every Library preset drops its header.
        let tree = build_preset_tree_from_list(Some(&presets), "dark", "synth", Some(&user));
        assert_eq!(top_level_tree_labels(&tree), vec!["Factory", "Dark"]);
    }

    #[test]
    fn audio_effect_tree_omits_empty_tier_headers() {
        let tree = build_audio_effect_tree_in_roots("", vec!["EQ8".to_string()], &[]);
        assert_eq!(top_level_tree_labels(&tree), vec!["Built-in", "EQ8"]);
    }

    #[test]
    fn audio_effect_tree_groups_folders_across_factory_library_and_packages() {
        let dir = tempfile::tempdir().unwrap();
        let factory = dir.path().join("factory");
        let user = dir.path().join("user");
        let pkg_a = dir.path().join("packages/alec.fx/effects");
        let pkg_z = dir.path().join("packages/zed.pack/effects");
        let write_fx = |root: &Path, rel: &str| {
            let folder = root.join(rel);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("dsp.lisp"), "(out (in 1) 1)").unwrap();
        };
        write_fx(&factory, "lexilush");
        write_fx(&factory, "Spectral/bloom");
        write_fx(&user, "mine");
        write_fx(&user, "Analog/Neve1073");
        write_fx(&user, "Analog/Tape");
        // Helper file inside an effect folder must not show up as an effect.
        std::fs::write(user.join("Analog/Tape/helper.lisp"), "(def x 1)").unwrap();
        // Empty folder is omitted.
        std::fs::create_dir_all(user.join("EmptyFolder")).unwrap();
        write_fx(&pkg_a, "verb");
        write_fx(&pkg_a, "chains/comp");
        write_fx(&pkg_z, "gate");

        let roots = vec![
            sequencer::app_paths::ContentRoot {
                tier: sequencer::app_paths::ContentTier::Factory,
                path: factory,
            },
            sequencer::app_paths::ContentRoot {
                tier: sequencer::app_paths::ContentTier::User,
                path: user,
            },
            sequencer::app_paths::ContentRoot {
                tier: sequencer::app_paths::ContentTier::Package("alec.fx".into()),
                path: pkg_a,
            },
            sequencer::app_paths::ContentRoot {
                tier: sequencer::app_paths::ContentTier::Package("zed.pack".into()),
                path: pkg_z,
            },
        ];

        let tree = build_audio_effect_tree_in_roots("", Vec::new(), &roots);
        assert_eq!(
            top_level_tree_labels(&tree),
            vec![
                "Factory",
                "Spectral",
                "lexilush",
                "Library",
                "Analog",
                "mine",
                "alec/fx",
                "chains",
                "verb",
                "zed/pack",
                "gate",
            ]
        );

        let Value::List(items) = &tree else { panic!("tree is a list") };
        let field = |val: &Value, key: &str| match val {
            Value::Map(map) => map.get(key).map(|v| v.borrow().clone()),
            _ => None,
        };

        // Factory folders are read-only (no :folder, :drop-target false).
        let spectral = items[1].borrow().clone();
        assert_eq!(field(&spectral, "kind"), Some(Value::String("folder".into())));
        assert_eq!(field(&spectral, "icon"), Some(Value::Keyword("folder".into())));
        assert_eq!(field(&spectral, "folder"), None);
        assert_eq!(field(&spectral, "drop-target"), Some(Value::Bool(false)));

        // Library folders carry their movable :folder id and contain leaf rows
        // whose :label is the leaf and :name is the relative path.
        let analog = items[4].borrow().clone();
        assert_eq!(field(&analog, "kind"), Some(Value::String("folder".into())));
        assert_eq!(field(&analog, "folder"), Some(Value::String("Analog".into())));
        let Some(Value::List(analog_children)) = field(&analog, "children") else {
            panic!("Analog folder should have children");
        };
        assert_eq!(analog_children.len(), 2);
        let neve = analog_children[0].borrow().clone();
        assert_eq!(field(&neve, "label"), Some(Value::String("Neve1073".into())));
        assert_eq!(field(&neve, "name"), Some(Value::String("Analog/Neve1073".into())));
        assert_eq!(field(&neve, "kind"), Some(Value::String("custom-audio-effect".into())));

        // Package folders are read-only and qualify their children's :name.
        let chains = items[7].borrow().clone();
        assert_eq!(field(&chains, "folder"), None);
        assert_eq!(field(&chains, "drop-target"), Some(Value::Bool(false)));
        let Some(Value::List(chain_children)) = field(&chains, "children") else {
            panic!("chains folder should have children");
        };
        let comp = chain_children[0].borrow().clone();
        assert_eq!(field(&comp, "label"), Some(Value::String("comp".into())));
        assert_eq!(field(&comp, "name"), Some(Value::String("pkg:alec.fx/chains/comp".into())));

        // Searching by folder name keeps the folder and all its children, without headers.
        let by_folder = build_audio_effect_tree_in_roots("analog", Vec::new(), &roots);
        assert_eq!(top_level_tree_labels(&by_folder), vec!["Analog"]);
        let Value::List(by_folder_items) = &by_folder else { panic!("list") };
        let Some(Value::List(matched_children)) = field(&by_folder_items[0].borrow(), "children") else {
            panic!("matched Analog folder should retain children");
        };
        assert_eq!(matched_children.len(), 2);

        // Searching by effect name keeps its parent folder wrapper with only the match.
        let by_effect = build_audio_effect_tree_in_roots("comp", Vec::new(), &roots);
        assert_eq!(top_level_tree_labels(&by_effect), vec!["chains"]);
    }

    #[test]
    fn effect_leaves_carry_browser_icons() {
        let audio = effect_leaf("EQ8".to_string(), "builtin-audio-effect");
        let midi = effect_leaf("Arp".to_string(), "midi-effect");
        let icon = |value: &Value| match value {
            Value::Map(map) => map.get("icon").map(|value| value.borrow().clone()),
            _ => None,
        };
        assert_eq!(icon(&audio), Some(Value::Keyword("drop".to_string())));
        assert_eq!(icon(&midi), Some(Value::Keyword("note-arrow".to_string())));
    }

    #[test]
    fn audio_effect_tree_sorts_builtins_case_insensitively() {
        let tree = build_audio_effect_tree_in_roots(
            "",
            vec![
                "Tape".to_string(),
                "filterbank".to_string(),
                "Filter Table".to_string(),
                "Filter".to_string(),
            ],
            &[],
        );
        assert_eq!(
            top_level_tree_labels(&tree),
            vec!["Built-in", "Filter", "Filter Table", "filterbank", "Tape"]
        );
    }

    #[test]
    fn db_sample_tree_groups_by_primary_category_with_other_fallback() {
        let nodes = sample_rows_to_tree_nodes(
            vec![
                sample("ccc333", Some("Pad"), &["instruments"]),
                sample("aaa111", Some("Kick"), &["drums", "dark"]),
                sample("bbb222", Some("Texture"), &["weird"]),
            ],
            true,
        );

        assert_eq!(nodes.len(), 3);
        assert_eq!(nodes[0].label, "drums");
        assert_eq!(nodes[0].children[0].label, "Kick");
        assert_eq!(nodes[1].label, "instruments");
        assert_eq!(nodes[1].children[0].label, "Pad");
        assert_eq!(nodes[2].label, "other");
        assert_eq!(
            nodes[2].children[0].path.as_deref(),
            Some("samples/bbb222.wav")
        );
    }

    #[test]
    fn db_sample_tree_flattened_results_use_hash_when_title_is_empty() {
        let nodes = sample_rows_to_tree_nodes(
            vec![
                sample("bbb222", Some("  "), &["drums"]),
                sample("aaa111", Some("Alpha"), &["drums"]),
            ],
            false,
        );

        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].label, "Alpha");
        assert_eq!(nodes[0].path.as_deref(), Some("samples/aaa111.wav"));
        assert_eq!(nodes[1].label, "bbb222");
        assert_eq!(nodes[1].path.as_deref(), Some("samples/bbb222.wav"));
    }

    #[test]
    fn db_sample_browser_returns_flat_items_and_adjacent_tag_chips() {
        let db = sample_browser_db();

        let Value::Map(result) =
            build_sample_browser_value_from_db(&db, "", &["kick"]).expect("browser")
        else {
            panic!("browser result should be a map");
        };
        let tags = result.get("tags").expect("tags").borrow();
        let Value::List(tags) = &*tags else {
            panic!("tags should be a list");
        };
        let tag_names: Vec<String> = tags
            .iter()
            .filter_map(|tag| {
                let tag = tag.borrow();
                let Value::Map(map) = &*tag else {
                    return None;
                };
                map.get("name").and_then(|name| match &*name.borrow() {
                    Value::String(name) => Some(name.clone()),
                    _ => None,
                })
            })
            .collect();
        assert!(tag_names.contains(&"kick".to_string()));
        assert!(tag_names.contains(&"808".to_string()));
        assert!(tag_names.contains(&"909".to_string()));

        let items = result.get("items").expect("items").borrow();
        let Value::List(items) = &*items else {
            panic!("items should be a list");
        };
        assert_eq!(items.len(), 2);
    }

    #[test]
    fn db_sample_browser_lists_the_library_in_the_chosen_order() {
        let db = sample_browser_db();
        let labels = |sort| sample_browser_item_labels(
            &build_sorted_sample_browser_value_from_db(&db, "", &[], sort).expect("browser"));
        assert_eq!(labels(SampleSort::NameAscending), vec!["Kick 808", "Kick 909", "Snare"]);
        assert_eq!(labels(SampleSort::NameDescending), vec!["Snare", "Kick 909", "Kick 808"]);
        // Added in one second, so insertion order decides.
        assert_eq!(labels(SampleSort::Oldest), vec!["Kick 808", "Kick 909", "Snare"]);
        assert_eq!(labels(SampleSort::Newest), vec!["Snare", "Kick 909", "Kick 808"]);
        db.connection()
            .execute("UPDATE samples SET added_at = added_at + 60 WHERE hash = 'aaa111'", [])
            .expect("touch");
        assert_eq!(labels(SampleSort::Newest), vec!["Kick 808", "Snare", "Kick 909"]);
        assert_eq!(SampleSort::parse("added-desc"), SampleSort::Newest);
        assert_eq!(SampleSort::parse("anything else"), SampleSort::NameAscending);
    }

    #[test]
    fn sample_browser_offers_no_factory_or_user_source() {
        let db = sample_browser_db();
        for (hash, origin) in [("aaa111", "user"), ("bbb222", "factory"), ("ccc333", "pkg:acid.tools")] {
            db.connection()
                .execute(
                    "INSERT INTO sample_provenance(sample_id, origin) \
                     SELECT id, ?2 FROM samples WHERE hash = ?1",
                    rusqlite::params![hash, origin],
                )
                .expect("provenance");
        }
        let data = query_sample_browser(&db, "", &[], &[], SampleSort::default()).expect("browser");
        let sources: Vec<&str> = data.origins.iter().map(|origin| origin.name.as_str()).collect();
        assert_eq!(sources, vec!["pkg:acid.tools"]);
        // The row badge names no origin; only an unavailable file is flagged.
        let Value::List(items) = sample_tree_nodes_to_value(&data.items) else { panic!("list") };
        for item in &items {
            let Value::Map(item) = &*item.borrow() else { panic!("map") };
            if let Some(detail) = item.get("detail") {
                assert_eq!(*detail.borrow(), Value::String("Unavailable".to_string()));
            }
        }
    }

    fn settle_sample_browser(browser: &mut DebouncedSampleBrowser) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        while browser.is_pending() {
            browser.poll_ready()?;
            assert!(Instant::now() < deadline, "sample browser worker stalled");
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    #[test]
    fn debounced_sample_browser_waits_for_stable_text_query() {
        let mut browser = DebouncedSampleBrowser::new(sample_browser_db(), Duration::from_millis(100));
        browser.query("", &[]).unwrap();
        settle_sample_browser(&mut browser).unwrap();
        // Neither of these edits may start until the debounce deadline. A
        // tag change replaces them immediately, without querying either one.
        let later = Instant::now() + Duration::from_secs(60);
        browser.query_at("k", &[], &[], SampleSort::default(), later).unwrap();
        browser.query_at("ki", &[], &[], SampleSort::default(), later).unwrap();
        assert!(!browser.poll_ready().unwrap());
        // Still the unfiltered listing: the whole library.
        assert_eq!(sample_browser_item_labels(&browser.cached_value), vec!["Kick 808", "Kick 909", "Snare"]);
        browser.query("", &["kick"]).unwrap();
        settle_sample_browser(&mut browser).unwrap();
        assert_eq!(sample_browser_item_labels(&browser.cached_value), vec!["Kick 808", "Kick 909"]);
    }

    #[test]
    fn debounced_sample_browser_poll_ready_publishes_pending_query() {
        let mut browser = DebouncedSampleBrowser::new(sample_browser_db(), Duration::from_millis(10));
        browser.query("", &[]).unwrap();
        settle_sample_browser(&mut browser).unwrap();
        let pending = browser.query("ki", &[]).unwrap();
        assert_eq!(sample_browser_item_labels(&pending), vec!["Kick 808", "Kick 909", "Snare"],
            "the unfiltered listing shows until the search completes");
        settle_sample_browser(&mut browser).unwrap();
        assert_eq!(sample_browser_item_labels(&browser.query("ki", &[]).unwrap()),
            vec!["Kick 808", "Kick 909"]);
        assert!(!browser.is_pending(), "unchanged filters must reuse the completed result");
    }

    #[test]
    fn debounced_sample_browser_keeps_input_nonblocking_and_rejects_stale_results() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let mut browser = DebouncedSampleBrowser::with_query(Duration::ZERO, move |request| {
            started_tx.send(request.query.clone()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            if request.query == "old-error" { return Err("obsolete failure".to_string()); }
            Ok(SampleBrowserData {
                tags: vec![], origins: vec![], packs: vec![],
                categories: Default::default(),
                items: sample_rows_to_tree_nodes(vec![sample("hash", Some(&request.query), &[])], false),
                origin_labels: HashMap::new(),
            })
        });
        browser.query("old-error", &[]).unwrap();
        assert_eq!(started_rx.recv_timeout(Duration::from_secs(5)).unwrap(), "old-error");
        // The worker is deliberately blocked. Both typing and polling must
        // return without its help, and superseded queued edits must coalesce.
        browser.query("intermediate", &[]).unwrap();
        browser.query("latest", &[]).unwrap();
        assert!(!browser.poll_ready().unwrap());
        release_tx.send(()).unwrap();
        assert_eq!(started_rx.recv_timeout(Duration::from_secs(5)).unwrap(), "latest");
        assert!(!browser.poll_ready().unwrap(), "obsolete errors must not surface");
        assert!(sample_browser_item_labels(&browser.cached_value).is_empty());
        release_tx.send(()).unwrap();
        settle_sample_browser(&mut browser).unwrap();
        assert_eq!(sample_browser_item_labels(&browser.cached_value), vec!["latest"]);
    }

    #[test]
    fn debounced_sample_browser_reports_current_error_and_recovers() {
        let mut browser = DebouncedSampleBrowser::with_query(Duration::ZERO, move |request| {
            if request.query == "bad" { return Err("query failed".to_string()); }
            Ok(SampleBrowserData { tags: vec![], origins: vec![], packs: vec![], categories: Default::default(), items: vec![], origin_labels: HashMap::new() })
        });
        browser.query("bad", &[]).unwrap();
        assert_eq!(settle_sample_browser(&mut browser), Err("query failed".to_string()));
        assert!(!browser.poll_ready().unwrap(), "report each error once");
        browser.query("good", &[]).unwrap();
        settle_sample_browser(&mut browser).unwrap();
    }

    #[test]
    fn debounced_sample_browser_does_not_publish_results_for_cleared_search() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let mut browser = DebouncedSampleBrowser::with_query(Duration::ZERO, move |request| {
            started_tx.send(request.query.clone()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(SampleBrowserData { tags: vec![], origins: vec![], packs: vec![], categories: Default::default(), items: vec![], origin_labels: HashMap::new() })
        });
        browser.query("kick", &[]).unwrap();
        assert_eq!(started_rx.recv_timeout(Duration::from_secs(5)).unwrap(), "kick");
        browser.query("", &[]).unwrap();
        release_tx.send(()).unwrap();
        assert_eq!(started_rx.recv_timeout(Duration::from_secs(5)).unwrap(), "");
        assert!(!browser.poll_ready().unwrap(), "completed obsolete results must stay unpublished");
        assert!(browser.is_pending());
        release_tx.send(()).unwrap();
        settle_sample_browser(&mut browser).unwrap();
    }

    #[test]
    fn db_sample_browser_caps_materialized_results() {
        let db = Rc::new(SampleDb::open_in_memory().expect("open db"));
        for idx in 0..(SAMPLE_BROWSER_MAX_RESULTS + 25) {
            let hash = format!("sample{idx:03}");
            let title = format!("Kick {idx:03}");
            db.connection()
                .execute(
                    "INSERT INTO samples(hash, title) VALUES (?, ?)",
                    rusqlite::params![hash, title],
                )
                .expect("sample");
            db.add_tag(&hash, "kick").expect("tag");
        }

        let labels = sample_browser_item_labels(
            &build_sample_browser_value_from_db(&db, "", &["kick"]).expect("browser"),
        );
        assert_eq!(labels.len(), SAMPLE_BROWSER_MAX_RESULTS);
    }

    fn sample_browser_loading_flag(value: &Value) -> bool {
        let Value::Map(map) = value else {
            return false;
        };
        matches!(map.get("loading").map(|cell| cell.borrow().clone()), Some(Value::Bool(true)))
    }

    #[test]
    fn debounced_sample_browser_prefetch_and_wait_initial_ready_populate_before_first_frame() {
        let mut browser = DebouncedSampleBrowser::new(sample_browser_db(), Duration::from_millis(100));
        assert!(sample_browser_loading_flag(&browser.cached_value));
        browser.prefetch_default();
        assert!(browser.wait_initial_ready(Duration::from_secs(5)).unwrap());
        assert!(!browser.is_pending());
        assert!(!sample_browser_loading_flag(&browser.cached_value));
        assert_eq!(
            sample_browser_item_labels(&browser.cached_value),
            vec!["Kick 808", "Kick 909", "Snare"]
        );
        // A second wait_initial_ready is an immediate no-op.
        assert!(!browser.wait_initial_ready(Duration::from_secs(5)).unwrap());
        // Unchanged queries reuse the cached cells by identity so tree caches hit.
        let first = browser.query("", &[]).unwrap();
        let second = browser.query("", &[]).unwrap();
        let (Value::Map(m1), Value::Map(m2)) = (&first, &second) else {
            panic!("browser maps");
        };
        assert!(Rc::ptr_eq(&m1["items"], &m2["items"]));
    }

    #[test]
    fn debounced_sample_browser_clears_loading_flag_even_when_empty() {
        let mut browser = DebouncedSampleBrowser::with_query(Duration::ZERO, |_request| {
            Ok(SampleBrowserData {
                tags: vec![],
                origins: vec![],
                packs: vec![],
                categories: Default::default(),
                items: vec![],
                origin_labels: HashMap::new(),
            })
        });
        let initial = browser.query("", &[]).unwrap();
        assert!(sample_browser_loading_flag(&initial));
        settle_sample_browser(&mut browser).unwrap();
        let settled = browser.query("", &[]).unwrap();
        assert!(!sample_browser_loading_flag(&settled));
    }

    #[test]
    fn sample_collection_swatches_and_collection_sample_queries_work() {
        let mut db = SampleDb::open_in_memory().expect("db");
        let h1 = "a".repeat(64);
        let h2 = "b".repeat(64);
        let missing = "c".repeat(64);
        db.insert_sample_with_tags(&h1, Some("Zebra Snare"), &[]).unwrap();
        db.insert_sample_with_tags(&h2, Some("Alpha Kick"), &[]).unwrap();

        let p1 = format!("samples/{h1}.wav");
        let p2 = format!("samples/{h2}.wav");
        let p_missing = format!("samples/{missing}.wav");

        let colors = collection_sample_colors_from(
            &db,
            &[(p1.clone(), 3), (p2.clone(), 1), (p_missing.clone(), 5)],
        );
        assert_eq!(colors, vec![1, 3], "only existing samples contribute collection tabs");

        let nodes = collection_sample_nodes_from(&db, &[p1.clone(), p2.clone(), p_missing], "");
        let labels: Vec<&str> = nodes.iter().map(|n| n.label.as_str()).collect();
        assert_eq!(labels, vec!["Alpha Kick", "Zebra Snare"]);

        let filtered = collection_sample_nodes_from(&db, &[p1.clone(), p2.clone()], "kick");
        let filtered_labels: Vec<&str> = filtered.iter().map(|n| n.label.as_str()).collect();
        assert_eq!(filtered_labels, vec!["Alpha Kick"]);

        let palette = [[1.0, 0.2, 0.4], [0.2, 0.8, 0.3]];
        let Value::List(rows) = sample_tree_nodes_to_value_with_colors(
            &nodes,
            &palette,
            |path| (path == p2).then_some(1),
            |_| None,
        ) else {
            panic!("list");
        };
        let Value::Map(first) = &*rows[0].borrow() else { panic!("row 0") };
        let Value::Map(second) = &*rows[1].borrow() else { panic!("row 1") };
        assert!(first.contains_key("swatch"), "collected sample shows a color swatch");
        assert!(!first.contains_key("icon"), "color swatch replaces waveform icon");
        assert_eq!(first["collection"].borrow().clone(), Value::Number(1.0));
        assert!(!second.contains_key("swatch"));
        assert_eq!(second["icon"].borrow().clone(), Value::Keyword("waveform".into()));
        assert_eq!(second["collection"].borrow().clone(), Value::Number(-1.0));
    }

    #[test]
    fn project_browser_filters_by_stars_tags_and_query_and_emits_badges() {
        let now = SystemTime::now();
        let entry = |name: &str, secs_ago: u64| sequencer::project::ProjectListEntry {
            name: name.to_string(),
            modified_at: Some(now - Duration::from_secs(secs_ago)),
        };
        let entries = vec![
            entry("asdf-1", 60),
            entry("untitled-99", 120),
            entry("club-sketch", 180),
        ];

        let mut meta = super::super::project_meta::ProjectMetaStore::default();
        meta.toggle_star("asdf-1");
        meta.toggle_star("club-sketch");
        meta.add_tags_from_input("asdf-1", "techno, 130bpm");
        meta.add_tags_from_input("untitled-99", "ambient");
        meta.add_tags_from_input("club-sketch", "techno, live");

        let labels_of = |value: &Value| -> Vec<String> {
            let Value::Map(map) = value else { panic!("browser map") };
            let Value::List(items) = &*map["items"].borrow() else { panic!("items list") };
            items
                .iter()
                .map(|row| match &*row.borrow() {
                    Value::Map(m) => match &*m["label"].borrow() {
                        Value::String(s) => s.clone(),
                        other => panic!("label {other:?}"),
                    },
                    other => panic!("row {other:?}"),
                })
                .collect()
        };

        // All projects: recency order, star status-icon only on starred rows, tags attached.
        let all = build_project_browser_from_entries(entries.clone(), &meta, "", false, &[]);
        assert_eq!(labels_of(&all), vec!["asdf-1", "untitled-99", "club-sketch"]);
        let Value::Map(all_map) = &all else { panic!("map") };
        assert_eq!(all_map["starred-count"].borrow().clone(), Value::Number(2.0));
        let Value::List(rows) = &*all_map["items"].borrow() else { panic!("list") };
        let Value::Map(row0) = &*rows[0].borrow() else { panic!("row0") };
        let Value::Map(row1) = &*rows[1].borrow() else { panic!("row1") };
        assert_eq!(row0["starred"].borrow().clone(), Value::Bool(true));
        assert_eq!(row0["status-icon"].borrow().clone(), Value::Keyword("star".into()));
        assert_eq!(
            row0["tags"].borrow().clone(),
            list_value([Value::String("techno".into()), Value::String("130bpm".into())])
        );
        assert_eq!(row1["starred"].borrow().clone(), Value::Bool(false));
        assert!(!row1.contains_key("status-icon"));

        // Filter by starred only.
        let starred = build_project_browser_from_entries(entries.clone(), &meta, "", true, &[]);
        assert_eq!(labels_of(&starred), vec!["asdf-1", "club-sketch"]);

        // Filter by tag.
        let techno = build_project_browser_from_entries(
            entries.clone(),
            &meta,
            "",
            false,
            &["techno".to_string()],
        );
        assert_eq!(labels_of(&techno), vec!["asdf-1", "club-sketch"]);

        // Filter by starred + multiple tags.
        let starred_live = build_project_browser_from_entries(
            entries.clone(),
            &meta,
            "",
            true,
            &["techno".to_string(), "live".to_string()],
        );
        assert_eq!(labels_of(&starred_live), vec!["club-sketch"]);

        // Search query matches tag names as well as project names.
        let by_tag_query = build_project_browser_from_entries(entries, &meta, "ambient", false, &[]);
        assert_eq!(labels_of(&by_tag_query), vec!["untitled-99"]);
    }
}
