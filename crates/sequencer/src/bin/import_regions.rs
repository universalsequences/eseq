//! Adds a list of regions to the sample library, each through the same path
//! as Save Region (`sample_import::import_region_sample`): the range is cut
//! from its parent, stored by content hash, journaled, and remembers where it
//! came from.
//!
//! `cargo run --profile fast -p sequencer --bin import_regions -- <samples.db> <manifest.json>`
//!
//! The manifest is a JSON list of `{parent, start, end, title, tags}`
//! (`parent` a sample file, `start`/`end` in seconds). A region whose audio
//! is already in the library keeps its existing entry, so a rerun adds
//! nothing. Prints one line per region to stdout: `new|had <hash> <title>`.

use std::path::{Path, PathBuf};

use sequencer::{sample_db::SampleDb, sample_import::import_region_sample};

#[derive(serde::Deserialize)]
struct Entry {
    parent: PathBuf,
    start: f64,
    end: f64,
    title: String,
    #[serde(default)]
    tags: Vec<String>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [db_path, manifest] = args.as_slice() else {
        return Err("usage: import_regions <samples.db> <manifest.json>".into());
    };
    let db_path = Path::new(db_path);
    let sample_dir = db_path.parent().unwrap_or_else(|| Path::new(".")).join("samples");
    let entries: Vec<Entry> = serde_json::from_slice(&std::fs::read(manifest)?)?;
    let mut db = SampleDb::open(db_path)?;
    let (mut new, mut had, mut failed) = (0usize, 0usize, 0usize);
    for entry in &entries {
        match import_region_sample(
            &entry.parent, entry.start, entry.end, &entry.title, &entry.tags, &sample_dir, &mut db,
        ) {
            Ok(stored) => {
                if stored.inserted { new += 1 } else { had += 1 }
                println!("{} {} {}", if stored.inserted { "new" } else { "had" }, stored.hash, entry.title);
            }
            Err(error) => {
                failed += 1;
                println!("failed {} {}: {error}", entry.parent.display(), entry.title);
            }
        }
    }
    eprintln!("{} regions: {new} new, {had} already in the library, {failed} failed", entries.len());
    Ok(())
}
