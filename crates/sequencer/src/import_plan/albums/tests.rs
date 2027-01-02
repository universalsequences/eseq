use super::*;
use crate::sample_db::SampleDb;

/// A short WAV whose RIFF INFO chunk carries `info` (`INAM` title, `IART`
/// artist, `IPRD` album, `ICRD` date), as tagged files from a ripper have.
pub(crate) fn write_tagged_wav(path: &Path, seed: i16, info: &[(&[u8; 4], &str)]) {
    let spec = hound::WavSpec { channels: 1, sample_rate: 44_100, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..256 {
        writer.write_sample(seed.wrapping_mul(37).wrapping_add(i)).unwrap();
    }
    writer.finalize().unwrap();
    let mut list = b"INFO".to_vec();
    for (id, text) in info {
        let mut value = text.as_bytes().to_vec();
        value.push(0);
        list.extend_from_slice(*id);
        list.extend_from_slice(&(value.len() as u32).to_le_bytes());
        list.extend_from_slice(&value);
        if value.len() % 2 == 1 {
            list.push(0);
        }
    }
    // Before the `data` chunk, where a reader that stops at the audio
    // still finds it.
    let mut bytes = std::fs::read(path).unwrap();
    let data = bytes.windows(4).position(|window| window == b"data").unwrap();
    let mut chunk = b"LIST".to_vec();
    chunk.extend_from_slice(&(list.len() as u32).to_le_bytes());
    chunk.extend_from_slice(&list);
    bytes.splice(data..data, chunk);
    let riff = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&riff.to_le_bytes());
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn a_files_own_tags_name_its_title_artist_and_album() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("03 Triste Bahia.wav");
    write_tagged_wav(&file, 1, &[(b"INAM", "Triste Bahia"), (b"IART", "Caetano Veloso"), (b"IPRD", "Transa")]);
    let tags = file_tags(&file);
    assert_eq!(tags.title.as_deref(), Some("Triste Bahia"));
    assert_eq!(tags.artist.as_deref(), Some("Caetano Veloso"));
    assert_eq!(tags.album.as_deref(), Some("Transa"));
    let album = AlbumFile::from_tags(&file, tags).unwrap();
    assert_eq!((album.creator.as_deref(), album.album.as_str()), (Some("Caetano Veloso"), "Transa"));

    // No tags and a plain folder: no album (a loose sample is no record).
    let loose = dir.path().join("kick.wav");
    write_tagged_wav(&loose, 2, &[]);
    assert!(AlbumFile::from_tags(&loose, file_tags(&loose)).is_none());

    // No tags in an "Artist - Album" folder: the folder says.
    let folder = dir.path().join("Gal Costa - Fa-Tal");
    std::fs::create_dir_all(&folder).unwrap();
    let untagged = folder.join("01. Vapor Barato.wav");
    write_tagged_wav(&untagged, 3, &[]);
    let album = AlbumFile::from_tags(&untagged, file_tags(&untagged)).unwrap();
    assert_eq!((album.creator.as_deref(), album.album.as_str()), (Some("Gal Costa"), "Fa-Tal"));
    assert_eq!(folder_tags(&untagged).title.as_deref(), Some("Vapor Barato"));
}

#[test]
fn track_numbers_and_years_are_read_off_their_text() {
    assert_eq!(strip_track_number("01. Viola Meu Bem"), "Viola Meu Bem");
    assert_eq!(strip_track_number("03 Triste Bahia"), "Triste Bahia");
    assert_eq!(strip_track_number("Épico"), "Épico");
    assert_eq!(year_of("1972"), Some(1972));
    assert_eq!(year_of("1973-01-01"), Some(1973));
    assert_eq!(year_of("73"), None);
    assert_eq!(year_of("unknown"), None);
}

/// An album's songs share one record with the album's cover, and linking
/// the same album again (from either import path) finds that record.
#[test]
fn an_albums_songs_share_one_record_with_its_cover() {
    let dir = tempfile::tempdir().unwrap();
    let samples_dir = dir.path().join("library/samples");
    std::fs::create_dir_all(&samples_dir).unwrap();
    let mut db = SampleDb::open(&dir.path().join("library/samples.db")).unwrap();
    let album = |path: &str, art: Option<&[u8]>| AlbumFile {
        path: PathBuf::from(path),
        creator: Some("Caetano Veloso".into()),
        album: "Araçá Azul".into(),
        year: Some(1973),
        art: art.map(|bytes| ("image/jpeg".to_string(), bytes.to_vec())),
    };
    let mut hashes = Vec::new();
    for seed in 0..2 {
        let samples: Vec<f32> = (0..2_000).map(|i| ((i + seed * 7) as f32 * 0.01).sin() * 0.3).collect();
        let sample =
            crate::sample_import::import_pcm_sample(samples, 44_100, 1, &format!("song {seed}"), &[], &samples_dir, &mut db)
                .unwrap();
        hashes.push(sample.hash);
    }
    let in_library =
        vec![(PathBuf::from("/a/01.mp3"), hashes[0].clone()), (PathBuf::from("/a/10.mp3"), hashes[1].clone())];
    let files = vec![album("/a/01.mp3", None), album("/a/10.mp3", Some(b"embedded cover"))];
    assert_eq!(link_albums(&mut db, &samples_dir, files.clone(), &in_library).unwrap(), (1, 1));

    let first = db.provenance_for(&hashes[0]).unwrap();
    let second = db.provenance_for(&hashes[1]).unwrap();
    let record = first.sources.iter().find(|source| source.kind == "record").expect("a record");
    assert_eq!(record.title.as_deref(), Some("Araçá Azul"));
    assert_eq!(record.creator.as_deref(), Some("Caetano Veloso"));
    assert_eq!(record.year, Some(1973));
    assert_eq!(second.sources[0].uid, record.uid, "one record for the album");
    let cover = record.image_hash.as_deref().expect("the embedded art became the cover");
    assert!(db.asset_path(cover).is_some());

    // Again: the same record, not a second one.
    assert_eq!(link_albums(&mut db, &samples_dir, files, &in_library).unwrap(), (1, 1));
    assert_eq!(db.provenance_for(&hashes[0]).unwrap().sources[0].uid, record.uid);
}

fn library(dir: &Path) -> (SampleDb, PathBuf, String) {
    let samples_dir = dir.join("library/samples");
    std::fs::create_dir_all(&samples_dir).unwrap();
    let mut db = SampleDb::open(&dir.join("library/samples.db")).unwrap();
    let samples: Vec<f32> = (0..2_000).map(|i| (i as f32 * 0.01).sin() * 0.3).collect();
    let hash = crate::sample_import::import_pcm_sample(samples, 44_100, 1, "song", &[], &samples_dir, &mut db).unwrap().hash;
    (db, samples_dir, hash)
}

fn cover_of(db: &SampleDb, hash: &str) -> Option<String> {
    db.provenance_for(hash).unwrap().sources[0].image_hash.clone()
}

/// A stray picture is no cover when the file has its own art or the folder
/// holds other audio; an image named as a cover is, over the embedded art.
#[test]
fn a_cover_is_a_named_image_then_embedded_art_then_an_album_folders_image() {
    let sha = |bytes: &[u8]| crate::sample_manifest::sha256_hex(bytes);
    let case = |art: bool, named: bool, mixed: bool| {
        let dir = tempfile::tempdir().unwrap();
        let (mut db, samples_dir, hash) = library(dir.path());
        let folder = dir.path().join("Downloads");
        std::fs::create_dir_all(&folder).unwrap();
        let song = folder.join("song.mp3");
        std::fs::write(&song, b"audio").unwrap();
        std::fs::write(folder.join("._song.mp3"), b"resource fork").unwrap();
        std::fs::write(folder.join("screenshot.png"), b"a large screenshot").unwrap();
        if named {
            std::fs::write(folder.join("cover.jpg"), b"named").unwrap();
        }
        if mixed {
            std::fs::write(folder.join("unrelated.wav"), b"audio").unwrap();
        }
        let file = AlbumFile {
            path: song.clone(),
            creator: None,
            album: "Transa".into(),
            year: None,
            art: art.then(|| ("image/jpeg".to_string(), b"embedded".to_vec())),
        };
        link_albums(&mut db, &samples_dir, vec![file], &[(song, hash.clone())]).unwrap();
        cover_of(&db, &hash)
    };
    assert_eq!(case(true, false, false), Some(sha(b"embedded")));
    assert_eq!(case(true, true, true), Some(sha(b"named")));
    assert_eq!(case(false, false, false), Some(sha(b"a large screenshot")));
    assert_eq!(case(false, false, true), None);
}

#[test]
fn linking_keeps_a_record_set_by_hand() {
    let dir = tempfile::tempdir().unwrap();
    let (mut db, samples_dir, hash) = library(dir.path());
    let fields = serde_json::json!({"title": "The right record"}).as_object().unwrap().clone();
    let record = db.put_source(SourceFact { fields, ..Default::default() }).unwrap();
    db.set_sample_source(&[&hash], Some("record"), Some(&record)).unwrap();
    let path = PathBuf::from("/a/01.mp3");
    let file = AlbumFile { path: path.clone(), creator: None, album: "From the tags".into(), year: None, art: None };
    assert_eq!(link_albums(&mut db, &samples_dir, vec![file], &[(path, hash.clone())]).unwrap(), (0, 0));
    assert_eq!(db.effective_source(&hash, "record").unwrap().unwrap().uid, record);
    assert!(db.source(&album_id("", "From the tags")).unwrap().is_none(), "no record without samples");
}

#[test]
fn a_loose_folders_album_keeps_the_files_artist_year_and_art() {
    let tags = FileTags {
        artist: Some("Gal Costa".into()),
        year: Some(1971),
        art: Some(("image/png".into(), b"art".to_vec())),
        ..Default::default()
    };
    let album = AlbumFile::from_tags_or_folder(Path::new("/music/Demos/a.mp3"), tags).unwrap();
    assert_eq!((album.album.as_str(), album.creator.as_deref(), album.year), ("Demos", Some("Gal Costa"), Some(1971)));
    assert_eq!(album.art.unwrap().1, b"art");
}
