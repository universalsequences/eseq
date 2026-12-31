//! What a sample import knows about where its files came from
//! (`docs/sample-provenance-spec.md` §9).
//!
//! Dropped folders are shown to **recognizers**. One that understands a
//! folder contributes to the [`ImportPlan`]: which capture each audio file
//! came through, a better title for it, and a pack to gather the session in.
//! The import dialog shows the plan before anything is written, and
//! [`apply_plan`] writes it once the audio is in the library.
//!
//! The one recognizer so far reads a crate-digger export: a folder holding a
//! `manifest.json` with one `dig` per recording (video title, channel, URL,
//! video id, audio file, thumbnail file).

pub mod albums;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::sample_db::{CaptureFact, SampleDb, SourceImage, ASSETS_DIR};

/// How deep under a dropped folder a recognizer looks for one it knows.
const MAX_DEPTH: usize = 3;

/// Where some of an import's files came from: a video, so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCapture {
    pub medium: String,
    /// What identifies it within the medium (a video id).
    pub reference: Option<String>,
    pub url: Option<String>,
    pub title: Option<String>,
    pub uploader: Option<String>,
    /// An image file for it in the dropped folder.
    pub image: Option<PathBuf>,
    /// The capture's wire id when the library already has it.
    pub known: Option<String>,
    /// The record the library already knows this capture to be of.
    pub known_record: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    /// Index into [`ImportPlan::captures`].
    pub capture: usize,
    /// Index into [`ImportPlan::sessions`].
    pub session: usize,
    /// The title the source gives the recording, when better than the file name.
    pub title: Option<String>,
    /// Where in the capture the recording starts and ends, when known.
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
}

/// One recognized folder: a digging session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedSession {
    pub root: PathBuf,
    /// The pack its samples are gathered in, when the user leaves that on.
    pub pack: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportPlan {
    pub captures: Vec<PlannedCapture>,
    pub sessions: Vec<PlannedSession>,
    /// By the audio file's path as dropped.
    pub files: HashMap<PathBuf, PlannedFile>,
    /// Things the user should know before importing ("2 recordings listed in
    /// the manifest have no audio file").
    pub notes: Vec<String>,
}

/// What [`apply_plan`] wrote.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlanSummary {
    pub linked: usize,
    pub packed: usize,
    /// Albums the files' tags named, linked as records ([`albums`]).
    pub albums: usize,
    /// Of those, the ones that got a cover.
    pub covers: usize,
}

impl ImportPlan {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// How many of the import's files came through `capture`.
    pub fn files_from(&self, capture: usize) -> usize {
        self.files.values().filter(|file| file.capture == capture).count()
    }
}

/// Look at what was dropped and plan the provenance of what is recognized.
/// Unrecognized folders and loose files simply have no entry.
pub fn plan_import(paths: &[PathBuf], db: &SampleDb) -> ImportPlan {
    let mut plan = ImportPlan::default();
    let mut seen: Vec<PathBuf> = Vec::new();
    for path in paths {
        if path.is_dir() {
            recognize_under(path, 0, db, &mut plan, &mut seen);
        } else if let Some(parent) = path.parent() {
            // Files dragged out of a session folder still belong to it.
            recognize_crate_digger(parent, Some(paths), db, &mut plan, &mut seen);
        }
    }
    plan
}

fn recognize_under(dir: &Path, depth: usize, db: &SampleDb, plan: &mut ImportPlan, seen: &mut Vec<PathBuf>) {
    if recognize_crate_digger(dir, None, db, plan, seen) || depth >= MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).filter(|path| path.is_dir()).collect();
    children.sort();
    for child in children {
        recognize_under(&child, depth + 1, db, plan, seen);
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CrateManifest {
    #[serde(default)]
    session: Option<CrateSession>,
    digs: Vec<CrateDig>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CrateSession {
    #[serde(default)]
    started_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CrateDig {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    video_id: Option<String>,
    #[serde(default)]
    audio_file: Option<String>,
    #[serde(default)]
    thumbnail_file: Option<String>,
    /// The player's position when the recording started and stopped, in
    /// seconds. Exports from before the extension recorded it have neither.
    #[serde(default)]
    video_start: Option<f64>,
    #[serde(default)]
    video_end: Option<f64>,
}

/// A value the extension writes for "could not read it" is not a value.
fn known_text(value: &Option<String>) -> Option<String> {
    let text = value.as_deref()?.trim();
    let unknown = ["unknown", "unknown channel"].iter().any(|word| text.eq_ignore_ascii_case(word));
    (!text.is_empty() && !unknown).then(|| text.to_string())
}

/// Read `dir` as a crate-digger export and add it to the plan. `only`
/// restricts it to the listed files (a drop of loose files, not the folder).
/// False when `dir` is not one.
fn recognize_crate_digger(
    dir: &Path,
    only: Option<&[PathBuf]>,
    db: &SampleDb,
    plan: &mut ImportPlan,
    seen: &mut Vec<PathBuf>,
) -> bool {
    let Ok(bytes) = std::fs::read(dir.join("manifest.json")) else {
        return false;
    };
    let Ok(manifest) = serde_json::from_slice::<CrateManifest>(&bytes) else {
        return false;
    };
    if only.is_none() {
        if seen.iter().any(|done| done == dir) {
            return true;
        }
        seen.push(dir.to_path_buf());
    }

    // The session's samples gather in a pack named for the day it was dug.
    let day = manifest
        .session
        .as_ref()
        .and_then(|session| session.started_at.as_deref())
        .and_then(|started| started.get(..10))
        .filter(|day| day.len() == 10 && day.as_bytes()[4] == b'-');
    let pack = match day {
        Some(day) => format!("Dig {day}"),
        None => dir.file_name().and_then(|name| name.to_str()).unwrap_or("Dig").to_string(),
    };
    let session = match plan.sessions.iter().position(|session| session.root == dir) {
        Some(index) => index,
        None => {
            plan.sessions.push(PlannedSession { root: dir.to_path_buf(), pack });
            plan.sessions.len() - 1
        }
    };

    let mut missing = 0usize;
    // How many recordings of each capture came before, to tell their titles apart.
    let mut takes: HashMap<usize, usize> = HashMap::new();
    for dig in &manifest.digs {
        let Some(audio) = dig.audio_file.as_deref().map(|file| dir.join(file)) else {
            continue;
        };
        if !audio.is_file() {
            missing += 1;
            continue;
        }
        if only.is_some_and(|only| !only.contains(&audio)) {
            continue;
        }
        let video = known_text(&dig.video_id);
        let image = dig.thumbnail_file.as_deref().map(|file| dir.join(file)).filter(|path| path.is_file());
        let capture = match plan.captures.iter().position(|capture| {
            capture.medium == "youtube" && capture.reference.is_some() && capture.reference == video
        }) {
            Some(index) => {
                if plan.captures[index].image.is_none() {
                    plan.captures[index].image = image;
                }
                index
            }
            None => {
                let known = video.as_deref().and_then(|video| db.capture_for_ref("youtube", video).ok().flatten());
                let known_record = known
                    .as_deref()
                    .and_then(|uid| db.capture(uid).ok().flatten())
                    .and_then(|capture| capture.source)
                    .and_then(|uid| db.source(&uid).ok().flatten())
                    .map(|source| match (source.creator, source.title) {
                        (Some(creator), Some(title)) => format!("{creator} — {title}"),
                        (Some(only), None) | (None, Some(only)) => only,
                        (None, None) => "(untitled)".to_string(),
                    });
                plan.captures.push(PlannedCapture {
                    medium: "youtube".to_string(),
                    reference: video,
                    url: known_text(&dig.url),
                    title: known_text(&dig.title),
                    uploader: known_text(&dig.channel),
                    image,
                    known,
                    known_record,
                });
                plan.captures.len() - 1
            }
        };
        let take = takes.entry(capture).or_insert(0);
        *take += 1;
        let title = plan.captures[capture]
            .title
            .as_ref()
            .map(|title| if *take == 1 { title.clone() } else { format!("{title} ({take})") });
        let ms = |seconds: Option<f64>| seconds.filter(|s| s.is_finite() && *s >= 0.0).map(|s| (s * 1000.0).round() as i64);
        plan.files.insert(
            audio,
            PlannedFile { capture, session, title, start_ms: ms(dig.video_start), end_ms: ms(dig.video_end) },
        );
    }
    if missing > 0 && only.is_none() {
        let name = dir.file_name().and_then(|name| name.to_str()).unwrap_or("the folder");
        plan.notes.push(format!(
            "{missing} recording{} listed in {name}'s manifest {} no audio file there.",
            if missing == 1 { "" } else { "s" },
            if missing == 1 { "has" } else { "have" },
        ));
    }
    true
}

/// Copy the image at `path` into `sample-assets/` beside the store, named by
/// the hash of its bytes. `None` when it cannot be read or stored.
fn store_image(path: &Path, sample_dir: &Path) -> Option<SourceImage> {
    let bytes = std::fs::read(path).ok()?;
    let hash = crate::sample_manifest::sha256_hex(&bytes);
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .filter(|ext| matches!(ext.as_str(), "jpg" | "jpeg" | "png"))
        .unwrap_or_else(|| "jpg".to_string());
    let dir = sample_dir.parent()?.join(ASSETS_DIR);
    let target = dir.join(format!("{hash}.{ext}"));
    if !target.is_file() {
        std::fs::create_dir_all(&dir).ok()?;
        std::fs::write(&target, &bytes).ok()?;
    }
    Some(SourceImage { role: "front".to_string(), hash, ext: Some(ext), mime_type: None })
}

/// Write the plan for the files that are now in the library. `in_library`
/// pairs each dropped file with its sample hash: the ones just imported and
/// the ones that were already there, which gain their provenance all the
/// same. `packs` adds each session's samples to its pack.
pub fn apply_plan(
    plan: &ImportPlan,
    in_library: &[(PathBuf, String)],
    packs: bool,
    sample_dir: &Path,
    db: &mut SampleDb,
) -> Result<PlanSummary, String> {
    let mut summary = PlanSummary::default();
    let mut uids: HashMap<usize, String> = HashMap::new();
    for (path, hash) in in_library {
        let Some(file) = plan.files.get(path) else {
            continue;
        };
        let uid = match uids.get(&file.capture) {
            Some(uid) => uid.clone(),
            None => {
                let capture = &plan.captures[file.capture];
                let uid = db
                    .put_capture(CaptureFact {
                        id: capture.known.clone().unwrap_or_default(),
                        medium: Some(capture.medium.clone()),
                        reference: capture.reference.clone(),
                        url: capture.url.clone(),
                        title: capture.title.clone(),
                        uploader: capture.uploader.clone(),
                        thumb: capture.image.as_deref().and_then(|image| store_image(image, sample_dir)),
                        ..Default::default()
                    })
                    .map_err(|error| format!("failed to record where {} came from: {error}", path.display()))?;
                uids.insert(file.capture, uid.clone());
                uid
            }
        };
        db.set_sample_capture(&[hash.as_str()], Some(&uid), file.start_ms, file.end_ms)
            .map_err(|error| format!("failed to link {} to its source: {error}", path.display()))?;
        summary.linked += 1;
        if packs {
            db.add_to_pack(&plan.sessions[file.session].pack, hash)
                .map_err(|error| format!("failed to add {} to its pack: {error}", path.display()))?;
            summary.packed += 1;
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests;
