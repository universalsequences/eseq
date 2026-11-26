use serde_json::json;

use super::legacy::LegacyConversionOptions;
use super::*;

fn hash(digit: char) -> String {
    digit.to_string().repeat(64)
}

fn fields(value: Value) -> Map<String, Value> {
    value.as_object().expect("fields are an object").clone()
}

fn discogs(release: &str) -> SourceRef {
    SourceRef {
        provider: "discogs".to_string(),
        ref_kind: "release".to_string(),
        ref_value: release.to_string(),
        url: None,
    }
}

fn db_with_samples(digits: &[char]) -> SampleDb {
    let mut db = SampleDb::open_in_memory().unwrap();
    for digit in digits {
        db.insert_sample_with_tags(&hash(*digit), Some("sample"), &[]).unwrap();
    }
    db
}

fn region_of(parent: &str) -> RegionOrigin {
    RegionOrigin {
        parent_hash: parent.to_string(),
        parent_title: Some("parent".to_string()),
        start_frame: 10,
        end_frame: 20,
        sample_rate: 44_100,
    }
}

#[test]
fn each_field_resolves_from_the_best_origin_that_has_a_value() {
    let mut db = db_with_samples(&[]);
    let uid = db
        .put_source(SourceFact {
            fields: fields(json!({"title": "Think", "year": 1972})),
            ..Default::default()
        })
        .unwrap();
    upsert_source(
        db.connection(),
        "discogs",
        &SourceFact {
            id: uid.clone(),
            fields: fields(json!({"title": "Think (About It)", "year": "1973", "label": "People"})),
            ..Default::default()
        },
    )
    .unwrap();
    upsert_source(
        db.connection(),
        "legacy",
        &SourceFact {
            id: uid.clone(),
            fields: fields(json!({"label": "legacy label", "country": "US"})),
            ..Default::default()
        },
    )
    .unwrap();

    let source = db.source(&uid).unwrap().unwrap();
    assert_eq!(source.kind, "record");
    assert_eq!(source.title.as_deref(), Some("Think"), "the user's title wins");
    assert_eq!(source.year, Some(1972));
    assert_eq!(source.label.as_deref(), Some("People"), "a provider beats the legacy import");
    assert_eq!(source.country.as_deref(), Some("US"), "the only origin with a value supplies it");

    // Clearing the user's title lets the provider's show through.
    db.put_source(SourceFact { id: uid.clone(), fields: fields(json!({"title": null})), ..Default::default() })
        .unwrap();
    let source = db.source(&uid).unwrap().unwrap();
    assert_eq!(source.title.as_deref(), Some("Think (About It)"));
    assert_eq!(source.year, Some(1972), "fields the fact did not name are untouched");
}

#[test]
fn sources_sharing_an_identifying_ref_are_one_source() {
    let mut db = db_with_samples(&[]);
    let first = db
        .put_source(SourceFact {
            fields: fields(json!({"title": "In Flight"})),
            refs: vec![discogs("1020991")],
            ..Default::default()
        })
        .unwrap();
    let second = db
        .put_source(SourceFact {
            id: "user:second".to_string(),
            fields: fields(json!({"creator": "George Benson"})),
            refs: vec![discogs("1020991")],
            ..Default::default()
        })
        .unwrap();

    assert_eq!(first, second, "the second statement lands on the first source");
    let count: i64 = db.connection().query_row("SELECT COUNT(*) FROM sources", [], |row| row.get(0)).unwrap();
    assert_eq!(count, 1);
    let source = db.source("user:second").unwrap().expect("the second wire id still resolves");
    assert_eq!(source.uid, first);
    assert_eq!(source.title.as_deref(), Some("In Flight"));
    assert_eq!(source.creator.as_deref(), Some("George Benson"));
}

#[test]
fn a_shared_license_does_not_merge_two_sources() {
    let mut db = db_with_samples(&[]);
    let license = SourceRef {
        provider: "license".to_string(),
        ref_kind: "license".to_string(),
        ref_value: "CC0-1.0".to_string(),
        url: None,
    };
    let one = db
        .put_source(SourceFact {
            source_kind: Some("pack".to_string()),
            fields: fields(json!({"title": "One"})),
            refs: vec![license.clone()],
            ..Default::default()
        })
        .unwrap();
    let two = db
        .put_source(SourceFact {
            source_kind: Some("pack".to_string()),
            fields: fields(json!({"title": "Two"})),
            refs: vec![license],
            ..Default::default()
        })
        .unwrap();
    assert_ne!(one, two);
    assert_eq!(db.source(&two).unwrap().unwrap().title.as_deref(), Some("Two"));
}

#[test]
fn a_region_inherits_its_parents_source_through_the_capture() {
    let mut db = db_with_samples(&['a']);
    db.insert_region_sample(&hash('b'), Some("chop"), &[], &region_of(&hash('a'))).unwrap();
    db.insert_region_sample(&hash('c'), Some("chop of chop"), &[], &region_of(&hash('b'))).unwrap();

    let record = db.put_source(SourceFact { fields: fields(json!({"title": "Brain Sounds"})), ..Default::default() }).unwrap();
    let capture = db
        .put_capture(CaptureFact {
            medium: Some("youtube".to_string()),
            reference: Some("dE_g4mKhC24".to_string()),
            source: Some(Some(record.clone())),
            ..Default::default()
        })
        .unwrap();
    db.set_sample_capture(&[&hash('a')], Some(&capture), Some(61_200), None).unwrap();

    for digit in ['a', 'b', 'c'] {
        let source = db.effective_source(&hash(digit), "record").unwrap();
        assert_eq!(source.map(|source| source.uid), Some(record.clone()), "sample {digit}");
        assert_eq!(db.effective_capture(&hash(digit)).unwrap(), Some(capture.clone()), "sample {digit}");
    }

    // A direct link on the middle sample overrides what it inherits, for it
    // and for what was cut from it, and leaves its parent alone.
    let other = db.put_source(SourceFact { fields: fields(json!({"title": "Another record"})), ..Default::default() }).unwrap();
    db.set_sample_source(&[&hash('b')], None, Some(&other)).unwrap();
    assert_eq!(db.effective_source(&hash('a'), "record").unwrap().unwrap().uid, record);
    assert_eq!(db.effective_source(&hash('b'), "record").unwrap().unwrap().uid, other);
    assert_eq!(db.effective_source(&hash('c'), "record").unwrap().unwrap().uid, other);

    db.set_sample_source(&[&hash('b')], Some("record"), None).unwrap();
    assert_eq!(db.effective_source(&hash('c'), "record").unwrap().unwrap().uid, record);
}

#[test]
fn a_sample_has_one_source_per_kind() {
    let mut db = db_with_samples(&['a']);
    let record = db.put_source(SourceFact { fields: fields(json!({"title": "A record"})), ..Default::default() }).unwrap();
    let gear = db
        .put_source(SourceFact {
            source_kind: Some("gear".to_string()),
            fields: fields(json!({"creator": "E-mu", "title": "SP-1200"})),
            ..Default::default()
        })
        .unwrap();
    db.set_sample_source(&[&hash('a')], None, Some(&record)).unwrap();
    db.set_sample_source(&[&hash('a')], None, Some(&gear)).unwrap();

    assert_eq!(db.effective_source(&hash('a'), "record").unwrap().unwrap().uid, record);
    assert_eq!(db.effective_source(&hash('a'), "gear").unwrap().unwrap().uid, gear);
    assert_eq!(db.effective_source(&hash('a'), "pack").unwrap(), None, "unsourced for a kind it has none of");
}

#[test]
fn captures_of_one_video_are_one_capture() {
    let mut db = db_with_samples(&[]);
    let dig = |title: &str| CaptureFact {
        medium: Some("youtube".to_string()),
        reference: Some("dE_g4mKhC24".to_string()),
        title: Some(title.to_string()),
        ..Default::default()
    };
    let first = db.put_capture(dig("Brain Sounds")).unwrap();
    let second = db.put_capture(dig("Brain Sounds for the Alpha Synchronous Experience")).unwrap();
    assert_eq!(first, second);
    assert_eq!(db.capture_for_ref("youtube", "dE_g4mKhC24").unwrap(), Some(first.clone()));
    let capture = db.capture(&first).unwrap().unwrap();
    assert_eq!(capture.title.as_deref(), Some("Brain Sounds for the Alpha Synchronous Experience"));
}

#[test]
fn merging_sources_moves_their_samples_and_keeps_the_old_id_resolving() {
    let mut db = db_with_samples(&['a', 'b']);
    let keep = db.put_source(SourceFact { fields: fields(json!({"title": "Keep"})), ..Default::default() }).unwrap();
    let fold = db
        .put_source(SourceFact { fields: fields(json!({"title": "Fold", "year": 1975})), ..Default::default() })
        .unwrap();
    db.set_sample_source(&[&hash('a')], None, Some(&keep)).unwrap();
    db.set_sample_source(&[&hash('b')], None, Some(&fold)).unwrap();

    db.merge_sources(&fold, &keep).unwrap();

    let merged = db.source(&fold).unwrap().expect("the folded id resolves to the survivor");
    assert_eq!(merged.uid, keep);
    assert_eq!(merged.title.as_deref(), Some("Keep"), "the survivor's values win");
    assert_eq!(merged.year, Some(1975), "the folded source fills the gaps");
    assert_eq!(db.effective_source(&hash('b'), "record").unwrap().unwrap().uid, keep);
}

#[test]
fn rebuilding_the_index_from_the_journal_restores_provenance() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("samples.db");
    let (record, capture) = {
        let mut db = SampleDb::open(&db_path).unwrap();
        db.insert_sample_with_tags(&hash('a'), Some("dig"), &[]).unwrap();
        db.insert_region_sample(&hash('b'), Some("chop"), &[], &region_of(&hash('a'))).unwrap();
        let record = db
            .put_source(SourceFact {
                fields: fields(json!({"creator": "John Hurd", "title": "Brain Sounds", "year": 1988})),
                refs: vec![discogs("42")],
                assets: vec![SourceImage { role: "front".to_string(), hash: hash('f'), ext: None, mime_type: None }],
                ..Default::default()
            })
            .unwrap();
        let capture = db
            .put_capture(CaptureFact {
                medium: Some("youtube".to_string()),
                reference: Some("dE_g4mKhC24".to_string()),
                source: Some(Some(record.clone())),
                ..Default::default()
            })
            .unwrap();
        db.set_sample_capture(&[&hash('a')], Some(&capture), None, None).unwrap();
        db.add_sample_alias(&hash('a'), "ipfs", "QmPwwe").unwrap();
        (record, capture)
    };

    std::fs::remove_file(&db_path).unwrap();
    let db = SampleDb::open(&db_path).unwrap();

    let source = db.effective_source(&hash('b'), "record").unwrap().expect("the region inherits after a rebuild");
    assert_eq!(source.uid, record);
    assert_eq!(source.creator.as_deref(), Some("John Hurd"));
    assert_eq!(source.year, Some(1988));
    assert_eq!(source.image_hash, Some(hash('f')));
    assert_eq!(db.effective_capture(&hash('b')).unwrap(), Some(capture));
    assert_eq!(db.sample_for_alias("ipfs", "QmPwwe").unwrap(), Some(hash('a')));
}

/// A database in the shape every library had before this schema: the old
/// `sources` and `sample_origins` tables, holding a legacy source and a region.
fn write_legacy_database(path: &std::path::Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE samples (id INTEGER PRIMARY KEY, hash TEXT NOT NULL UNIQUE, title TEXT, \
             favorited INTEGER NOT NULL DEFAULT 0, added_at INTEGER NOT NULL DEFAULT (unixepoch()));
         CREATE TABLE sources (id INTEGER PRIMARY KEY, kind TEXT NOT NULL, title TEXT, release_title TEXT, \
             notes TEXT, created_at INTEGER NOT NULL DEFAULT (unixepoch()));
         CREATE TABLE source_refs (id INTEGER PRIMARY KEY, source_id INTEGER NOT NULL REFERENCES sources(id) \
             ON DELETE CASCADE, provider TEXT NOT NULL, ref_kind TEXT NOT NULL, ref_value TEXT NOT NULL, url TEXT, \
             UNIQUE(provider, ref_kind, ref_value));
         CREATE INDEX idx_source_refs_source ON source_refs(source_id);
         CREATE TABLE sample_origins (id INTEGER PRIMARY KEY, dedupe_key TEXT UNIQUE, \
             sample_id INTEGER NOT NULL REFERENCES samples(id) ON DELETE CASCADE, \
             source_id INTEGER REFERENCES sources(id) ON DELETE SET NULL, \
             parent_sample_id INTEGER REFERENCES samples(id) ON DELETE SET NULL, method TEXT NOT NULL, \
             source_start_ms INTEGER, source_end_ms INTEGER, captured_at INTEGER, notes TEXT);
         CREATE TABLE package_sample_ingest_state (origin TEXT PRIMARY KEY, manifest_sha256 TEXT NOT NULL);
         INSERT INTO package_sample_ingest_state VALUES ('pkg:test.one', 'abc');",
    )
    .unwrap();
    conn.execute("INSERT INTO samples(id, hash, title) VALUES (1, ?, 'parent'), (2, ?, 'chop')", params![hash('a'), hash('b')])
        .unwrap();
    conn.execute_batch(
        "INSERT INTO sources(id, kind, title) VALUES (7, 'discogs_release', 'Jere McAllister - What I Do');
         INSERT INTO source_refs(source_id, provider, ref_kind, ref_value) VALUES (7, 'discogs', 'release', '1020991');
         INSERT INTO sample_origins(dedupe_key, sample_id, source_id, method) VALUES ('legacy_ipfs:Qm', 1, 7, 'legacy_migration');",
    )
    .unwrap();
    let region = serde_json::to_string(&region_of(&hash('a'))).unwrap();
    conn.execute(
        "INSERT INTO sample_origins(dedupe_key, sample_id, parent_sample_id, method, notes) VALUES ('region:2', 2, 1, 'region', ?)",
        params![region],
    )
    .unwrap();
}

#[test]
fn opening_a_legacy_database_keeps_its_source_tables_and_carries_regions_over() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("samples.db");
    write_legacy_database(&db_path);

    let backup = dir.path().join("samples.db.pre-provenance.bak");
    for _ in 0..2 {
        // The second open proves the migration runs once and is then inert.
        let db = SampleDb::open(&db_path).unwrap();
        let conn = db.connection();
        let legacy: (String, String) = conn
            .query_row(
                "SELECT s.title, r.ref_value FROM legacy_sources s JOIN legacy_source_refs r ON r.source_id = s.id \
                 JOIN legacy_sample_origins o ON o.source_id = s.id WHERE o.sample_id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(legacy, ("Jere McAllister - What I Do".to_string(), "1020991".to_string()));
        let new_sources: i64 = conn.query_row("SELECT COUNT(*) FROM sources", [], |row| row.get(0)).unwrap();
        assert_eq!(new_sources, 0, "conversion is a separate, explicit step");

        let region = db.region_for(&hash('b')).unwrap().expect("the region survives the move");
        assert_eq!(region.origin, region_of(&hash('a')));
        assert_eq!(db.regions_of(&hash('a')).unwrap().len(), 1);
        let count = |table: &str| -> i64 {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0)).unwrap()
        };
        assert_eq!(count("package_source_ingest_state"), 0, "packages ingest again onto the new tables");
        assert_eq!(
            count("package_sample_ingest_state"),
            1,
            "an older build still sees its package as ingested and does not tear it down"
        );
    }

    // The copy left for older builds still has the tables under their old names.
    let old = Connection::open(&backup).unwrap();
    let origins: i64 = old.query_row("SELECT COUNT(*) FROM sample_origins", [], |row| row.get(0)).unwrap();
    assert_eq!(origins, 2);
}

/// [`write_legacy_database`] plus one of each thing the conversion handles: a
/// video that was also identified as a release, a nameless `unknown_media`
/// source, the legacy IPFS ids, a cover, and the `Resampled` tag.
fn write_legacy_library(path: &std::path::Path) {
    write_legacy_database(path);
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE source_assets (id INTEGER PRIMARY KEY, source_id INTEGER NOT NULL, kind TEXT NOT NULL, \
             hash TEXT NOT NULL, path TEXT NOT NULL, mime_type TEXT, width INTEGER, height INTEGER);
         CREATE TABLE tags (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE COLLATE NOCASE);
         CREATE TABLE sample_tags (sample_id INTEGER NOT NULL, tag_id INTEGER NOT NULL, PRIMARY KEY (sample_id, tag_id));
         INSERT INTO tags(id, name) VALUES (1, 'Resampled');",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO samples(id, hash, title) VALUES (3, ?, 'dig'), (4, ?, 'Frozen Pattern 1'), (5, ?, 'Resampled Recording')",
        params![hash('c'), hash('d'), hash('e')],
    )
    .unwrap();
    // The stray leading byte is the title's length, as the old contract stored it.
    conn.execute(
        "UPDATE sources SET title = char(27) || title WHERE id = 7",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO source_assets(source_id, kind, hash, path, mime_type) VALUES (7, 'cover_art', ?, ?, 'image/jpeg')",
        params![hash('f'), format!("sample-assets/{}.jpg", hash('f'))],
    )
    .unwrap();
    conn.execute_batch(
        "INSERT INTO sources(id, kind, title) VALUES (8, 'youtube_video', 'Future Days'), \
             (9, 'unknown_media', 'Frozen Pattern 1'), (10, 'unknown_media', 'Resampled Recording');
         INSERT INTO source_refs(source_id, provider, ref_kind, ref_value, url) VALUES \
             (8, 'youtube', 'video', 'dE_g4mKhC24', 'https://www.youtube.com/watch?v=dE_g4mKhC24'), \
             (8, 'discogs', 'release', '555', NULL);
         INSERT INTO sample_origins(dedupe_key, sample_id, source_id, method) VALUES \
             ('legacy_ipfs:QmC', 3, 8, 'legacy_migration'), ('legacy_ipfs:QmD', 4, 9, 'legacy_migration'), \
             ('legacy_ipfs:QmE', 5, 10, 'legacy_migration');
         INSERT INTO sample_tags(sample_id, tag_id) VALUES (4, 1), (5, 1);",
    )
    .unwrap();
}

#[test]
fn converting_a_legacy_library_states_its_sources_as_journal_facts() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("samples.db");
    write_legacy_library(&db_path);
    let journal = dir.path().join("samples.jsonl");

    let mut db = SampleDb::open(&db_path).unwrap();
    let planned = db.convert_legacy_provenance(&LegacyConversionOptions { dry_run: true, ..Default::default() }).unwrap();
    let before = std::fs::metadata(&journal).unwrap().len();
    assert_eq!(db.effective_source(&hash('a'), "record").unwrap(), None, "a dry run writes nothing");

    let report = db.convert_legacy_provenance(&LegacyConversionOptions::default()).unwrap();
    assert_eq!(report, planned, "the dry run counts what the real run writes");
    assert_eq!((report.records, report.captures), (2, 1));
    assert_eq!((report.samples_linked_to_records, report.samples_linked_to_captures), (1, 1));
    assert_eq!((report.aliases, report.frozen, report.resampled), (4, 1, 1));
    assert_eq!(report.sources_dropped, 2, "the unknown_media rows");
    assert!(std::fs::metadata(&journal).unwrap().len() > before);

    let again = db.convert_legacy_provenance(&LegacyConversionOptions::default()).unwrap();
    assert!(again.already_converted);
    drop(db);

    // Everything below is read from an index rebuilt from the journal alone,
    // with the legacy tables gone.
    std::fs::remove_file(&db_path).unwrap();
    let db = SampleDb::open(&db_path).unwrap();

    let record = db.effective_source(&hash('a'), "record").unwrap().expect("the Discogs sample has its record");
    assert_eq!(record.title.as_deref(), Some("Jere McAllister - What I Do"), "the stray length byte is gone");
    assert_eq!(record.image_hash, Some(hash('f')));
    assert_eq!(db.effective_source(&hash('b'), "record").unwrap().map(|s| s.uid), Some(record.uid.clone()), "its region inherits");

    let capture = db.effective_capture(&hash('c')).unwrap().expect("the dig has its video");
    let capture = db.capture(&capture).unwrap().unwrap();
    assert_eq!((capture.medium.as_str(), capture.reference.as_deref()), ("youtube", Some("dE_g4mKhC24")));
    let via_video = db.effective_source(&hash('c'), "record").unwrap().expect("the video was identified as a release");
    assert_ne!(via_video.uid, record.uid);

    assert_eq!(db.sample_for_alias("ipfs", "QmD").unwrap(), Some(hash('d')));
    let method = |digit: char| -> Option<String> {
        db.connection()
            .query_row(
                "SELECT d.method FROM sample_derivations d JOIN samples s ON s.id = d.sample_id WHERE s.hash = ?",
                params![hash(digit)],
                |row| row.get(0),
            )
            .optional()
            .unwrap()
    };
    assert_eq!(method('d').as_deref(), Some("freeze"));
    assert_eq!(method('e').as_deref(), Some("resample"));
    assert_eq!(method('b').as_deref(), Some("region"), "a region keeps its parent");
    assert_eq!(db.effective_source(&hash('d'), "record").unwrap(), None, "an unknown source is no source");
}

#[test]
fn legacy_tables_are_dropped_only_after_conversion() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("samples.db");
    write_legacy_library(&db_path);
    let mut db = SampleDb::open(&db_path).unwrap();

    assert!(db.drop_legacy_provenance_tables().is_err());
    db.convert_legacy_provenance(&LegacyConversionOptions::default()).unwrap();
    db.drop_legacy_provenance_tables().unwrap();

    let left: i64 = db
        .connection()
        .query_row("SELECT COUNT(*) FROM sqlite_master WHERE name LIKE 'legacy\\_%' ESCAPE '\\'", [], |row| row.get(0))
        .unwrap();
    assert_eq!(left, 0);
    assert!(db.effective_source(&hash('a'), "record").unwrap().is_some());
}

#[test]
fn the_browser_reads_what_a_sample_is_from_and_filters_by_it() {
    let mut db = db_with_samples(&['a', 'c', 'd']);
    db.insert_region_sample(&hash('b'), Some("chop"), &[], &region_of(&hash('a'))).unwrap();
    let record = db
        .put_source(SourceFact {
            fields: fields(json!({"creator": "Lyn Collins", "title": "Think", "year": 1972, "label": "People"})),
            ..Default::default()
        })
        .unwrap();
    let gear = db
        .put_source(SourceFact {
            source_kind: Some("gear".to_string()),
            fields: fields(json!({"title": "SP-1200"})),
            ..Default::default()
        })
        .unwrap();
    let capture = db
        .put_capture(CaptureFact {
            medium: Some("youtube".to_string()),
            reference: Some("abc".to_string()),
            title: Some("A video".to_string()),
            ..Default::default()
        })
        .unwrap();
    db.set_sample_source(&[&hash('a')], None, Some(&record)).unwrap();
    db.set_sample_source(&[&hash('b')], None, Some(&gear)).unwrap();
    db.set_sample_capture(&[&hash('c')], Some(&capture), None, None).unwrap();

    // The region reports the record it inherits and the gear of its own.
    let found = db.provenance_for(&hash('b')).unwrap();
    let kinds: Vec<&str> = found.sources.iter().map(|source| source.kind.as_str()).collect();
    assert_eq!(kinds, ["record", "gear"], "records first");
    assert_eq!(found.sources[0].label.as_deref(), Some("People"));
    assert_eq!(db.provenance_for(&hash('c')).unwrap().capture.map(|c| c.uid), Some(capture.clone()));
    assert!(db.provenance_for(&hash('d')).unwrap().is_empty());

    let listed = db.list_sources("record").unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].source.uid.as_str(), listed[0].samples), (record.as_str(), 2), "the region counts");

    let hashes = |filter: &str| -> Vec<String> {
        let mut found: Vec<String> =
            db.query(&[], &[], None, false, &[filter]).unwrap().into_iter().map(|row| row.hash).collect();
        found.sort();
        found
    };
    assert_eq!(hashes(&format!("source/{record}")), [hash('a'), hash('b')]);
    assert_eq!(hashes(&format!("source/{gear}")), [hash('b')]);
    assert_eq!(hashes(&format!("capture/{capture}")), [hash('c')]);
    assert_eq!(hashes("unsourced/record"), [hash('c'), hash('d')]);
    assert_eq!(hashes("made/region"), [hash('b')]);
}

#[test]
fn a_grid_of_sources_orders_by_year_by_name_or_by_when_its_samples_were_added() {
    let mut db = db_with_samples(&['a', 'b', 'c']);
    let mut record = |creator: &str, year: i64, sample: char| {
        let uid = db
            .put_source(SourceFact {
                fields: fields(json!({"creator": creator, "title": "LP", "year": year})),
                ..Default::default()
            })
            .unwrap();
        db.set_sample_source(&[&hash(sample)], None, Some(&uid)).unwrap();
    };
    // Sample a went in first and c last.
    record("Zapp", 1980, 'a');
    record("Marvin Gaye", 1971, 'b');
    record("Aretha Franklin", 1975, 'c');
    let order = |sort: &str| -> Vec<String> {
        db.list_sources_matching("record", &[], &[], None, crate::sample_db::SourceSort::parse(sort))
            .unwrap()
            .into_iter()
            .map(|listing| listing.source.creator.unwrap())
            .collect()
    };
    assert_eq!(order("year-desc"), ["Zapp", "Aretha Franklin", "Marvin Gaye"]);
    assert_eq!(order("anything else"), order("year-desc"), "newest year first unless asked");
    assert_eq!(order("year"), ["Marvin Gaye", "Aretha Franklin", "Zapp"]);
    assert_eq!(order("added-desc"), ["Aretha Franklin", "Marvin Gaye", "Zapp"]);
    assert_eq!(order("added"), ["Zapp", "Marvin Gaye", "Aretha Franklin"]);
    assert_eq!(order("name"), ["Aretha Franklin", "Marvin Gaye", "Zapp"]);
    assert_eq!(order("name-desc"), ["Zapp", "Marvin Gaye", "Aretha Franklin"]);
}

#[test]
fn freezes_and_resamples_are_offered_as_facets() {
    let db = db_with_samples(&['a', 'b']);
    insert_unparented_derivation(db.connection(), &hash('a'), "freeze").unwrap();
    insert_unparented_derivation(db.connection(), &hash('b'), "resample").unwrap();
    let facets: Vec<(String, usize)> = db
        .list_origins()
        .unwrap()
        .into_iter()
        .filter(|facet| facet.name.starts_with("made/"))
        .map(|facet| (facet.name, facet.count))
        .collect();
    assert_eq!(facets, [("made/freeze".to_string(), 1), ("made/resample".to_string(), 1)]);
    let rows = db.query(&[], &[], None, false, &["made/freeze"]).unwrap();
    assert_eq!(rows.iter().map(|row| row.hash.clone()).collect::<Vec<_>>(), [hash('a')]);
}

#[test]
fn a_grid_is_handed_small_copies_of_the_covers() {
    let dir = tempfile::tempdir().unwrap();
    let mut db = SampleDb::open(&dir.path().join("samples.db")).unwrap();
    let assets = dir.path().join(crate::sample_db::ASSETS_DIR);
    std::fs::create_dir_all(&assets).unwrap();
    image::RgbImage::from_pixel(600, 400, image::Rgb([200, 40, 40]))
        .save(assets.join(format!("{}.jpg", hash('f'))))
        .unwrap();
    db.insert_sample_with_tags(&hash('a'), Some("dig"), &[]).unwrap();
    let record = db
        .put_source(SourceFact {
            fields: fields(json!({"title": "A record"})),
            assets: vec![SourceImage { role: "front".to_string(), hash: hash('f'), ext: Some("jpg".to_string()), mime_type: None }],
            ..Default::default()
        })
        .unwrap();
    db.set_sample_source(&[&hash('a')], None, Some(&record)).unwrap();

    assert_eq!(db.source_kinds().unwrap(), [("record".to_string(), 1)]);
    let thumb = db.asset_thumbnail_path(&hash('f'), 256).expect("the cover has a small copy");
    assert!(thumb.ends_with(format!("thumbs/{}-256.jpg", hash('f'))));
    let (width, height) = image::image_dimensions(&thumb).unwrap();
    assert_eq!((width, height), (256, 171), "scaled to fit, keeping its shape");
    assert_eq!(db.asset_thumbnail_path(&hash('f'), 256), Some(thumb), "made once");
    assert_eq!(db.asset_thumbnail_path(&hash('0'), 256), None, "an image the library does not have");
}

#[test]
fn the_cover_grid_is_narrowed_by_the_same_filters_as_the_list() {
    let mut db = SampleDb::open_in_memory().unwrap();
    db.insert_sample_with_tags(&hash('a'), Some("amen"), &["breaks".to_string()]).unwrap();
    db.insert_sample_with_tags(&hash('b'), Some("stab"), &["keys".to_string()]).unwrap();
    db.insert_sample_with_tags(&hash('c'), Some("pad"), &["keys".to_string()]).unwrap();
    let record = |db: &mut SampleDb, title: &str| {
        db.put_source(SourceFact { fields: fields(json!({"title": title})), ..Default::default() }).unwrap()
    };
    let winstons = record(&mut db, "Color Him Father");
    let benson = record(&mut db, "In Flight");
    db.set_sample_source(&[&hash('a'), &hash('b')], None, Some(&winstons)).unwrap();
    db.set_sample_source(&[&hash('c')], None, Some(&benson)).unwrap();

    let listed = |tags: &[&str], origins: &[&str], text: Option<&str>| -> Vec<(String, usize)> {
        db.list_sources_matching("record", tags, origins, text, Default::default())
            .unwrap()
            .into_iter()
            .map(|listing| (listing.source.title.unwrap(), listing.samples))
            .collect()
    };
    let named = |title: &str, count: usize| (title.to_string(), count);

    assert_eq!(listed(&[], &[], None), [named("Color Him Father", 2), named("In Flight", 1)]);
    // A tag leaves the records that have such samples, counting only those.
    assert_eq!(listed(&["breaks"], &[], None), [named("Color Him Father", 1)]);
    assert_eq!(listed(&["keys"], &[], None), [named("Color Him Father", 1), named("In Flight", 1)]);
    assert_eq!(listed(&["breaks", "keys"], &[], None), []);
    // Text finds a record by its own name, or by a sample of it.
    assert_eq!(listed(&[], &[], Some("flight")), [named("In Flight", 1)]);
    assert_eq!(listed(&[], &[], Some("amen")), [named("Color Him Father", 1)]);
    // Other filters apply too.
    assert_eq!(listed(&[], &[&format!("source/{benson}")], None), [named("In Flight", 1)]);
}
