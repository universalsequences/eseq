//! Merging the user's curation: the sample journal and the packs.
//!
//! The journal is an event log, and replaying the other library's events
//! on top of ours would be wrong: a `sample` fact restates a sample's whole
//! title and tag set, so an old one replayed late would undo later edits.
//! So both journals are folded to per-sample state first, and the merge
//! writes new facts describing the combined state. The rule is "combine,
//! never take away":
//!
//! - tags are the union of both libraries' tags;
//! - a favorite on either computer is a favorite;
//! - a title fills in only where this library has none;
//! - a sample removed here (`forget`) stays removed, and a removal or tag
//!   removal on the other computer is not carried over.
//!
//! Every other fact (sources, captures, stem links, attributes, aliases)
//! is copied when this journal lacks that exact line, in the other
//! journal's order. Importing the same library twice adds nothing the
//! second time.
//!
//! The journal carries no times, so an edit can't win by being newer. A
//! time field on facts would let renames and removals travel too.

use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use fs2::FileExt;
use serde_json::{json, Value};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CurationReport {
    /// Samples the other library had in its curation and this one didn't.
    pub samples_added: usize,
    pub tags_added: usize,
    pub favorites_added: usize,
    pub titles_added: usize,
    /// Sources, stem links and other facts copied over.
    pub other_facts: usize,
    /// Samples removed on this computer that the other one still has.
    pub kept_removed: usize,
    pub packs_added: usize,
    pub packs_extended: usize,
    /// Lines of the other journal that weren't readable.
    pub unreadable_lines: usize,
}

impl CurationReport {
    pub fn changed(&self) -> bool {
        self.samples_added
            + self.tags_added
            + self.favorites_added
            + self.titles_added
            + self.other_facts
            + self.packs_added
            + self.packs_extended
            > 0
    }
}

#[derive(Default, Clone)]
struct SampleState {
    /// The last `sample` fact, kept whole so fields such as `region` travel.
    fact: Option<Value>,
    title: Option<String>,
    tags: Vec<String>,
    favorited: bool,
}

#[derive(Default)]
struct Folded {
    order: Vec<String>,
    states: HashMap<String, SampleState>,
    forgotten: HashSet<String>,
    other: Vec<String>,
    other_set: HashSet<String>,
    unreadable: usize,
}

fn has_tag(tags: &[String], tag: &str) -> bool {
    tags.iter()
        .any(|existing| existing.eq_ignore_ascii_case(tag))
}

fn touch(folded: &mut Folded, hash: &str) {
    if !folded.states.contains_key(hash) {
        folded.order.push(hash.to_string());
        folded
            .states
            .insert(hash.to_string(), SampleState::default());
    }
}

fn fold(text: &str) -> Folded {
    let mut folded = Folded::default();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            folded.unreadable += 1;
            continue;
        };
        let kind = value.get("kind").and_then(Value::as_str).unwrap_or("");
        let hash = value
            .get("hash")
            .and_then(Value::as_str)
            .map(str::to_string);
        match (kind, hash) {
            ("sample", Some(hash)) => {
                touch(&mut folded, &hash);
                folded.forgotten.remove(&hash);
                let state = folded.states.get_mut(&hash).expect("state");
                state.title = value
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                state.tags.clear();
                for tag in value
                    .get("tags")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(tag) = tag.as_str().map(str::trim).filter(|tag| !tag.is_empty()) {
                        if !has_tag(&state.tags, tag) {
                            state.tags.push(tag.to_string());
                        }
                    }
                }
                state.favorited = value
                    .get("favorited")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                state.fact = Some(value);
            }
            ("add_tag", Some(hash)) => {
                let Some(tag) = value.get("tag").and_then(Value::as_str).map(str::trim) else {
                    continue;
                };
                touch(&mut folded, &hash);
                let state = folded.states.get_mut(&hash).expect("state");
                if !tag.is_empty() && !has_tag(&state.tags, tag) {
                    state.tags.push(tag.to_string());
                }
            }
            ("remove_tag", Some(hash)) => {
                let Some(tag) = value.get("tag").and_then(Value::as_str).map(str::trim) else {
                    continue;
                };
                if let Some(state) = folded.states.get_mut(&hash) {
                    state
                        .tags
                        .retain(|existing| !existing.eq_ignore_ascii_case(tag));
                }
            }
            ("set_favorite", Some(hash)) => {
                touch(&mut folded, &hash);
                folded.states.get_mut(&hash).expect("state").favorited = value
                    .get("favorited")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            }
            ("set_title", Some(hash)) => {
                touch(&mut folded, &hash);
                folded.states.get_mut(&hash).expect("state").title = value
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_string);
            }
            ("forget", _) => {
                for hash in value
                    .get("hashes")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if let Some(hash) = hash.as_str() {
                        folded.states.remove(hash);
                        folded.forgotten.insert(hash.to_string());
                    }
                }
            }
            _ => {
                if folded.other_set.insert(line.to_string()) {
                    folded.other.push(line.to_string());
                }
            }
        }
    }
    folded
}

/// The facts that bring `local` up to the combination of `local` and
/// `incoming`, as journal lines.
pub(crate) fn merge_journal_text(
    local: &str,
    incoming: &str,
    report: &mut CurationReport,
) -> Vec<String> {
    let mine = fold(local);
    let theirs = fold(incoming);
    report.unreadable_lines += theirs.unreadable;
    let mut snapshots = Vec::new();
    let mut tweaks = Vec::new();
    let mut seen = HashSet::new();
    for hash in &theirs.order {
        if !seen.insert(hash.as_str()) {
            continue;
        }
        if mine.forgotten.contains(hash) {
            report.kept_removed += 1;
            continue;
        }
        let Some(their) = theirs.states.get(hash) else {
            continue;
        };
        let ours = mine.states.get(hash);
        let needs_snapshot = their.fact.is_some() && ours.is_none_or(|ours| ours.fact.is_none());
        if needs_snapshot {
            let ours = ours.cloned().unwrap_or_default();
            let mut tags = ours.tags.clone();
            for tag in &their.tags {
                if !has_tag(&tags, tag) {
                    tags.push(tag.clone());
                }
            }
            let mut fact = their.fact.clone().expect("checked");
            fact["title"] = json!(ours.title.clone().or_else(|| their.title.clone()));
            fact["tags"] = json!(tags);
            fact["favorited"] = json!(ours.favorited || their.favorited);
            snapshots.push(fact.to_string());
            report.samples_added += 1;
            continue;
        }
        let empty = SampleState::default();
        let ours = ours.unwrap_or(&empty);
        for tag in &their.tags {
            if !has_tag(&ours.tags, tag) {
                tweaks.push(json!({"kind": "add_tag", "hash": hash, "tag": tag}).to_string());
                report.tags_added += 1;
            }
        }
        if their.favorited && !ours.favorited {
            tweaks
                .push(json!({"kind": "set_favorite", "hash": hash, "favorited": true}).to_string());
            report.favorites_added += 1;
        }
        if ours.title.is_none() {
            if let Some(title) = &their.title {
                tweaks.push(json!({"kind": "set_title", "hash": hash, "title": title}).to_string());
                report.titles_added += 1;
            }
        }
    }
    let mut lines = snapshots;
    for line in &theirs.other {
        if !mine.other_set.contains(line) {
            lines.push(line.clone());
            report.other_facts += 1;
        }
    }
    lines.extend(tweaks);
    lines
}

/// Merge the journal at `incoming` into the one at `local`, appending under
/// the same lock the sample index uses, so the index replays the new lines
/// the next time it opens.
pub(crate) fn merge_journal(
    local: &Path,
    incoming: &Path,
    report: &mut CurationReport,
) -> Result<(), String> {
    let theirs =
        fs::read_to_string(incoming).map_err(|error| format!("{}: {error}", incoming.display()))?;
    if let Some(parent) = local.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .append(true)
        .create(true)
        .open(local)
        .map_err(|error| format!("{}: {error}", local.display()))?;
    file.lock_exclusive()
        .map_err(|error| format!("{}: {error}", local.display()))?;
    let result = (|| {
        let io = |error: std::io::Error| format!("{}: {error}", local.display());
        let mut ours = String::new();
        file.seek(SeekFrom::Start(0)).map_err(io)?;
        file.read_to_string(&mut ours).map_err(io)?;
        let lines = merge_journal_text(&ours, &theirs, report);
        if lines.is_empty() {
            return Ok(());
        }
        let mut encoded = String::new();
        if !ours.is_empty() && !ours.ends_with('\n') {
            encoded.push('\n');
        }
        for line in lines {
            encoded.push_str(&line);
            encoded.push('\n');
        }
        file.write_all(encoded.as_bytes()).map_err(io)?;
        file.sync_data().map_err(io)
    })();
    let _ = file.unlock();
    result
}

/// Merge packs by name: a pack only the other library has is added, and a
/// pack both have gains the other's samples it lacks, at the end.
pub(crate) fn merge_packs(
    local: &Path,
    incoming: &Path,
    report: &mut CurationReport,
) -> Result<(), String> {
    let read = |path: &Path| -> Result<Value, String> {
        match fs::read_to_string(path) {
            Ok(text) => {
                serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!({"packs": []})),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    };
    let mut ours = read(local)?;
    let theirs = read(incoming)?;
    if !ours.get("packs").is_some_and(Value::is_array) {
        ours["packs"] = json!([]);
    }
    let mut changed = false;
    for pack in theirs
        .get("packs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = pack.get("name").and_then(Value::as_str) else {
            continue;
        };
        let their_samples: Vec<&str> = pack
            .get("samples")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let packs = ours["packs"].as_array_mut().expect("array");
        match packs
            .iter_mut()
            .find(|existing| existing.get("name").and_then(Value::as_str) == Some(name))
        {
            Some(existing) => {
                if !existing.get("samples").is_some_and(Value::is_array) {
                    existing["samples"] = json!([]);
                }
                let samples = existing["samples"].as_array_mut().expect("array");
                let have: HashSet<String> = samples
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                let mut grew = false;
                for hash in their_samples {
                    if !have.contains(hash) {
                        samples.push(json!(hash));
                        grew = true;
                    }
                }
                if grew {
                    report.packs_extended += 1;
                    changed = true;
                }
            }
            None => {
                packs.push(pack.clone());
                report.packs_added += 1;
                changed = true;
            }
        }
    }
    if !changed {
        return Ok(());
    }
    let tmp = local.with_extension(format!("json.{}.tmp", std::process::id()));
    let text = serde_json::to_string_pretty(&ours).map_err(|error| error.to_string())?;
    fs::write(&tmp, text).map_err(|error| format!("{}: {error}", tmp.display()))?;
    fs::rename(&tmp, local).map_err(|error| format!("{}: {error}", local.display()))
}
