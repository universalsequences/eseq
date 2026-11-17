//! Converts a sample library's pre-provenance source rows (the old browser
//! DAW's Discogs releases, YouTube videos, and IPFS ids) into journal facts.
//! See `docs/sample-provenance-spec.md` §7.
//!
//! `cargo run --profile fast -p sequencer --bin convert_legacy_provenance -- <samples.db> [--dry-run] [--youtube-thumbs <dir>] [--drop-legacy]`
//!
//! The facts are appended to `samples.jsonl` beside the database, so quit the
//! app first and back both files up. It runs once per library; a rerun
//! reports that and writes nothing. `--drop-legacy` removes the `legacy_*`
//! tables afterwards and may be given on its own later.

use std::path::{Path, PathBuf};

use sequencer::sample_db::{LegacyConversionOptions, SampleDb};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut db_path: Option<PathBuf> = None;
    let mut options = LegacyConversionOptions::default();
    let mut drop_legacy = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dry-run" => options.dry_run = true,
            "--drop-legacy" => drop_legacy = true,
            "--youtube-thumbs" => {
                options.youtube_thumbs = Some(args.next().ok_or("--youtube-thumbs needs a directory")?.into());
            }
            other if db_path.is_none() && !other.starts_with("--") => db_path = Some(other.into()),
            other => return Err(format!("unexpected argument {other}").into()),
        }
    }
    let Some(db_path) = db_path else {
        return Err("usage: convert_legacy_provenance <samples.db> [--dry-run] [--youtube-thumbs <dir>] [--drop-legacy]".into());
    };
    if !Path::new(&db_path).is_file() {
        return Err(format!("{} is not a file", db_path.display()).into());
    }

    let mut db = SampleDb::open(&db_path)?;
    let report = db.convert_legacy_provenance(&options)?;
    if report.nothing_to_convert {
        println!("no legacy source tables in {}", db_path.display());
    } else if report.already_converted {
        println!("{} was already converted", db_path.display());
    } else {
        println!("{}", if options.dry_run { "would write:" } else { "wrote:" });
        println!("  {} records, {} captures", report.records, report.captures);
        println!(
            "  {} samples linked to a record, {} to a capture",
            report.samples_linked_to_records, report.samples_linked_to_captures
        );
        println!("  {} IPFS aliases", report.aliases);
        println!("  {} freezes, {} resamples", report.frozen, report.resampled);
        println!("  {} thumbnails stored", report.thumbnails);
        println!("  {} legacy sources with nothing to keep", report.sources_dropped);
    }
    if drop_legacy && !options.dry_run {
        db.drop_legacy_provenance_tables()?;
        println!("dropped the legacy tables");
    }
    Ok(())
}
