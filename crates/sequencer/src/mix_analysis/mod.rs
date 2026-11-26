//! Measuring a mix: loudness, spectral balance and low-end width as numbers.
//!
//! This is the one measurement core behind everything that judges a mix
//! without ears: the agent's audio analysis tools, which compare a project
//! with a reference track, and the realtime meter effects. [`loudness`] and
//! [`bands`] are streaming and audio-thread safe; [`report`] runs them over a
//! file or a buffer, optionally over one time range of it, and compares two
//! results at matched loudness.

pub mod bands;
pub mod filterbank;
pub mod loudness;
pub mod low_end;
pub mod report;
pub mod tap;

pub use bands::{BandAnalyzer, BAND_CENTRES_HZ, BAND_COUNT};
pub use loudness::LoudnessMeter;
pub use low_end::{LowEnd, LowEndAnalyzer};
pub use report::{analyze, analyze_file, build_report, compare, MixDiff, MixReport};
pub use tap::{add_stem_tap, StemMeter};
