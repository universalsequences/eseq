//! Instrument and preset tags (docs/instrument-tags-spec.md).
//!
//! Folders say where an instrument lives; tags say what it is and what its
//! presets are for. A preset's effective tags are
//!
//! ```text
//! folder tags ∪ instrument.json tags ∪ preset tags − user removals ∪ user additions
//! ```
//!
//! with query-time implications (`role:kick` → `role:perc`,
//! `synthesis:modal` → `synthesis:physical-model`) applied only when
//! matching, never written back.
//!
//! Factory content is held to the closed [`vocabulary`]; user overlay tags
//! are free-form. The overlay lives in `instrument_tags.json` under
//! `AppPaths::user_data_root`, keyed by tier-qualified instrument id
//! (`factory:Drums/808 Kick`) or `<instrument id>#<preset name>`.

pub mod vocabulary;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

pub use vocabulary::{facet_of, implied_tags, validate_factory_tag, FACETS};

/// Lowercase, trimmed, deduplicated, order kept.
pub fn normalize_tags<'a>(tags: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for tag in tags {
        let tag = tag.trim().to_ascii_lowercase();
        if !tag.is_empty() && !out.contains(&tag) {
            out.push(tag);
        }
    }
    out
}

/// `folder:<slug>` for each folder segment of a logical instrument path
/// (`Physical Models/PM Flute/` → `folder:physical-models`). The last
/// segment is the instrument itself and is not a tag.
pub fn folder_tags(logical: &str) -> Vec<String> {
    let trimmed = logical.trim_end_matches('/');
    let mut segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    segments.pop();
    segments
        .into_iter()
        .map(|segment| format!("folder:{}", slug(segment)))
        .collect()
}

fn slug(text: &str) -> String {
    let mut out = String::new();
    for ch in text.trim().chars() {
        if ch.is_alphanumeric() {
            out.extend(ch.to_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// `tags` plus everything they imply, for matching.
pub fn expand(tags: &[String]) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = tags.iter().cloned().collect();
    for tag in tags {
        for implied in implied_tags(tag) {
            out.insert((*implied).to_string());
        }
    }
    out
}

/// Whether expanded `tags` hold every `all`, at least one `any` (when `any`
/// is non-empty) and no `exclude`.
pub fn matches(tags: &BTreeSet<String>, all: &[String], any: &[String], exclude: &[String]) -> bool {
    all.iter().all(|tag| tags.contains(tag))
        && (any.is_empty() || any.iter().any(|tag| tags.contains(tag)))
        && !exclude.iter().any(|tag| tags.contains(tag))
}

// ── User overlay ────────────────────────────────────────────────────────

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagOverlay {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagOverlayStore {
    #[serde(default)]
    entries: BTreeMap<String, TagOverlay>,
}

impl TagOverlayStore {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|source| serde_json::from_str(&source).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        std::fs::write(path, format!("{json}\n"))
    }

    pub fn get(&self, key: &str) -> Option<&TagOverlay> {
        self.entries.get(key)
    }

    /// `base` minus removals plus additions.
    pub fn apply(&self, key: &str, base: Vec<String>) -> Vec<String> {
        let Some(entry) = self.entries.get(key) else {
            return base;
        };
        let removed = normalize_tags(entry.removed.iter().map(String::as_str));
        let mut out: Vec<String> = base.into_iter().filter(|tag| !removed.contains(tag)).collect();
        for tag in normalize_tags(entry.added.iter().map(String::as_str)) {
            if !out.contains(&tag) {
                out.push(tag);
            }
        }
        out
    }

    /// Adds `tag` to `key`. A tag the source already ships (`shipped`) only
    /// has its removal undone.
    pub fn add(&mut self, key: &str, tag: &str, shipped: &[String]) {
        let Some(tag) = normalize_tags([tag]).pop() else { return };
        let entry = self.entries.entry(key.to_string()).or_default();
        entry.removed.retain(|existing| *existing != tag);
        if !shipped.contains(&tag) && !entry.added.contains(&tag) {
            entry.added.push(tag);
        }
        self.prune(key);
    }

    /// Removes `tag` from `key`: a user addition is dropped, a shipped tag
    /// is hidden.
    pub fn remove(&mut self, key: &str, tag: &str, shipped: &[String]) {
        let Some(tag) = normalize_tags([tag]).pop() else { return };
        let entry = self.entries.entry(key.to_string()).or_default();
        entry.added.retain(|existing| *existing != tag);
        if shipped.contains(&tag) && !entry.removed.contains(&tag) {
            entry.removed.push(tag);
        }
        self.prune(key);
    }

    fn prune(&mut self, key: &str) {
        if self
            .entries
            .get(key)
            .is_some_and(|entry| entry.added.is_empty() && entry.removed.is_empty())
        {
            self.entries.remove(key);
        }
    }
}

pub fn overlay_path() -> PathBuf {
    crate::app_paths::app_paths().user_data_root().join("instrument_tags.json")
}

static OVERLAY_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Moves whenever the user overlay changes, so cached catalogs rebuild.
pub fn overlay_epoch() -> u64 {
    OVERLAY_EPOCH.load(std::sync::atomic::Ordering::Relaxed)
}

fn overlay_cell() -> &'static Mutex<Option<Arc<TagOverlayStore>>> {
    static CELL: OnceLock<Mutex<Option<Arc<TagOverlayStore>>>> = OnceLock::new();
    CELL.get_or_init(|| Mutex::new(None))
}

/// The user overlay, read once and kept until it is edited.
pub fn overlay() -> Arc<TagOverlayStore> {
    let mut guard = overlay_cell().lock().unwrap();
    guard
        .get_or_insert_with(|| Arc::new(TagOverlayStore::load(&overlay_path())))
        .clone()
}

/// Edits the user overlay and persists it (best effort: a failed write keeps
/// the edit for this session).
pub fn edit_overlay(edit: impl FnOnce(&mut TagOverlayStore)) -> Result<(), String> {
    let mut store = overlay().as_ref().clone();
    edit(&mut store);
    let result = store.save(&overlay_path()).map_err(|error| error.to_string());
    *overlay_cell().lock().unwrap() = Some(Arc::new(store));
    OVERLAY_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    result
}

pub fn preset_key(instrument_id: &str, preset: &str) -> String {
    format!("{}#{preset}", instrument_id.trim_end_matches('/'))
}

// ── Catalog ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct TaggedPreset {
    pub name: String,
    /// Tags shipped on the preset itself (before inheritance and overlay).
    pub own_tags: Vec<String>,
    /// Effective tags: instrument effective tags ∪ preset tags, overlaid.
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaggedInstrument {
    /// Tier-qualified id without trailing slash (`factory:Drums/808 Kick`).
    pub id: String,
    /// Logical path as the tree lists it (`Drums/808 Kick/`).
    pub logical: String,
    /// The name `add-track-instrument` loads it by: the logical path for
    /// factory and user instruments, tier-qualified for packages.
    pub load_name: String,
    pub tier: String,
    pub description: Option<String>,
    /// Tags shipped in `instrument.json`.
    pub own_tags: Vec<String>,
    /// Folder ∪ shipped, overlaid.
    pub tags: Vec<String>,
    pub presets: Vec<TaggedPreset>,
}

/// Effective instrument tags from its parts.
pub fn instrument_effective_tags(
    store: &TagOverlayStore,
    id: &str,
    logical: &str,
    own: &[String],
) -> Vec<String> {
    let mut base = folder_tags(logical);
    base.extend(normalize_tags(own.iter().map(String::as_str)));
    store.apply(id.trim_end_matches('/'), normalize_tags(base.iter().map(String::as_str)))
}

/// Effective preset tags from the instrument's effective tags and its own.
pub fn preset_effective_tags(
    store: &TagOverlayStore,
    id: &str,
    preset: &str,
    instrument_tags: &[String],
    own: &[String],
) -> Vec<String> {
    let mut base = instrument_tags.to_vec();
    base.extend(normalize_tags(own.iter().map(String::as_str)));
    store.apply(&preset_key(id, preset), normalize_tags(base.iter().map(String::as_str)))
}

/// Reads one instrument under a content root.
pub fn tagged_instrument(
    store: &TagOverlayStore,
    tier: &crate::app_paths::ContentTier,
    root: &Path,
    logical: &str,
) -> TaggedInstrument {
    let bare = logical.trim_end_matches('/');
    let id = tier.qualify(bare);
    let metadata = if logical.ends_with('/') {
        root.join(bare).join("instrument.json")
    } else {
        root.join(format!("{bare}.instrument.json"))
    };
    let info = crate::lisp_host::read_instrument_tag_info(&metadata).unwrap_or_default();
    let own_tags = normalize_tags(info.tags.iter().map(String::as_str));
    let tags = instrument_effective_tags(store, &id, logical, &own_tags);
    let presets = crate::lisp_host::load_instrument_presets_shared(&id)
        .map(|presets| {
            presets
                .iter()
                .map(|preset| {
                    let own = normalize_tags(preset.tags.iter().map(String::as_str));
                    TaggedPreset {
                        name: preset.name.clone(),
                        tags: preset_effective_tags(store, &id, &preset.name, &tags, &own),
                        own_tags: own,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    TaggedInstrument {
        id,
        logical: logical.to_string(),
        load_name: if tier.is_package() { tier.qualify(logical) } else { logical.to_string() },
        tier: tier.label(),
        description: info.description,
        own_tags,
        tags,
        presets,
    }
}

/// Every listed (non-deprecated) instrument in every content root.
pub fn catalog() -> Vec<TaggedInstrument> {
    let store = overlay();
    let mut out = Vec::new();
    for root in crate::app_paths::app_paths().instrument_roots() {
        let mut names = crate::lisp_host::list_saved_instruments_under(&root.path);
        names.sort();
        for logical in names {
            out.push(tagged_instrument(&store, &root.tier, &root.path, &logical));
        }
    }
    out
}

// ── Query ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct TagQuery {
    pub all: Vec<String>,
    pub any: Vec<String>,
    pub exclude: Vec<String>,
    /// Case-insensitive substring over instrument and preset names and the
    /// instrument description.
    pub text: String,
}

impl TagQuery {
    pub fn normalized(mut self) -> Self {
        self.all = normalize_tags(self.all.iter().map(String::as_str));
        self.any = normalize_tags(self.any.iter().map(String::as_str));
        self.exclude = normalize_tags(self.exclude.iter().map(String::as_str));
        self.text = self.text.trim().to_lowercase();
        self
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SoundHit {
    pub instrument_id: String,
    pub load_name: String,
    /// `None` for an instrument with no presets, matched on its own tags.
    pub preset: Option<String>,
    pub description: Option<String>,
    pub tags: Vec<String>,
}

/// Presets (and preset-less instruments) matching `query`, in catalog order.
pub fn find(catalog: &[TaggedInstrument], query: &TagQuery) -> Vec<SoundHit> {
    let mut hits = Vec::new();
    for instrument in catalog {
        let text_in_instrument = query.text.is_empty()
            || instrument.logical.to_lowercase().contains(&query.text)
            || instrument
                .description
                .as_deref()
                .is_some_and(|text| text.to_lowercase().contains(&query.text));
        if instrument.presets.is_empty() {
            if text_in_instrument
                && matches(&expand(&instrument.tags), &query.all, &query.any, &query.exclude)
            {
                hits.push(SoundHit {
                    instrument_id: instrument.id.clone(),
                    load_name: instrument.load_name.clone(),
                    preset: None,
                    description: instrument.description.clone(),
                    tags: instrument.tags.clone(),
                });
            }
            continue;
        }
        for preset in &instrument.presets {
            let text_ok = text_in_instrument || preset.name.to_lowercase().contains(&query.text);
            if text_ok && matches(&expand(&preset.tags), &query.all, &query.any, &query.exclude) {
                hits.push(SoundHit {
                    instrument_id: instrument.id.clone(),
                    load_name: instrument.load_name.clone(),
                    preset: Some(preset.name.clone()),
                    description: instrument.description.clone(),
                    tags: preset.tags.clone(),
                });
            }
        }
    }
    hits
}

/// Hits as text for an agent: grouped by instrument, description once,
/// each preset with its tags (folders left out), capped at `limit` presets
/// with a count of the rest.
pub fn format_hits(hits: &[SoundHit], limit: usize) -> String {
    if hits.is_empty() {
        return "No sounds match. Loosen the query: drop a tag, or use `any` instead of `all`.\n"
            .to_string();
    }
    let mut out = String::new();
    let mut last: Option<&str> = None;
    for hit in hits.iter().take(limit) {
        if last != Some(hit.instrument_id.as_str()) {
            out.push_str(&format!("\n{}  (load: \"{}\")\n", hit.instrument_id, hit.load_name));
            if let Some(description) = &hit.description {
                out.push_str(&format!("  {description}\n"));
            }
            last = Some(hit.instrument_id.as_str());
        }
        let tags: Vec<&str> = hit
            .tags
            .iter()
            .map(String::as_str)
            .filter(|tag| !tag.starts_with("folder:"))
            .collect();
        match &hit.preset {
            Some(preset) => out.push_str(&format!("  - \"{preset}\"  [{}]\n", tags.join(" "))),
            None => out.push_str(&format!("  (no presets)  [{}]\n", tags.join(" "))),
        }
    }
    if hits.len() > limit {
        out.push_str(&format!("\n…and {} more; narrow the query to see them.\n", hits.len() - limit));
    }
    format!("{} match(es).\n{out}", hits.len())
}

/// Tag → how many presets (or preset-less instruments) carry it, over the
/// whole catalog. Implied tags count too, so `role:perc` counts kicks.
pub fn tag_counts(catalog: &[TaggedInstrument]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for instrument in catalog {
        if instrument.presets.is_empty() {
            for tag in expand(&instrument.tags) {
                *counts.entry(tag).or_insert(0) += 1;
            }
        }
        for preset in &instrument.presets {
            for tag in expand(&preset.tags) {
                *counts.entry(tag).or_insert(0) += 1;
            }
        }
    }
    counts
}

/// Problems with one instrument's shipped tags, for `eseq instrument check`
/// and the factory lint: unknown vocabulary is an error, missing
/// `synthesis:` / `role:` coverage a warning.
#[derive(Debug, Default, Clone)]
pub struct TagReport {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn check_instrument_tags(
    instrument_tags: &[String],
    description: Option<&str>,
    presets: &[(String, Vec<String>)],
) -> TagReport {
    let mut report = TagReport::default();
    for tag in instrument_tags {
        if let Err(error) = validate_factory_tag(tag) {
            report.errors.push(format!("instrument.json tag '{tag}': {error}"));
        }
    }
    for (name, tags) in presets {
        for tag in tags {
            if let Err(error) = validate_factory_tag(tag) {
                report.errors.push(format!("preset '{name}' tag '{tag}': {error}"));
            }
        }
    }
    if !instrument_tags.iter().any(|tag| tag.starts_with("synthesis:")) {
        report
            .warnings
            .push("instrument.json has no synthesis: tag (docs/instrument-tags-spec.md)".to_string());
    }
    if description.is_none_or(|text| text.trim().is_empty()) {
        report.warnings.push("instrument.json has no description".to_string());
    }
    let instrument_role = instrument_tags.iter().any(|tag| tag.starts_with("role:"));
    if !instrument_role {
        let untagged: Vec<&str> = presets
            .iter()
            .filter(|(_, tags)| !tags.iter().any(|tag| tag.starts_with("role:")))
            .map(|(name, _)| name.as_str())
            .collect();
        if !untagged.is_empty() {
            report.warnings.push(format!(
                "{} preset(s) have no role: tag (e.g. '{}')",
                untagged.len(),
                untagged[0]
            ));
        }
    }
    report
}

#[cfg(test)]
mod tests;
