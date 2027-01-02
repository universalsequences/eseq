//! Albums from plain audio files: a file's own tags (or an "Artist - Album"
//! folder) say which record it is from, and the record gets the album's
//! cover, from an image in the folder or else the art embedded in a file.
//! The drag-and-drop import and `eseq samples import` both link through
//! here, so either finds the same record for the same album.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::sample_db::{SampleDb, SourceFact, SourceImage, ASSETS_DIR};

/// What a file's tags (ID3, Vorbis comments, RIFF INFO) say, as far as
/// symphonia reads them.
#[derive(Debug, Default, Clone)]
pub struct FileTags {
    pub title: Option<String>,
    /// The track's artist, else the album artist.
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub year: Option<i64>,
    /// Embedded front cover (or the first picture): media type and bytes.
    pub art: Option<(String, Vec<u8>)>,
}

impl FileTags {
    /// Who the album is by: its album artist, else the track's artist.
    pub fn album_creator(&self) -> Option<&str> {
        self.album_artist.as_deref().or(self.artist.as_deref())
    }
}

/// Read `path`'s tags. Empty when it has none or cannot be read.
pub fn file_tags(path: &Path) -> FileTags {
    use symphonia::core::meta::{MetadataOptions, StandardTagKey, StandardVisualKey};
    let mut out = FileTags::default();
    let Ok(file) = std::fs::File::open(path) else {
        return out;
    };
    let stream = symphonia::core::io::MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = symphonia::core::probe::Hint::new();
    if let Some(ext) = path.extension().and_then(|ext| ext.to_str()) {
        hint.with_extension(ext);
    }
    let Ok(mut probed) =
        symphonia::default::get_probe().format(&hint, stream, &Default::default(), &MetadataOptions::default())
    else {
        return out;
    };
    let mut tags = Vec::new();
    let mut visuals = Vec::new();
    if let Some(revision) = probed.metadata.get().as_ref().and_then(|metadata| metadata.current()) {
        tags.extend(revision.tags().iter().cloned());
        visuals.extend(revision.visuals().iter().cloned());
    }
    if let Some(revision) = probed.format.metadata().current() {
        tags.extend(revision.tags().iter().cloned());
        visuals.extend(revision.visuals().iter().cloned());
    }
    let front = visuals
        .iter()
        .find(|visual| visual.usage == Some(StandardVisualKey::FrontCover))
        .or_else(|| visuals.first());
    out.art = front.filter(|visual| !visual.data.is_empty()).map(|visual| (visual.media_type.clone(), visual.data.to_vec()));
    let mut track_artist = None;
    for tag in tags {
        // RIFF INFO values keep their C terminator (and padding).
        let value = tag.value.to_string().trim_matches(|ch: char| ch == '\0' || ch.is_whitespace()).to_string();
        if value.is_empty() {
            continue;
        }
        match tag.std_key {
            Some(StandardTagKey::TrackTitle) => {
                out.title.get_or_insert(value);
            }
            Some(StandardTagKey::Artist) => {
                track_artist.get_or_insert(value);
            }
            Some(StandardTagKey::AlbumArtist) => {
                out.album_artist.get_or_insert(value);
            }
            Some(StandardTagKey::Album) => {
                out.album.get_or_insert(value);
            }
            Some(StandardTagKey::Date | StandardTagKey::OriginalDate | StandardTagKey::ReleaseDate) => {
                if out.year.is_none() {
                    out.year = year_of(&value);
                }
            }
            _ => {}
        }
    }
    out.artist = track_artist.or_else(|| out.album_artist.clone());
    out
}

/// The year a date tag starts with ("1972", "1972-05-01").
fn year_of(value: &str) -> Option<i64> {
    let digits: String = value.chars().take_while(char::is_ascii_digit).collect();
    (digits.len() == 4).then(|| digits.parse().ok()).flatten().filter(|year| (1000..=9999).contains(year))
}

/// For an untagged file in an "Artist - Album" folder: the file name less
/// its track number as the title, artist and album from the folder.
pub fn folder_tags(path: &Path) -> FileTags {
    let mut out = FileTags::default();
    let folder = path.parent().and_then(|dir| dir.file_name()).and_then(|name| name.to_str());
    let Some((artist, album)) = folder.and_then(|folder| folder.split_once(" - ")) else {
        return out;
    };
    let title = strip_track_number(&crate::sample_import::default_title_for_path(path));
    if !title.is_empty() {
        out.title = Some(title);
    }
    out.artist = Some(artist.trim().to_string());
    out.album = Some(album.trim().to_string());
    out
}

/// "03 Triste Bahia" and "01. Viola Meu Bem" less their track numbers.
pub fn strip_track_number(name: &str) -> String {
    name.trim_start_matches(|ch: char| ch.is_ascii_digit() || matches!(ch, ' ' | '.' | '-' | '_')).trim().to_string()
}

/// One imported file's album.
#[derive(Debug, Clone)]
pub struct AlbumFile {
    pub path: PathBuf,
    pub creator: Option<String>,
    pub album: String,
    pub year: Option<i64>,
    pub art: Option<(String, Vec<u8>)>,
}

impl AlbumFile {
    /// The album `tags` (read from `path`) name, falling back to an
    /// "Artist - Album" folder. `None` when neither names one.
    pub fn from_tags(path: &Path, mut tags: FileTags) -> Option<Self> {
        let folder = folder_tags(path);
        let album = tags.album.clone().or(folder.album.clone())?;
        Some(Self {
            path: path.to_path_buf(),
            creator: tags.album_creator().map(str::to_string).or(folder.artist),
            album,
            year: tags.year,
            art: tags.art.take(),
        })
    }

    /// [`Self::from_tags`], else an album named after the file's folder that
    /// keeps what the tags do say (artist, year, cover).
    pub fn from_tags_or_folder(path: &Path, mut tags: FileTags) -> Option<Self> {
        if tags.album.is_none() && folder_tags(path).album.is_none() {
            tags.album = Some(path.parent()?.file_name()?.to_str()?.to_string());
        }
        Self::from_tags(path, tags)
    }
}

/// What is in `folder`, less the hidden files an import skips too (macOS
/// leaves a `._song.mp3` beside each file on some disks).
fn folder_files(folder: &Path) -> Vec<PathBuf> {
    let Ok(dir) = std::fs::read_dir(folder) else { return Vec::new() };
    dir.flatten().map(|entry| entry.path()).filter(|path| !crate::sample_import::is_hidden_path(path)).collect()
}

fn folder_images(folder: &Path) -> Vec<PathBuf> {
    folder_files(folder)
        .into_iter()
        .filter(|path| {
            path.extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png"))
        })
        .collect()
}

/// The folder's image with a cover's conventional name.
fn named_cover(folder: &Path) -> Option<PathBuf> {
    folder_images(folder).into_iter().find(|path| {
        path.file_stem().and_then(|stem| stem.to_str()).is_some_and(|stem| {
            let stem = stem.to_ascii_lowercase();
            ["cover", "folder", "front", "album"].iter().any(|name| stem.starts_with(name))
        })
    })
}

/// The folder's largest image, when all its audio is in `album`. In a folder
/// of mixed files (Downloads) an image says nothing about any one album.
fn largest_image(folder: &Path, album: &HashSet<PathBuf>) -> Option<PathBuf> {
    let mixed = folder_files(folder)
        .iter()
        .any(|path| crate::sample_import::is_supported_audio_file(path) && !album.contains(path));
    if mixed {
        return None;
    }
    folder_images(folder).into_iter().max_by_key(|path| path.metadata().map(|meta| meta.len()).unwrap_or(0))
}

fn read_image(path: PathBuf) -> Option<(String, Vec<u8>)> {
    Some((path.extension()?.to_str()?.to_ascii_lowercase(), std::fs::read(&path).ok()?))
}

/// The record's wire id, from artist and album, so importing an album
/// again (from either path) finds the same record.
pub fn album_id(creator: &str, album: &str) -> String {
    let digest =
        crate::sample_manifest::sha256_hex(format!("album\0{}\0{}", creator.to_lowercase(), album.to_lowercase()).as_bytes());
    format!("user:{}", &digest[..32])
}

/// Link each file's sample to a `record` source for its album, with the
/// album's cover as the record's front image (stems inherit it through
/// their derivation). `in_library` pairs each file with its sample hash;
/// files not in it are skipped. A sample that already has a record keeps it
/// (the user may have set it by hand), and an album whose samples all have
/// another record is left out. The cover is an image in the album's folder
/// named as one (`cover`, `folder`, `front`, …), else the art embedded in one
/// of its files, else the largest image of a folder holding only the album.
/// Returns (albums linked, albums with a cover).
pub fn link_albums(
    db: &mut SampleDb,
    samples_dir: &Path,
    files: Vec<AlbumFile>,
    in_library: &[(PathBuf, String)],
) -> Result<(usize, usize), String> {
    let hash_of = |path: &Path| in_library.iter().find(|(file, _)| file == path).map(|(_, hash)| hash.clone());
    struct Group {
        creator: Option<String>,
        album: String,
        year: Option<i64>,
        folder: Option<PathBuf>,
        paths: HashSet<PathBuf>,
        hashes: Vec<String>,
        art: Option<(String, Vec<u8>)>,
    }
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    for file in files {
        let Some(hash) = hash_of(&file.path) else { continue };
        let id = album_id(file.creator.as_deref().unwrap_or(""), &file.album);
        let group = groups.entry(id).or_insert_with(|| Group {
            creator: file.creator.clone(),
            album: file.album.clone(),
            year: None,
            folder: file.path.parent().map(Path::to_path_buf),
            paths: HashSet::new(),
            hashes: Vec::new(),
            art: None,
        });
        group.hashes.push(hash);
        group.paths.insert(file.path);
        group.year = group.year.or(file.year);
        if group.art.is_none() {
            group.art = file.art;
        }
    }
    let assets_dir = samples_dir.parent().map(|root| root.join(ASSETS_DIR)).ok_or("the sample store has no parent folder")?;
    let mut covers = 0;
    let mut linked = 0;
    for (id, group) in groups {
        let failed = |error| format!("failed to look up {}: {error}", group.album);
        let known = db.source(&id).map_err(failed)?.map(|record| record.uid);
        let mut unlinked: Vec<&str> = Vec::new();
        let mut in_album = false;
        for hash in &group.hashes {
            match db.effective_source(hash, "record").map_err(failed)? {
                Some(record) => in_album |= known.as_ref() == Some(&record.uid),
                None => unlinked.push(hash),
            }
        }
        if unlinked.is_empty() && !in_album {
            continue;
        }
        linked += 1;
        let folder = group.folder.as_deref();
        let cover = folder
            .and_then(named_cover)
            .and_then(read_image)
            .or_else(|| {
                let (mime, bytes) = group.art?;
                Some((if mime.contains("png") { "png" } else { "jpg" }.to_string(), bytes))
            })
            .or_else(|| folder.and_then(|folder| largest_image(folder, &group.paths)).and_then(read_image));
        let image = match cover {
            Some((ext, bytes)) => {
                let ext = if ext == "jpeg" { "jpg".to_string() } else { ext };
                let hash = crate::sample_manifest::sha256_hex(&bytes);
                let target = assets_dir.join(format!("{hash}.{ext}"));
                if !target.is_file() {
                    std::fs::create_dir_all(&assets_dir).map_err(|error| error.to_string())?;
                    std::fs::write(&target, &bytes).map_err(|error| format!("{}: {error}", target.display()))?;
                }
                covers += 1;
                Some(SourceImage { role: "front".into(), hash, ext: Some(ext), mime_type: None })
            }
            None => None,
        };
        let mut fields = serde_json::Map::new();
        if let Some(creator) = &group.creator {
            fields.insert("creator".into(), serde_json::Value::String(creator.clone()));
        }
        fields.insert("title".into(), serde_json::Value::String(group.album.clone()));
        if let Some(year) = group.year {
            fields.insert("year".into(), serde_json::Value::from(year));
        }
        let uid = db
            .put_source(SourceFact {
                id,
                layer: Some("file".into()),
                source_kind: Some("record".into()),
                fields,
                assets: image.into_iter().collect(),
                ..Default::default()
            })
            .map_err(|error| format!("failed to record {}: {error}", group.album))?;
        if !unlinked.is_empty() {
            db.set_sample_source(&unlinked, Some("record"), Some(&uid))
                .map_err(|error| format!("failed to link {}'s songs: {error}", group.album))?;
        }
    }
    Ok((linked, covers))
}

#[cfg(test)]
mod tests;
