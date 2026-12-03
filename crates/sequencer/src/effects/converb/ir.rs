//! ConVerb impulse-response loading, shaping, partitioning, and library discovery.
//!
//! Full raw stereo (or 4-channel true-stereo) IRs are decoded via `symphonia` / WAV,
//! resampled once to the host sample rate, and held in memory as [`RawIr`].
//!
//! Non-destructive shaping ([`IrShape`]) transforms a [`RawIr`] into a
//! [`PreparedIr`] ready for the zero-latency 3-tier non-uniform partitioned
//! convolver:
//! - **Size** (`0.25..=5.0`): windowed-sinc resamples the IR in memory (capped at
//!   [`MAX_IR_SECONDS`] at host SR).
//! - **Decay** (`0.05..=20.0` s): sets the effective endpoint and applies a smooth
//!   exponential decay curve + fade-out without changing pitch; empty tail partitions
//!   are dropped automatically.
//! - **Attack** (`0.0..=500.0` ms): applies a raised-cosine onset fade-in.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use rustfft::num_complex::Complex32;
use rustfft::{Fft, FftPlanner};

// ── Partition geometry (must stay consistent with convolver.rs) ──

/// Tier 0: direct time-domain FIR head length (samples). Gives 0-sample latency.
pub const HEAD_LEN: usize = 128;

/// Tier 1: short uniform partitioned overlap-add (`[128, 2048)`).
pub const T1_HOP: usize = 128;
pub const T1_FFT: usize = T1_HOP * 2; // 256
pub const T1_BINS: usize = T1_FFT / 2 + 1; // 129
pub const T1_START: usize = HEAD_LEN; // 128
pub const T1_MAX_PARTS: usize = 15; // 15 * 128 = 1920 -> covers [128, 2048)

/// Tier 2: medium amortized partitioned overlap-add (`[2048, 8192)`).
/// Amortized over `T2_HOP / T1_HOP = 8` sub-blocks, so earliest causal offset is `2 * T2_HOP`.
pub const T2_HOP: usize = 1024;
pub const T2_FFT: usize = T2_HOP * 2; // 2048
pub const T2_BINS: usize = T2_FFT / 2 + 1; // 1025
pub const T2_START: usize = 2 * T2_HOP; // 2048
pub const T2_MAX_PARTS: usize = 6; // 6 * 1024 = 6144 -> covers [2048, 8192)

/// Tier 3: long tail amortized partitioned overlap-add (`[8192, max_ir_len)`).
/// Amortized over `T3_HOP / T1_HOP = 32` sub-blocks, so earliest causal offset is `2 * T3_HOP`.
pub const T3_HOP: usize = 4096;
pub const T3_FFT: usize = T3_HOP * 2; // 8192
pub const T3_BINS: usize = T3_FFT / 2 + 1; // 4097
pub const T3_START: usize = 2 * T3_HOP; // 8192

const _: () = assert!(T1_START + T1_MAX_PARTS * T1_HOP == T2_START);
const _: () = assert!(T2_START + T2_MAX_PARTS * T2_HOP == T3_START);

/// Live Spectral Warp convolver geometry — exact linear partitioned overlap-add
/// with causal diffuse carriers and Fejér time-limited real magnitude kernels:
/// - Input block: `L_x = WARP_HOP = 1024` (unwindowed exact partition of unity)
/// - Diffuse carrier: `L_c = WARP_WIN = 2048` (`sqrt-Hann(2048)` at `[512, 2560)`)
/// - Zero-phase IR magnitude kernel: Fejér-windowed to `[-512, +512]` (`M[q, k] >= 0`)
/// - Total linear convolution support: `[0, 1023] + [0, 3071] = [0, 4094] < 4096`
///   => exact LTI linear convolution with zero STFT time-aliasing sidebands and
///   zero circular wrap-around.
pub const WARP_HOP: usize = 1024;
pub const WARP_WIN: usize = 2048;
pub const WARP_FFT: usize = 4096;
pub const WARP_BINS: usize = WARP_FFT / 2 + 1; // 2049
/// Half-width of the Fejér-windowed zero-phase IR magnitude kernel in samples.
/// At `256` samples, even the worst-case `-12 st` downward shift (2× time stretch)
/// stays strictly inside `[-512, +512]`, fitting cleanly into `WARP_FFT = 4096`
/// alongside `L_x = 1024` and `L_c = 2048` (`1024 + 2048 + 1024 - 1 = 4095 < 4096`).
pub const WARP_KERNEL_HALF: usize = 256;
/// Simultaneous live convolved partitions (~2.05 s @ 48 kHz; source spectrogram
/// still spans the entire shaped IR up to 20 s for live `Scan` scrubbing).
pub const MAX_WARP_PARTS: usize = 96;

const _: () = assert!(WARP_HOP + WARP_WIN + 4 * WARP_KERNEL_HALF <= WARP_FFT);
const _: () = assert!(WARP_HOP % T1_HOP == 0);

/// Hard upper bound on shaped IR duration in seconds (matches Ableton Hybrid Reverb's 20 s).
pub const MAX_IR_SECONDS: f32 = 20.0;
pub const MIN_IR_SIZE: f32 = 0.25;
pub const MAX_IR_SIZE: f32 = 5.0;
pub const MIN_IR_DECAY_S: f32 = 0.05;
pub const MAX_IR_DECAY_S: f32 = MAX_IR_SECONDS;
pub const MAX_IR_ATTACK_MS: f32 = 500.0;

/// Number of min/max buckets published to the UI waveform display.
pub const WAVEFORM_PREVIEW_BUCKETS: usize = 256;

/// Persisted IR reference for the bundled default impulse response.
pub const DEFAULT_IR_REF: &str = "lexicon-300-rich-plate";
pub const DEFAULT_IR_NAME: &str = "Lexicon 300 Rich Plate";

/// Shared lock-free FFT plans reused across IR preparation and all live convolvers.
pub struct ConvolverFftPlans {
    pub t1_fwd: Arc<dyn Fft<f32>>,
    pub t1_inv: Arc<dyn Fft<f32>>,
    pub t2_fwd: Arc<dyn Fft<f32>>,
    pub t2_inv: Arc<dyn Fft<f32>>,
    pub t3_fwd: Arc<dyn Fft<f32>>,
    pub t3_inv: Arc<dyn Fft<f32>>,
    pub warp_fwd: Arc<dyn Fft<f32>>,
    pub warp_inv: Arc<dyn Fft<f32>>,
}

pub fn fft_plans() -> &'static ConvolverFftPlans {
    static PLANS: OnceLock<ConvolverFftPlans> = OnceLock::new();
    PLANS.get_or_init(|| {
        let mut planner = FftPlanner::<f32>::new();
        ConvolverFftPlans {
            t1_fwd: planner.plan_fft_forward(T1_FFT),
            t1_inv: planner.plan_fft_inverse(T1_FFT),
            t2_fwd: planner.plan_fft_forward(T2_FFT),
            t2_inv: planner.plan_fft_inverse(T2_FFT),
            t3_fwd: planner.plan_fft_forward(T3_FFT),
            t3_inv: planner.plan_fft_inverse(T3_FFT),
            warp_fwd: planner.plan_fft_forward(WARP_FFT),
            warp_inv: planner.plan_fft_inverse(WARP_FFT),
        }
    })
}

/// Stereo topology of a decoded/prepared impulse response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IrTopology {
    /// Independent L→L and R→R channels (mono IRs duplicate into both).
    Stereo,
    /// 4-channel true-stereo matrix: L→L, L→R, R→L, R→R.
    TrueStereo,
}

/// Non-destructive shaping parameters applied to a [`RawIr`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IrShape {
    /// Resampling ratio (`0.25..=5.0`, `1.0` = original pitch & length).
    pub size: f32,
    /// Effective decay / endpoint duration in seconds (`0.05..=20.0`).
    /// When `>= sized_duration`, no truncation or decay envelope is applied.
    pub decay_s: f32,
    /// Onset fade-in duration in milliseconds (`0.0..=500.0`).
    pub attack_ms: f32,
}

impl Default for IrShape {
    fn default() -> Self {
        Self {
            size: 1.0,
            decay_s: MAX_IR_DECAY_S,
            attack_ms: 0.0,
        }
    }
}

impl IrShape {
    pub fn sanitized(self) -> Self {
        Self {
            size: if self.size.is_finite() {
                self.size.clamp(MIN_IR_SIZE, MAX_IR_SIZE)
            } else {
                1.0
            },
            decay_s: if self.decay_s.is_finite() {
                self.decay_s.clamp(MIN_IR_DECAY_S, MAX_IR_DECAY_S)
            } else {
                MAX_IR_DECAY_S
            },
            attack_ms: if self.attack_ms.is_finite() {
                self.attack_ms.clamp(0.0, MAX_IR_ATTACK_MS)
            } else {
                0.0
            },
        }
    }

    /// Quantized equality key for debouncing / caching (avoids spurious re-preps
    /// from float noise while staying responsive to UI edits).
    pub fn quantized_key(self) -> (u32, u32, u32) {
        let s = self.sanitized();
        (
            (s.size * 1000.0).round() as u32,
            (s.decay_s * 1000.0).round() as u32,
            (s.attack_ms * 10.0).round() as u32,
        )
    }
}

/// Full decoded impulse response held in host memory at the host sample rate.
#[derive(Clone, Debug)]
pub struct RawIr {
    pub sample_rate: u32,
    pub topology: IrTopology,
    /// Channel paths in host sample rate:
    /// - `Stereo`: `[ll, rr]`
    /// - `TrueStereo`: `[ll, lr, rl, rr]`
    pub channels: Vec<Vec<f32>>,
    /// Normalization gain already applied (kept for diagnostics).
    pub norm_gain: f32,
    /// Raw waveform min/max peak buckets (signed `[-1, 1]`, interleaved `[min0, max0, ...]`)
    /// computed from the unshaped IR for fast UI preview.
    pub preview_peaks: Vec<f32>,
}

impl RawIr {
    /// Duration of the unshaped IR in seconds.
    pub fn duration_seconds(&self) -> f32 {
        let frames = self.channels.first().map_or(0, Vec::len);
        frames as f32 / self.sample_rate.max(1) as f32
    }

    /// Construct a `RawIr` directly from stereo (L, R) slices at `sample_rate`
    /// without normalizing (primarily for deterministic unit tests and synthetic IRs).
    pub fn from_stereo_unnormalized(left: Vec<f32>, right: Vec<f32>, sample_rate: u32) -> Self {
        let len = left.len().max(right.len());
        let mut l = left;
        let mut r = right;
        l.resize(len, 0.0);
        r.resize(len, 0.0);
        let preview_peaks = compute_preview_peaks(&l, &r, WAVEFORM_PREVIEW_BUCKETS);
        Self {
            sample_rate: sample_rate.max(1),
            topology: IrTopology::Stereo,
            channels: vec![l, r],
            norm_gain: 1.0,
            preview_peaks,
        }
    }

    /// Construct a 4-channel true-stereo `RawIr` `[ll, lr, rl, rr]` without normalizing.
    pub fn from_true_stereo_unnormalized(
        ll: Vec<f32>,
        lr: Vec<f32>,
        rl: Vec<f32>,
        rr: Vec<f32>,
        sample_rate: u32,
    ) -> Self {
        let len = ll.len().max(lr.len()).max(rl.len()).max(rr.len());
        let mut channels = vec![ll, lr, rl, rr];
        for ch in &mut channels {
            ch.resize(len, 0.0);
        }
        let preview_peaks = compute_preview_peaks(&channels[0], &channels[3], WAVEFORM_PREVIEW_BUCKETS);
        Self {
            sample_rate: sample_rate.max(1),
            topology: IrTopology::TrueStereo,
            channels,
            norm_gain: 1.0,
            preview_peaks,
        }
    }
}

/// Partitioned frequency-domain data for one convolution path (e.g. `L→L`).
#[derive(Clone, Debug)]
pub struct ChannelPartitions {
    /// Direct FIR taps for samples `0..HEAD_LEN`.
    pub head: [f32; HEAD_LEN],
    /// Tier 1 half-spectrum partitions (`t1_parts * T1_BINS`).
    pub t1: Vec<Complex32>,
    pub t1_parts: usize,
    /// Tier 2 half-spectrum partitions (`t2_parts * T2_BINS`).
    pub t2: Vec<Complex32>,
    pub t2_parts: usize,
    /// Tier 3 half-spectrum partitions (`t3_parts * T3_BINS`).
    pub t3: Vec<Complex32>,
    pub t3_parts: usize,
}

/// Uniform Hann-windowed magnitude spectrogram of the shaped IR for the
/// real-time Diffuse-Phase Spectral Warp convolver.
///
/// Each frame `q` holds the real positive half-spectrum magnitudes `|FFT(h_q * hann)|`
/// (`WARP_WIN = 1024`, `WARP_HOP = 512`, `WARP_FFT = 2048`, `WARP_BINS = 1025`).
/// Driving fixed, stereo-decorrelated Hann-windowed diffuse noise carriers with
/// these smooth real magnitudes eliminates 94 Hz grain-repeat comb buzz, phase-jump
/// LFO glitches when scrubbing `Scan`, and complex-lerp band cancellation.
#[derive(Clone, Debug)]
pub struct UniformSpectralIr {
    pub num_frames: usize,
    /// Per-path real positive magnitude spectrograms (`num_frames * WARP_BINS` per path).
    pub paths: Vec<Vec<f32>>,
    /// Per-frame mean energy across paths for level-compensated scanning & freezing.
    pub frame_energy: Vec<f32>,
    /// Reference energy over `0..min(num_frames, MAX_WARP_PARTS)`.
    pub ref_energy: f32,
}

/// Immutable, audio-thread-ready partitioned IR snapshot.
#[derive(Clone, Debug)]
pub struct PreparedIr {
    pub generation: u64,
    pub sample_rate: u32,
    pub topology: IrTopology,
    pub shape: IrShape,
    /// Active shaped IR length in samples (capped at `MAX_IR_SECONDS * sample_rate`).
    pub active_samples: usize,
    /// Duration of the shaped IR in seconds (`active_samples / sample_rate`).
    pub active_seconds: f32,
    /// Partitioned channels: `[ll, rr]` for `Stereo`, `[ll, lr, rl, rr]` for `TrueStereo`.
    pub paths: Vec<ChannelPartitions>,
    /// Uniform Hann-windowed spectral representation for live Warp convolution.
    pub warp: UniformSpectralIr,
    /// Shaped waveform preview peaks (`WAVEFORM_PREVIEW_BUCKETS * 2` floats: `[min, max, ...]`).
    pub preview_peaks: Vec<f32>,
    /// Compact mono preview PCM (up to 4096 samples) for GPU `SampleBuffer` registration.
    pub preview_pcm: Vec<f32>,
}

impl PreparedIr {
    pub fn max_t1_parts(&self) -> usize {
        self.paths.iter().map(|p| p.t1_parts).max().unwrap_or(0)
    }

    pub fn max_t2_parts(&self) -> usize {
        self.paths.iter().map(|p| p.t2_parts).max().unwrap_or(0)
    }

    pub fn max_t3_parts(&self) -> usize {
        self.paths.iter().map(|p| p.t3_parts).max().unwrap_or(0)
    }
}

/// One discoverable impulse response in `content/impulses/` for the IR browser UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImpulseCatalogEntry {
    /// Category / folder name (`"Factory"` for root-level impulses).
    pub category: String,
    /// Human-readable display name.
    pub name: String,
    /// Persisted reference string (relative to `impulses_dir` or `"lexicon-300-rich-plate"`).
    pub reference: String,
    /// Absolute path on disk.
    pub path: PathBuf,
}

/// Absolute path to the bundled default IR, if present on disk.
pub fn default_ir_path() -> Option<PathBuf> {
    let p = crate::app_paths::app_paths()
        .impulses_dir()
        .join("lexicon-300-rich-plate.wav");
    p.exists().then_some(p)
}

/// Scan `impulses_dir` recursively for supported audio IR files, sorted by
/// `(category, name)` with the default IR placed first in `"Factory"`.
pub fn scan_impulse_catalog(impulses_dir: &Path) -> Vec<ImpulseCatalogEntry> {
    let mut entries = Vec::new();
    if !impulses_dir.exists() {
        return entries;
    }
    collect_impulses(impulses_dir, impulses_dir, &mut entries);
    entries.sort_by(|a, b| {
        let a_default = a.reference == DEFAULT_IR_REF;
        let b_default = b.reference == DEFAULT_IR_REF;
        b_default
            .cmp(&a_default)
            .then_with(|| a.category.to_ascii_lowercase().cmp(&b.category.to_ascii_lowercase()))
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    entries
}

fn collect_impulses(root: &Path, dir: &Path, out: &mut Vec<ImpulseCatalogEntry>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_impulses(root, &path, out);
            continue;
        }
        if !is_supported_ir_file(&path) {
            continue;
        }
        let rel = match path.strip_prefix(root) {
            Ok(r) => r,
            Err(_) => continue,
        };
        let parent = rel.parent().and_then(|p| p.to_str()).unwrap_or("");
        let category = if parent.is_empty() {
            "Factory".to_string()
        } else {
            humanize_label(parent)
        };
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Impulse");
        let name = humanize_label(stem);
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let reference = if rel_str == "lexicon-300-rich-plate.wav" {
            DEFAULT_IR_REF.to_string()
        } else {
            format!("impulse:{rel_str}")
        };
        out.push(ImpulseCatalogEntry {
            category,
            name,
            reference,
            path,
        });
    }
}

pub fn is_supported_ir_file(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    matches!(ext.as_str(), "wav" | "aif" | "aiff" | "flac" | "mp3")
}

/// Resolve a factory catalog IR reference (`"lexicon-300-rich-plate"` or `"impulse:<rel>"`).
pub fn resolve_catalog_ir_ref(reference: &str) -> Option<PathBuf> {
    let impulses_dir = crate::app_paths::app_paths().impulses_dir();
    if reference == DEFAULT_IR_REF {
        let p = impulses_dir.join("lexicon-300-rich-plate.wav");
        return p.exists().then_some(p);
    }
    if let Some(rel) = reference.strip_prefix("impulse:") {
        let candidate = impulses_dir.join(rel);
        if candidate.exists() && candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn humanize_label(raw: &str) -> String {
    raw.split(['/', '-', '_'])
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => {
                    let mut word = String::new();
                    for c in first.to_uppercase() {
                        word.push(c);
                    }
                    word.push_str(chars.as_str());
                    word
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Decode an audio file into a [`RawIr`] resampled to `host_sr`, peak-normalized
/// with energy-safe wet scaling so arbitrary IRs sit in a musical gain range.
pub fn decode_raw_ir(path: &Path, host_sr: u32) -> Result<RawIr, String> {
    let decoded = decode_audio_preserving_channels(path)?;
    if decoded.samples.is_empty() || decoded.channels == 0 {
        return Err(format!("IR file {} contains no audio samples", path.display()));
    }
    let host_sr = host_sr.max(1);
    let src_sr = decoded.sample_rate.max(1) as f32;
    let ch_count = decoded.channels;
    let frames = decoded.samples.len() / ch_count;
    if frames == 0 {
        return Err(format!("IR file {} contains no audio frames", path.display()));
    }

    let (topology, mut channels) = if ch_count >= 4 {
        let mut c = vec![Vec::with_capacity(frames); 4];
        for f in 0..frames {
            let base = f * ch_count;
            c[0].push(decoded.samples[base]);
            c[1].push(decoded.samples[base + 1]);
            c[2].push(decoded.samples[base + 2]);
            c[3].push(decoded.samples[base + 3]);
        }
        (IrTopology::TrueStereo, c)
    } else if ch_count == 2 {
        let mut l = Vec::with_capacity(frames);
        let mut r = Vec::with_capacity(frames);
        for f in 0..frames {
            let base = f * 2;
            l.push(decoded.samples[base]);
            r.push(decoded.samples[base + 1]);
        }
        (IrTopology::Stereo, vec![l, r])
    } else {
        let mono = decoded.samples[..frames].to_vec();
        (IrTopology::Stereo, vec![mono.clone(), mono])
    };

    // Resample once to host sample rate.
    if (src_sr - host_sr as f32).abs() > 0.5 {
        for ch in &mut channels {
            *ch = resample_sinc(ch, src_sr as f64, host_sr as f64);
        }
    }

    // Cap raw storage to MAX_IR_SECONDS at host SR (at 100% size) with a short
    // safety fade if an abnormally huge file (>20s) is dropped.
    let max_raw_samples = ((MAX_IR_SECONDS as f64) * (host_sr as f64)).round() as usize;
    for ch in &mut channels {
        if ch.len() > max_raw_samples {
            ch.truncate(max_raw_samples);
            apply_tail_fade(ch, 256);
        }
    }

    // RMS-informed normalization capped by peak so dense long IRs don't clip
    // while short spiky IRs stay audible.
    let norm_gain = compute_ir_norm_gain(&channels, topology);
    for ch in &mut channels {
        for s in ch.iter_mut() {
            *s = if s.is_finite() { *s * norm_gain } else { 0.0 };
        }
    }

    let preview_peaks = match topology {
        IrTopology::Stereo => compute_preview_peaks(&channels[0], &channels[1], WAVEFORM_PREVIEW_BUCKETS),
        IrTopology::TrueStereo => {
            compute_preview_peaks(&channels[0], &channels[3], WAVEFORM_PREVIEW_BUCKETS)
        }
    };

    Ok(RawIr {
        sample_rate: host_sr,
        topology,
        channels,
        norm_gain,
        preview_peaks,
    })
}

struct DecodedRaw {
    sample_rate: u32,
    channels: usize,
    samples: Vec<f32>,
}

fn decode_audio_preserving_channels(path: &Path) -> Result<DecodedRaw, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if ext == "wav" {
        // Use hound directly for WAV so 4-channel true-stereo IRs aren't downmixed.
        if let Ok(reader) = hound::WavReader::open(path) {
            let spec = reader.spec();
            let channels = spec.channels.max(1) as usize;
            let sample_rate = spec.sample_rate;
            let mut reader = reader;
            let samples: Result<Vec<f32>, String> = match spec.sample_format {
                hound::SampleFormat::Float => reader
                    .samples::<f32>()
                    .map(|s| s.map_err(|e| format!("read IR WAV sample: {e}")))
                    .collect(),
                hound::SampleFormat::Int => {
                    let shift = spec.bits_per_sample.saturating_sub(1).min(31);
                    let max = (1i64 << shift) as f32;
                    reader
                        .samples::<i32>()
                        .map(|s| {
                            s.map(|v| v as f32 / max)
                                .map_err(|e| format!("read IR WAV sample: {e}"))
                        })
                        .collect()
                }
            };
            if let Ok(samples) = samples {
                return Ok(DecodedRaw {
                    sample_rate,
                    channels,
                    samples,
                });
            }
        }
    }
    let decoded = crate::sample_import::decode_audio_file(path)?;
    Ok(DecodedRaw {
        sample_rate: decoded.sample_rate,
        channels: decoded.channels as usize,
        samples: decoded.samples,
    })
}

/// Energy-balanced IR normalization: targets unit energy (`sum(h^2) == 1.0`) per
/// output channel (so white noise convolved with the IR preserves roughly unity
/// RMS) while ensuring no tap exceeds `1.0` (so a delta IR stays `<= 1.0`).
fn compute_ir_norm_gain(channels: &[Vec<f32>], topology: IrTopology) -> f32 {
    let energy = |ch: &[f32]| -> f64 {
        ch.iter()
            .map(|&s| {
                let d = s as f64;
                d * d
            })
            .sum()
    };
    let out_energy = match topology {
        IrTopology::Stereo => energy(&channels[0]).max(energy(&channels[1])),
        IrTopology::TrueStereo => {
            let l_e = energy(&channels[0]) + energy(&channels[2]);
            let r_e = energy(&channels[1]) + energy(&channels[3]);
            l_e.max(r_e)
        }
    };
    let peak = channels
        .iter()
        .flat_map(|c| c.iter())
        .fold(0.0f32, |m, &s| if s.is_finite() { m.max(s.abs()) } else { m });
    if peak <= 1e-9 || out_energy <= 1e-18 {
        return 1.0;
    }
    let energy_gain = (1.0 / out_energy.sqrt()) as f32;
    let peak_cap = 1.0 / peak;
    // Clamp by peak cap so an impulse with a single 1.0 spike stays at 1.0,
    // and cap extreme gain boosts on nearly-silent files.
    energy_gain.min(peak_cap).min(16.0)
}

/// Apply [`IrShape`] (`Size`, `Decay`, `Attack`) to a [`RawIr`] and partition
/// every channel into our 3-tier zero-latency NUPC format.
pub fn prepare_ir(raw: &RawIr, shape: IrShape, generation: u64) -> PreparedIr {
    let shape = shape.sanitized();
    let sr = raw.sample_rate.max(1);
    let max_samples = ((MAX_IR_SECONDS as f64) * (sr as f64)).round() as usize;

    // 1. Shape each channel: Size (resample) -> Decay (endpoint + exp curve) -> Attack (fade-in).
    let mut shaped_channels: Vec<Vec<f32>> = Vec::with_capacity(raw.channels.len());
    for ch in &raw.channels {
        shaped_channels.push(shape_channel(ch, sr, shape, max_samples));
    }

    // Trim trailing near-zero silence across all channels equally so short decays
    // don't waste FFT partitions.
    let active_samples = trim_trailing_silence(&mut shaped_channels, sr);
    let active_seconds = active_samples as f32 / sr as f32;

    let preview_peaks = match raw.topology {
        IrTopology::Stereo => compute_preview_peaks(
            &shaped_channels[0],
            &shaped_channels[1],
            WAVEFORM_PREVIEW_BUCKETS,
        ),
        IrTopology::TrueStereo => compute_preview_peaks(
            &shaped_channels[0],
            &shaped_channels[3],
            WAVEFORM_PREVIEW_BUCKETS,
        ),
    };
    let preview_pcm = match raw.topology {
        IrTopology::Stereo => compute_preview_pcm(&shaped_channels[0], &shaped_channels[1], 32_768),
        IrTopology::TrueStereo => {
            compute_preview_pcm(&shaped_channels[0], &shaped_channels[3], 32_768)
        }
    };

    // 2. Partition each channel into Head + Tier 1 + Tier 2 + Tier 3 half-spectra.
    let plans = fft_plans();
    let mut paths = Vec::with_capacity(shaped_channels.len());
    for ch in &shaped_channels {
        paths.push(partition_channel(ch, plans));
    }

    // 3. Build uniform Hann-windowed, Fejér time-limited spectral grid for live Warp convolution.
    let warp = build_uniform_spectral_ir(
        &shaped_channels,
        active_samples,
        plans.warp_fwd.as_ref(),
        plans.warp_inv.as_ref(),
    );

    PreparedIr {
        generation,
        sample_rate: sr,
        topology: raw.topology,
        shape,
        active_samples,
        active_seconds,
        paths,
        warp,
        preview_peaks,
        preview_pcm,
    }
}

fn build_uniform_spectral_ir(
    shaped_channels: &[Vec<f32>],
    active_samples: usize,
    fft_fwd: &dyn Fft<f32>,
    fft_inv: &dyn Fft<f32>,
) -> UniformSpectralIr {
    let n_paths = shaped_channels.len().max(1);
    let num_frames = if active_samples == 0 {
        1
    } else {
        active_samples.div_ceil(WARP_HOP) + 1
    };

    // Exact partition-of-unity Hann window (`w[n] + w[n + WARP_HOP] == 1.0`).
    let mut hann = [0.0f32; WARP_WIN];
    for (n, dst) in hann.iter_mut().enumerate() {
        let phase = std::f32::consts::TAU * (n as f32) / (WARP_WIN as f32);
        *dst = 0.5 * (1.0 - phase.cos());
    }

    // Because `build_uniform_spectral_ir` stores magnitudes per overlapping Hann frame
    // (`sum w^2 = 3/8 * W`, while overlapping partition-of-unity sum is `1.0`),
    // incoherent summation across overlapping frames scales energy by `sum w^2 / hop = 3/4`.
    // Compensating by `sqrt(4/3)` keeps diffuse-phase convolution RMS-matched to Classic NUPC.
    const INCOHERENT_HANN_COMP: f32 = 1.154_700_5; // sqrt(4.0 / 3.0)

    let scratch_len = fft_fwd
        .get_inplace_scratch_len()
        .max(fft_inv.get_inplace_scratch_len());
    let mut buf = vec![Complex32::new(0.0, 0.0); WARP_FFT];
    let mut scratch = vec![Complex32::new(0.0, 0.0); scratch_len];
    let mut frame_energy = vec![0.0f32; num_frames];
    let mut paths = Vec::with_capacity(shaped_channels.len());
    let inv_fft = 1.0 / WARP_FFT as f32;
    let inv_half = 1.0 / WARP_KERNEL_HALF as f32;

    for ch in shaped_channels {
        let mut mags = vec![0.0f32; num_frames * WARP_BINS];
        for q in 0..num_frames {
            buf.fill(Complex32::new(0.0, 0.0));
            let base_i = (q as isize) * (WARP_HOP as isize) - (WARP_HOP as isize);
            let mut e = 0.0f32;
            for n in 0..WARP_WIN {
                let idx = base_i + n as isize;
                if idx >= 0 && (idx as usize) < ch.len() {
                    let v = ch[idx as usize] * hann[n] * INCOHERENT_HANN_COMP;
                    buf[n].re = v;
                    e += v * v;
                }
            }
            frame_energy[q] += e / (n_paths as f32);
            if e <= 1e-18 {
                continue;
            }

            // 1. Raw magnitude spectrum of frame `q`.
            fft_fwd.process_with_scratch(&mut buf, &mut scratch);
            buf[0] = Complex32::new(buf[0].norm(), 0.0);
            buf[WARP_BINS - 1] = Complex32::new(buf[WARP_BINS - 1].norm(), 0.0);
            for k in 1..(WARP_BINS - 1) {
                let m = buf[k].norm();
                buf[k] = Complex32::new(m, 0.0);
                buf[WARP_FFT - k] = Complex32::new(m, 0.0);
            }

            // 2. Fejér (Bartlett triangular) time-limiting to strictly `[-WARP_KERNEL_HALF, +WARP_KERNEL_HALF]`.
            //    By Fejér's theorem, convolving a non-negative spectrum with the Bartlett window's
            //    Fourier transform guarantees `M_smooth[q, k] >= 0` everywhere with zero Gibbs ringing
            //    and strict finite time support so Warp's 4096-pt OLA is 100% linear convolution.
            fft_inv.process_with_scratch(&mut buf, &mut scratch);
            buf[0] = Complex32::new(buf[0].re * inv_fft, 0.0);
            for n in 1..WARP_KERNEL_HALF {
                let w = 1.0 - (n as f32) * inv_half;
                let v = buf[n].re * inv_fft * w;
                buf[n] = Complex32::new(v, 0.0);
                buf[WARP_FFT - n] = Complex32::new(v, 0.0);
            }
            for c in &mut buf[WARP_KERNEL_HALF..=(WARP_FFT - WARP_KERNEL_HALF)] {
                *c = Complex32::new(0.0, 0.0);
            }
            fft_fwd.process_with_scratch(&mut buf, &mut scratch);

            // 3. Store non-negative real magnitudes rescaled to preserve exact Parseval frame energy `e`.
            let dst = &mut mags[q * WARP_BINS..(q + 1) * WARP_BINS];
            let mut e_smooth = 0.0f64;
            for k in 0..WARP_BINS {
                let v = buf[k].re.max(0.0);
                dst[k] = v;
                let weight = if k == 0 || k == WARP_BINS - 1 { 1.0 } else { 2.0 };
                e_smooth += weight * (v as f64) * (v as f64);
            }
            e_smooth /= WARP_FFT as f64;
            if e_smooth > 1e-18 {
                let scale = ((e as f64) / e_smooth).sqrt() as f32;
                for v in dst.iter_mut() {
                    *v *= scale;
                }
            }
        }
        paths.push(mags);
    }

    let ref_frames = num_frames.min(MAX_WARP_PARTS);
    let ref_energy: f32 = frame_energy[..ref_frames].iter().sum();

    UniformSpectralIr {
        num_frames,
        paths,
        frame_energy,
        ref_energy: ref_energy.max(1e-9),
    }
}

fn shape_channel(src: &[f32], sr: u32, shape: IrShape, max_samples: usize) -> Vec<f32> {
    if src.is_empty() {
        return Vec::new();
    }

    // Step 1: Size resampling (size > 1 stretches/lowers pitch; size < 1 compresses/raises pitch).
    let mut buf = if (shape.size - 1.0).abs() > 1e-4 {
        let ratio = shape.size as f64;
        // Truncate input before resampling if stretched output would greatly exceed max_samples.
        let max_src = ((max_samples as f64) / ratio).ceil() as usize + 32;
        let src_slice = &src[..src.len().min(max_src)];
        let mut resampled = resample_sinc(src_slice, 1.0, ratio);
        // Energy compensation for stretching/compressing: stretching by `r` multiplies
        // total sample energy by `r`, so scale by `1/sqrt(r)` to keep perceived loudness steady.
        let comp = 1.0 / (shape.size).sqrt();
        for s in &mut resampled {
            *s *= comp;
        }
        resampled
    } else {
        src.to_vec()
    };

    let was_capped = buf.len() > max_samples;
    if was_capped {
        buf.truncate(max_samples);
    }

    // Step 2: Decay (endpoint + smooth exponential decay envelope).
    let decay_samples = ((shape.decay_s as f64) * (sr as f64)).round().max(1.0) as usize;
    if decay_samples < buf.len() {
        buf.truncate(decay_samples);
        // Apply an exponential decay envelope that reaches -60 dB (0.001) at the
        // decay endpoint, with a final cosine fade over the last 5% (capped to 2048 samples)
        // to eliminate any truncation click.
        let len = buf.len();
        let ln_1000 = 6.907_755_f32; // ln(1000) -> -60 dB at end
        let inv_len = 1.0 / len.max(1) as f32;
        let fade_len = (len / 20).clamp(16.min(len), 2048.min(len));
        let fade_start = len - fade_len;
        for (i, sample) in buf.iter_mut().enumerate() {
            let t = i as f32 * inv_len;
            let mut env = (-ln_1000 * t).exp();
            if i >= fade_start && fade_len > 0 {
                let u = (i - fade_start) as f32 / fade_len as f32;
                env *= 0.5 * (1.0 + (std::f32::consts::PI * u).cos());
            }
            *sample *= env;
        }
    } else if was_capped {
        apply_tail_fade(&mut buf, 512);
    }

    // Step 3: Attack fade-in (raised-cosine ramp over `attack_ms`).
    let attack_samples = ((shape.attack_ms as f64) * 0.001 * (sr as f64)).round() as usize;
    if attack_samples > 0 && !buf.is_empty() {
        let n = attack_samples.min(buf.len());
        let denom = n as f32;
        for (i, sample) in buf.iter_mut().take(n).enumerate() {
            let u = i as f32 / denom;
            let env = 0.5 * (1.0 - (std::f32::consts::PI * u).cos());
            *sample *= env;
        }
    }

    buf
}

fn apply_tail_fade(buf: &mut [f32], max_fade: usize) {
    let fade = max_fade.min(buf.len());
    if fade == 0 {
        return;
    }
    let start = buf.len() - fade;
    for i in 0..fade {
        let u = (i + 1) as f32 / fade as f32;
        let env = 0.5 * (1.0 + (std::f32::consts::PI * u).cos());
        buf[start + i] *= env;
    }
}

fn trim_trailing_silence(channels: &mut [Vec<f32>], sr: u32) -> usize {
    const THRESH: f32 = 1e-6; // -120 dB
    let mut last_nz = 0usize;
    for ch in channels.iter() {
        if let Some(pos) = ch.iter().rposition(|&s| s.abs() > THRESH) {
            last_nz = last_nz.max(pos + 1);
        }
    }
    // Keep at least 1 sample if non-empty, and never exceed MAX_IR_SECONDS.
    let max_samples = ((MAX_IR_SECONDS as f64) * (sr as f64)).round() as usize;
    let active = last_nz.min(max_samples);
    for ch in channels.iter_mut() {
        ch.truncate(active);
    }
    active
}

fn partition_channel(samples: &[f32], plans: &ConvolverFftPlans) -> ChannelPartitions {
    let mut head = [0.0f32; HEAD_LEN];
    let head_copy = samples.len().min(HEAD_LEN);
    head[..head_copy].copy_from_slice(&samples[..head_copy]);

    let (t1, t1_parts) = build_tier_partitions(
        samples,
        T1_START,
        T1_HOP,
        T1_FFT,
        T1_BINS,
        Some(T1_MAX_PARTS),
        plans.t1_fwd.as_ref(),
    );
    let (t2, t2_parts) = build_tier_partitions(
        samples,
        T2_START,
        T2_HOP,
        T2_FFT,
        T2_BINS,
        Some(T2_MAX_PARTS),
        plans.t2_fwd.as_ref(),
    );
    let (t3, t3_parts) = build_tier_partitions(
        samples,
        T3_START,
        T3_HOP,
        T3_FFT,
        T3_BINS,
        None,
        plans.t3_fwd.as_ref(),
    );

    ChannelPartitions {
        head,
        t1,
        t1_parts,
        t2,
        t2_parts,
        t3,
        t3_parts,
    }
}

fn build_tier_partitions(
    samples: &[f32],
    start: usize,
    hop: usize,
    fft_len: usize,
    bins: usize,
    max_parts: Option<usize>,
    fft: &dyn Fft<f32>,
) -> (Vec<Complex32>, usize) {
    if samples.len() <= start {
        return (Vec::new(), 0);
    }
    let remaining = samples.len() - start;
    let mut n_parts = remaining.div_ceil(hop);
    if let Some(cap) = max_parts {
        n_parts = n_parts.min(cap);
    }
    let mut out = Vec::with_capacity(n_parts * bins);
    let mut buf = vec![Complex32::new(0.0, 0.0); fft_len];
    let mut scratch = vec![Complex32::new(0.0, 0.0); fft.get_inplace_scratch_len()];

    for p in 0..n_parts {
        let seg_start = start + p * hop;
        let seg_end = (seg_start + hop).min(samples.len());
        for c in &mut buf {
            *c = Complex32::new(0.0, 0.0);
        }
        for (i, &s) in samples[seg_start..seg_end].iter().enumerate() {
            buf[i] = Complex32::new(s, 0.0);
        }
        fft.process_with_scratch(&mut buf, &mut scratch);
        out.extend_from_slice(&buf[..bins]);
    }
    (out, n_parts)
}

/// Compute normalized signed `[min, max]` buckets across L/R for UI waveform rendering.
pub fn compute_preview_peaks(left: &[f32], right: &[f32], buckets: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; buckets * 2];
    let len = left.len().max(right.len());
    if len == 0 || buckets == 0 {
        return out;
    }
    let mut peak_abs = 0.0f32;
    for b in 0..buckets {
        let start = b * len / buckets;
        let end = ((b + 1) * len / buckets).max(start + 1).min(len);
        let mut lo = 0.0f32;
        let mut hi = 0.0f32;
        for i in start..end {
            let l = left.get(i).copied().unwrap_or(0.0);
            let r = right.get(i).copied().unwrap_or(0.0);
            let v = 0.5 * (l + r);
            lo = lo.min(v);
            hi = hi.max(v);
        }
        peak_abs = peak_abs.max(lo.abs()).max(hi.abs());
        out[b * 2] = lo;
        out[b * 2 + 1] = hi;
    }
    if peak_abs > 1e-9 {
        let inv = 1.0 / peak_abs;
        for v in &mut out {
            *v = (*v * inv).clamp(-1.0, 1.0);
        }
    }
    out
}

/// Build a compact peak-preserving mono PCM buffer (at most `max_len` samples)
/// suitable for registering into `eseqlisp::audio::sample::SampleBuffer` so the
/// GPU waveform widget renders the exact shaped IR envelope cleanly.
pub fn compute_preview_pcm(left: &[f32], right: &[f32], max_len: usize) -> Vec<f32> {
    let len = left.len().max(right.len());
    if len == 0 || max_len < 2 {
        return vec![0.0; 64];
    }
    let out_len = len.min(max_len).max(64);
    let mut out = vec![0.0f32; out_len];
    if len <= out_len {
        for i in 0..len {
            let l = left.get(i).copied().unwrap_or(0.0);
            let r = right.get(i).copied().unwrap_or(0.0);
            out[i] = 0.5 * (l + r);
        }
    } else {
        // Alternate min/max per pair so transients and envelopes stay crisp.
        let pairs = out_len / 2;
        for p in 0..pairs {
            let start = p * len / pairs;
            let end = ((p + 1) * len / pairs).max(start + 1).min(len);
            let mut lo = 0.0f32;
            let mut hi = 0.0f32;
            for i in start..end {
                let l = left.get(i).copied().unwrap_or(0.0);
                let r = right.get(i).copied().unwrap_or(0.0);
                let v = 0.5 * (l + r);
                lo = lo.min(v);
                hi = hi.max(v);
            }
            out[p * 2] = hi;
            out[p * 2 + 1] = lo;
        }
    }
    let peak = out.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
    if peak > 1e-9 {
        let inv = 1.0 / peak;
        for s in &mut out {
            *s = (*s * inv).clamp(-1.0, 1.0);
        }
    }
    out
}

// ── Windowed-sinc resampler ──

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

fn blackman(p: f64) -> f64 {
    if p.abs() >= 1.0 {
        0.0
    } else {
        let t = std::f64::consts::PI * p;
        0.42 + 0.5 * t.cos() + 0.08 * (2.0 * t).cos()
    }
}

/// Band-limited windowed-sinc resampler. `dst_rate / src_rate` is the length multiplier.
pub fn resample_sinc(input: &[f32], src_rate: f64, dst_rate: f64) -> Vec<f32> {
    if input.is_empty() || (src_rate - dst_rate).abs() < 1e-6 {
        return input.to_vec();
    }
    let ratio = dst_rate / src_rate;
    let out_len = ((input.len() as f64) * ratio).round().max(1.0) as usize;
    let cutoff = if ratio < 1.0 { ratio } else { 1.0 };
    let taps = 12.0_f64;
    let support = (taps / cutoff).ceil() as isize;
    let inv_support = 1.0 / support.max(1) as f64;

    let mut out = vec![0.0f32; out_len];
    for (o, slot) in out.iter_mut().enumerate() {
        let center = o as f64 / ratio;
        let i0 = center.floor() as isize;
        let k_start = (i0 - support).max(0);
        let k_end = (i0 + support).min(input.len() as isize - 1);
        let mut acc = 0.0f64;
        let mut wsum = 0.0f64;
        for k in k_start..=k_end {
            let dist = center - k as f64;
            let w = blackman(dist * inv_support) * sinc(dist * cutoff) * cutoff;
            acc += input[k as usize] as f64 * w;
            wsum += w;
        }
        *slot = if wsum.abs() > 1e-12 {
            (acc / wsum) as f32
        } else {
            acc as f32
        };
    }
    out
}

/// Create a synthetic fallback impulse response (short stereo exponentially decaying
/// diffuse burst) used only if the bundled default WAV is unavailable.
pub fn synthetic_fallback_ir(sample_rate: u32) -> RawIr {
    let sr = sample_rate.max(1);
    let len = (sr as f32 * 1.2) as usize;
    let mut left = vec![0.0f32; len];
    let mut right = vec![0.0f32; len];
    let mut rng = 0x1234_5678u32;
    let mut next_rand = || -> f32 {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        (rng as f32 / u32::MAX as f32) * 2.0 - 1.0
    };
    let mut lp_l = 0.0f32;
    let mut lp_r = 0.0f32;
    let c = 0.25f32;
    for i in 0..len {
        let t = i as f32 / len as f32;
        let env = (-6.9 * t).exp();
        lp_l += c * (next_rand() - lp_l);
        lp_r += c * (next_rand() - lp_r);
        left[i] = lp_l * env;
        right[i] = lp_r * env;
    }
    let norm = compute_ir_norm_gain(&[left.clone(), right.clone()], IrTopology::Stereo);
    for i in 0..len {
        left[i] *= norm;
        right[i] *= norm;
    }
    let preview_peaks = compute_preview_peaks(&left, &right, WAVEFORM_PREVIEW_BUCKETS);
    RawIr {
        sample_rate: sr,
        topology: IrTopology::Stereo,
        channels: vec![left, right],
        norm_gain: norm,
        preview_peaks,
    }
}
