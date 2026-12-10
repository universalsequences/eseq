use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use crate::vm::Value;

static SAMPLE_REGISTRY: OnceLock<Mutex<std::collections::HashMap<String, Arc<SampleBuffer>>>> =
    OnceLock::new();

#[derive(Clone, Debug)]
pub struct SampleBuffer {
    pub id: String,
    pub path: PathBuf,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: usize,
    pub duration_seconds: f64,
    pub peaks: Vec<WaveformMipLevel>,
}

#[derive(Clone, Debug)]
pub struct WaveformMipLevel {
    pub samples_per_bucket: usize,
    pub buckets: Vec<MinMaxPair>,
}

#[derive(Clone, Copy, Debug)]
pub struct MinMaxPair {
    pub min: f32,
    pub max: f32,
}

#[derive(Clone, Debug)]
pub struct DecodedWav {
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: usize,
    pub samples: Vec<f32>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WavCodec {
    Pcm,
    IeeeFloat,
}

#[derive(Clone, Copy, Debug)]
struct WavFormat {
    codec: WavCodec,
    channels: u16,
    sample_rate: u32,
    block_align: u16,
    bits_per_sample: u16,
}

impl SampleBuffer {
    pub fn load_wav(path: &Path) -> Result<Self, String> {
        let decoded = load_wav_file(path)?;
        for warning in &decoded.warnings {
            eprintln!("wav decode warning for {}: {warning}", path.display());
        }
        let samples = decoded_mono_samples(&decoded);
        let peaks = build_peak_pyramid(&samples);
        let duration_seconds = decoded.frames as f64 / decoded.sample_rate.max(1) as f64;
        Ok(Self {
            id: path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("sample")
                .to_string(),
            path: path.to_path_buf(),
            sample_rate: decoded.sample_rate,
            channels: decoded.channels,
            frames: decoded.frames,
            duration_seconds,
            peaks,
        })
    }

    /// A waveform for audio that has no file yet (a frozen resample). `path`
    /// is only the registry key; nothing is read from it.
    pub fn from_pcm(path: PathBuf, sample_rate: u32, channels: u16, samples: Vec<f32>) -> Self {
        let channels = channels.max(1);
        let frames = samples.len() / usize::from(channels);
        let decoded = DecodedWav { sample_rate, channels, frames, samples, warnings: Vec::new() };
        let peaks = build_peak_pyramid(&decoded_mono_samples(&decoded));
        Self {
            id: path.file_name().and_then(|name| name.to_str()).unwrap_or("sample").to_string(),
            path,
            sample_rate,
            channels,
            frames,
            duration_seconds: frames as f64 / sample_rate.max(1) as f64,
            peaks,
        }
    }

    pub fn to_value(&self) -> Value {
        map_value(vec![
            ("id", Value::String(self.id.clone())),
            ("registry-key", Value::String(self.cache_key())),
            ("path", Value::String(self.path.display().to_string())),
            ("sample-rate", Value::Number(self.sample_rate as f64)),
            ("channels", Value::Number(self.channels as f64)),
            ("frames", Value::Number(self.frames as f64)),
            ("duration", Value::Number(self.duration_seconds)),
        ])
    }

    pub fn cache_key(&self) -> String {
        self.path.display().to_string()
    }

    pub fn register(self) -> Arc<Self> {
        let sample = Arc::new(self);
        let registry = SAMPLE_REGISTRY.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
        if let Ok(mut registry) = registry.lock() {
            registry.insert(sample.cache_key(), sample.clone());
        }
        sample
    }

    pub fn levels(&self) -> &[WaveformMipLevel] {
        &self.peaks
    }

    /// Coarsest peak level that still provides at least ~2 buckets per
    /// physical pixel (`samples_per_bucket <= frames_per_px * 0.5`), giving
    /// the GPU fragment shader sub-pixel fidelity across every zoom level.
    pub fn best_peak_level(&self, visible_frames: f64, pixel_width: f32) -> Option<&WaveformMipLevel> {
        let first = self.peaks.first()?;
        let px = (pixel_width as f64).max(1.0);
        let frames_per_px = (visible_frames / px).max(1.0);
        let max_spb = (frames_per_px * 0.5).max(1.0);
        Some(
            self.peaks
                .iter()
                .take_while(|level| level.samples_per_bucket as f64 <= max_spb)
                .last()
                .unwrap_or(first),
        )
    }

    /// Register stereo-folded `stereo` (interleaved L/R) under `path`, plus
    /// its two channel waveforms when the source had two or more channels
    /// (a mono source folded to two equal channels draws as one).
    pub fn register_stereo(path: &Path, sample_rate: u32, source_channels: u16, stereo: Vec<f32>) {
        if source_channels >= 2 {
            Self::register_stereo_coarse(path, sample_rate, &stereo, 1, CHANNEL_FIRST_BUCKET);
        } else {
            Self::from_pcm(path.to_path_buf(), sample_rate, 2, stereo).register();
        }
    }

    /// Register the mixed waveform of interleaved `samples` under `path`,
    /// its finest level `first_bucket` frames per bucket (a power of two).
    /// For long sources whose overview matters more than sample-level zoom
    /// (a session clip's stem): a coarser pyramid is a fraction of the
    /// memory of [`Self::from_pcm`]'s one-frame finest level.
    pub fn register_coarse(path: &Path, sample_rate: u32, channels: u16, samples: &[f32], first_bucket: usize) {
        let channels_n = usize::from(channels.max(1));
        let frames = samples.len() / channels_n;
        let spb = first_bucket.max(1);
        let max_bucket = 65536usize.min(frames.max(1));
        let peaks = if spb > max_bucket {
            Vec::new()
        } else {
            let inv_ch = 1.0 / channels_n as f32;
            let mut base = Vec::with_capacity(frames.div_ceil(spb));
            let frame_stride = channels_n * spb;
            for chunk in samples[..frames * channels_n].chunks(frame_stride) {
                let mut min = f32::INFINITY;
                let mut max = f32::NEG_INFINITY;
                for frame in chunk.chunks_exact(channels_n) {
                    let sum: f32 = frame.iter().copied().sum();
                    let m = (sum * inv_ch).clamp(-1.0, 1.0);
                    min = min.min(m);
                    max = max.max(m);
                }
                base.push(MinMaxPair { min, max });
            }
            build_pyramid_from_base(base, spb, frames)
        };
        Self {
            id: path.file_name().and_then(|name| name.to_str()).unwrap_or("sample").to_string(),
            path: path.to_path_buf(),
            sample_rate,
            channels: channels.max(1),
            frames,
            duration_seconds: frames as f64 / sample_rate.max(1) as f64,
            peaks,
        }
        .register();
    }

    /// Register mixed + L/R channel waveforms for interleaved stereo `stereo`
    /// in a single sequential pass with zero temporary mono allocations and
    /// hierarchical bottom-up mip reduction.
    pub fn register_stereo_coarse(
        path: &Path,
        sample_rate: u32,
        stereo: &[f32],
        mixed_first_bucket: usize,
        channel_first_bucket: usize,
    ) {
        let frames = stereo.len() / 2;
        let mix_spb = mixed_first_bucket.max(1);
        let ch_spb = channel_first_bucket.max(1);
        let max_bucket = 65536usize.min(frames.max(1));

        let (mix_base, ch0_base, ch1_base) = scan_stereo_buckets(stereo, 0, frames, mix_spb, ch_spb);
        let mix_peaks = if mix_spb > max_bucket {
            Vec::new()
        } else {
            build_pyramid_from_base(mix_base, mix_spb, frames)
        };
        let ch0_peaks = if ch_spb > max_bucket {
            Vec::new()
        } else {
            build_pyramid_from_base(ch0_base, ch_spb, frames)
        };
        let ch1_peaks = if ch_spb > max_bucket {
            Vec::new()
        } else {
            build_pyramid_from_base(ch1_base, ch_spb, frames)
        };

        register_stereo_pyramids(path, sample_rate, frames, mix_peaks, ch0_peaks, ch1_peaks);
    }

    /// Incrementally update mixed + L/R channel pyramids from `prev_key` into
    /// `new_key`, recomputing only buckets overlapping `[dirty_start_frame,
    /// dirty_end_frame)` and propagating those buckets up each mip level.
    /// Returns `false` if `prev_key` is missing or incompatible (caller should
    /// fall back to [`Self::register_stereo_coarse`]).
    #[allow(clippy::too_many_arguments)]
    pub fn patch_stereo_coarse(
        prev_key: &str,
        new_key: &str,
        sample_rate: u32,
        stereo: &[f32],
        mixed_first_bucket: usize,
        channel_first_bucket: usize,
        dirty_start_frame: usize,
        dirty_end_frame: usize,
    ) -> bool {
        let frames = stereo.len() / 2;
        let mix_spb = mixed_first_bucket.max(1);
        let ch_spb = channel_first_bucket.max(1);
        if !mix_spb.is_power_of_two() || !ch_spb.is_power_of_two() {
            return false;
        }
        let ch0_prev_key = channel_key(prev_key, 0);
        let ch1_prev_key = channel_key(prev_key, 1);
        let (prev_mix, prev_ch0, prev_ch1) = {
            let registry = SAMPLE_REGISTRY.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
            let Ok(guard) = registry.lock() else {
                return false;
            };
            let Some(m) = guard.get(prev_key).cloned() else {
                return false;
            };
            let Some(c0) = guard.get(&ch0_prev_key).cloned() else {
                return false;
            };
            let Some(c1) = guard.get(&ch1_prev_key).cloned() else {
                return false;
            };
            (m, c0, c1)
        };
        if prev_mix.frames != frames
            || prev_ch0.frames != frames
            || prev_ch1.frames != frames
            || prev_mix.sample_rate != sample_rate
            || prev_ch0.sample_rate != sample_rate
            || prev_ch1.sample_rate != sample_rate
            || prev_mix.peaks.first().map(|l| l.samples_per_bucket) != Some(mix_spb)
            || prev_ch0.peaks.first().map(|l| l.samples_per_bucket) != Some(ch_spb)
            || prev_ch1.peaks.first().map(|l| l.samples_per_bucket) != Some(ch_spb)
        {
            return false;
        }

        let mut mix_peaks = prev_mix.peaks.clone();
        let mut ch0_peaks = prev_ch0.peaks.clone();
        let mut ch1_peaks = prev_ch1.peaks.clone();

        let d0 = dirty_start_frame.min(frames);
        let d1 = dirty_end_frame.min(frames);
        if d1 > d0 {
            let align = mix_spb.max(ch_spb);
            let aligned_lo = (d0 / align) * align;
            let aligned_hi = d1.div_ceil(align).saturating_mul(align).min(frames);
            let (mix_patch, ch0_patch, ch1_patch) =
                scan_stereo_buckets(stereo, aligned_lo, aligned_hi, mix_spb, ch_spb);
            patch_pyramid_range(&mut mix_peaks, aligned_lo / mix_spb, &mix_patch);
            patch_pyramid_range(&mut ch0_peaks, aligned_lo / ch_spb, &ch0_patch);
            patch_pyramid_range(&mut ch1_peaks, aligned_lo / ch_spb, &ch1_patch);
        }

        register_stereo_pyramids(
            Path::new(new_key),
            sample_rate,
            frames,
            mix_peaks,
            ch0_peaks,
            ch1_peaks,
        );
        true
    }

    /// Drop the sample registered under `key` and its channel waveforms.
    pub fn unregister(key: &str) {
        let registry = SAMPLE_REGISTRY.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
        if let Ok(mut registry) = registry.lock() {
            registry.remove(key);
            for channel in 0..2 {
                registry.remove(&channel_key(key, channel));
            }
        }
    }

    /// Register one waveform per channel of interleaved `samples` beside
    /// the sample registered under `path`, at [`channel_key`], so a view can
    /// draw a stereo file as two waveforms (Ableton's arrangement does).
    /// Channel peaks start at eight frames per bucket, an eighth of the
    /// mixed waveform's memory: only the deepest arrangement zoom (a few
    /// frames per pixel) shows the difference, as slightly blocky peaks.
    pub fn register_channels(path: &Path, sample_rate: u32, channels: u16, samples: &[f32]) {
        Self::register_channels_from(path, sample_rate, channels, samples, CHANNEL_FIRST_BUCKET);
    }

    /// [`Self::register_channels`] with the finest level `first_bucket`
    /// frames per bucket (a power of two; 1 draws single samples).
    pub fn register_channels_from(path: &Path, sample_rate: u32, channels: u16, samples: &[f32], first_bucket: usize) {
        let channels = usize::from(channels.max(1));
        let frames = samples.len() / channels;
        let spb = first_bucket.max(1);
        let max_bucket = 65536usize.min(frames.max(1));
        let duration_seconds = frames as f64 / sample_rate.max(1) as f64;
        let path_str = path.display().to_string();
        let mut built = Vec::with_capacity(channels);
        if channels == 2 {
            let mut b0 = Vec::with_capacity(frames.div_ceil(spb));
            let mut b1 = Vec::with_capacity(frames.div_ceil(spb));
            if spb <= max_bucket {
                for chunk in samples[..frames * 2].chunks(spb * 2) {
                    let (mut lmin, mut lmax) = (f32::INFINITY, f32::NEG_INFINITY);
                    let (mut rmin, mut rmax) = (f32::INFINITY, f32::NEG_INFINITY);
                    for pair in chunk.chunks_exact(2) {
                        let l = pair[0];
                        let r = pair[1];
                        lmin = lmin.min(l);
                        lmax = lmax.max(l);
                        rmin = rmin.min(r);
                        rmax = rmax.max(r);
                    }
                    b0.push(MinMaxPair { min: lmin, max: lmax });
                    b1.push(MinMaxPair { min: rmin, max: rmax });
                }
            }
            for (channel, base) in [b0, b1].into_iter().enumerate() {
                let key = channel_key(&path_str, channel);
                let peaks = if spb > max_bucket {
                    Vec::new()
                } else {
                    build_pyramid_from_base(base, spb, frames)
                };
                built.push((
                    key.clone(),
                    Arc::new(Self {
                        id: key.clone(),
                        path: PathBuf::from(&key),
                        sample_rate,
                        channels: 1,
                        frames,
                        duration_seconds,
                        peaks,
                    }),
                ));
            }
        } else {
            for channel in 0..channels {
                let peaks = if spb > max_bucket {
                    Vec::new()
                } else {
                    let mut base = Vec::with_capacity(frames.div_ceil(spb));
                    for chunk in samples[..frames * channels].chunks(spb * channels) {
                        let (mut min, mut max) = (f32::INFINITY, f32::NEG_INFINITY);
                        for frame in chunk.chunks_exact(channels) {
                            let v = frame[channel];
                            min = min.min(v);
                            max = max.max(v);
                        }
                        base.push(MinMaxPair { min, max });
                    }
                    build_pyramid_from_base(base, spb, frames)
                };
                let key = channel_key(&path_str, channel);
                built.push((
                    key.clone(),
                    Arc::new(Self {
                        id: key.clone(),
                        path: PathBuf::from(&key),
                        sample_rate,
                        channels: 1,
                        frames,
                        duration_seconds,
                        peaks,
                    }),
                ));
            }
        }
        let registry = SAMPLE_REGISTRY.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
        if let Ok(mut registry) = registry.lock() {
            for (key, sample) in built {
                registry.insert(key, sample);
            }
        }
    }
}

/// Registry key of drag preview `id`: a sample's waveform registered while
/// it is dragged over a timeline, before it is dropped (the host decodes it;
/// the timeline's `:drop-ghost-sample` names the id).
pub fn drag_preview_key(id: u64) -> String {
    format!("drag-preview#{id}")
}

/// Frames per bucket of a channel waveform's finest level.
pub const CHANNEL_FIRST_BUCKET: usize = 8;

/// Registry key of channel `channel` (0 = left) of the sample registered
/// under `key`, when [`SampleBuffer::register_channels`] registered it.
pub fn channel_key(key: &str, channel: usize) -> String {
    format!("{key}#ch{channel}")
}

/// The left and right waveforms registered beside `key` by
/// [`SampleBuffer::register_channels`], when both exist.
pub fn get_registered_channels(key: &str) -> Option<[Arc<SampleBuffer>; 2]> {
    let channel = |index| get_registered_sample(&channel_key(key, index)).filter(|c| !c.peaks.is_empty());
    channel(0).zip(channel(1)).map(|(left, right)| [left, right])
}

impl WaveformMipLevel {
    pub fn flattened_pairs(&self) -> Vec<f32> {
        let mut data = Vec::with_capacity(self.buckets.len() * 2);
        for bucket in &self.buckets {
            data.push(bucket.min);
            data.push(bucket.max);
        }
        data
    }
}

/// Decode the audio file at `path`: a WAV, or a FLAC (the sample store keeps
/// stems and long samples as FLAC, spores-spec §3.6). The format is read from
/// the bytes, not the extension.
pub fn load_wav_file(path: &Path) -> Result<DecodedWav, String> {
    let bytes =
        fs::read(path).map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    decode_wav_bytes(&bytes).map_err(|err| format!("failed to decode {}: {err}", path.display()))
}

/// The magic number every FLAC stream starts with.
const FLAC_MAGIC: &[u8; 4] = b"fLaC";

fn is_flac_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && &bytes[..4] == FLAC_MAGIC
}

/// Decode a FLAC stream to interleaved f32 in [-1, 1).
pub fn decode_flac_bytes(bytes: &[u8]) -> Result<DecodedWav, String> {
    let mut reader = claxon::FlacReader::new(std::io::Cursor::new(bytes))
        .map_err(|err| format!("invalid FLAC: {err}"))?;
    let info = reader.streaminfo();
    let channels = info.channels.max(1) as usize;
    let scale = 1.0 / (1u64 << info.bits_per_sample.clamp(1, 32).saturating_sub(1)) as f32;
    let mut samples = Vec::with_capacity(info.samples.unwrap_or(0) as usize * channels);
    let mut blocks = reader.blocks();
    let mut buffer = Vec::new();
    while let Some(block) =
        blocks.read_next_or_eof(buffer).map_err(|err| format!("invalid FLAC frame: {err}"))?
    {
        for frame in 0..block.duration() {
            for channel in 0..block.channels() {
                samples.push(block.sample(channel, frame) as f32 * scale);
            }
        }
        buffer = block.into_buffer();
    }
    let frames = samples.len() / channels;
    if frames == 0 {
        return Err("flac file contains no audio frames".to_string());
    }
    Ok(DecodedWav {
        sample_rate: info.sample_rate,
        channels: channels as u16,
        frames,
        samples,
        warnings: Vec::new(),
    })
}

pub fn decode_wav_bytes(bytes: &[u8]) -> Result<DecodedWav, String> {
    if is_flac_bytes(bytes) {
        return decode_flac_bytes(bytes);
    }
    let (format, data, mut warnings) = parse_wav_bytes(bytes)?;
    let frame_stride = format.block_align as usize;
    let full_data_len = data.len() / frame_stride * frame_stride;
    let trailing = data.len() - full_data_len;
    if trailing > 0 {
        warnings.push(format!(
            "ignored {trailing} trailing byte(s) that do not make a complete WAV frame"
        ));
    }
    let data = &data[..full_data_len];
    let frames = data.len() / frame_stride;
    if frames == 0 {
        return Err("wav file contains no complete audio frames".to_string());
    }
    let samples = decode_interleaved_samples(data, format)?;
    Ok(DecodedWav {
        sample_rate: format.sample_rate,
        channels: format.channels,
        frames,
        samples,
        warnings,
    })
}

/// A WAV file's shape, read from its headers alone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WavInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: usize,
}

impl WavInfo {
    pub fn seconds(&self) -> f64 {
        self.frames as f64 / self.sample_rate.max(1) as f64
    }
}

/// [`WavInfo`] for the file at `path`, reading only its chunk headers and
/// format (never the audio), under the same rules [`decode_wav_bytes`]
/// decodes by: a data chunk running past the end counts what is there.
pub fn wav_info(path: &Path) -> Result<WavInfo, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(path).map_err(|err| format!("failed to open {}: {err}", path.display()))?;
    let file_len = file.metadata().map_err(|err| err.to_string())?.len();
    let mut header = [0u8; 12];
    file.read_exact(&mut header).map_err(|_| "not a RIFF/WAVE file".to_string())?;
    if is_flac_bytes(&header) {
        let reader = claxon::FlacReader::open(path)
            .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
        let info = reader.streaminfo();
        return Ok(WavInfo {
            sample_rate: info.sample_rate,
            channels: info.channels as u16,
            frames: info.samples.unwrap_or(0) as usize,
        });
    }
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".to_string());
    }
    let (mut format, mut data_len) = (None, None);
    let mut offset = 12u64;
    let mut chunk = [0u8; 8];
    while offset + 8 <= file_len && (format.is_none() || data_len.is_none()) {
        file.seek(SeekFrom::Start(offset)).map_err(|err| err.to_string())?;
        file.read_exact(&mut chunk).map_err(|err| err.to_string())?;
        let size = read_u32_le(&chunk[4..8]) as u64;
        match &chunk[0..4] {
            b"fmt " => {
                if size < 16 {
                    return Err("wav fmt chunk is too small".to_string());
                }
                let mut fmt = vec![0u8; size.min(64) as usize];
                file.read_exact(&mut fmt).map_err(|err| err.to_string())?;
                format = Some(parse_wav_format(&fmt)?);
            }
            b"data" => data_len = Some(size.min(file_len - offset - 8)),
            _ => {}
        }
        offset += 8 + size + (size % 2);
    }
    let format = format.ok_or_else(|| "wav file is missing fmt chunk".to_string())?;
    let data_len = data_len.ok_or_else(|| "wav file is missing data chunk".to_string())?;
    if format.channels == 0 || format.block_align == 0 {
        return Err("wav format has invalid channel layout".to_string());
    }
    Ok(WavInfo {
        sample_rate: format.sample_rate,
        channels: format.channels,
        frames: data_len as usize / format.block_align as usize,
    })
}

/// Decode the WAV at `path` piece by piece (the same decoder as
/// [`decode_wav_bytes`]), handing `progress` the interleaved samples
/// decoded so far, with the file's [`WavInfo`], each time they have grown by
/// half (and once at the end), so a long file is shown a handful of times.
/// `keep_going` is asked between pieces of about 64k frames; `Ok(true)`
/// when the whole file was decoded, `Ok(false)` when it was cancelled.
pub fn decode_wav_progressively(
    path: &Path,
    keep_going: impl Fn() -> bool,
    mut progress: impl FnMut(&[f32], WavInfo),
) -> Result<bool, String> {
    const PIECE_FRAMES: usize = 1 << 16;
    let bytes = fs::read(path).map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    if is_flac_bytes(&bytes) {
        // FLAC decodes in one piece: no partial looks, same final call.
        if !keep_going() {
            return Ok(false);
        }
        let decoded = decode_flac_bytes(&bytes)?;
        let info =
            WavInfo { sample_rate: decoded.sample_rate, channels: decoded.channels, frames: decoded.frames };
        progress(&decoded.samples, info);
        return Ok(true);
    }
    let (format, data, _warnings) = parse_wav_bytes(&bytes)?;
    let stride = format.block_align as usize;
    let frames = data.len() / stride;
    let info = WavInfo { sample_rate: format.sample_rate, channels: format.channels, frames };
    let channels = usize::from(format.channels);
    let mut samples = Vec::with_capacity(frames * channels);
    // The first look comes after a quarter second of audio.
    let mut next_show = format.sample_rate as usize / 4;
    for piece in data[..frames * stride].chunks(PIECE_FRAMES * stride) {
        if !keep_going() {
            return Ok(false);
        }
        samples.extend(decode_interleaved_samples(piece, format)?);
        let decoded = samples.len() / channels;
        if decoded >= next_show && decoded < frames {
            progress(&samples, info);
            next_show = decoded + decoded.max(format.sample_rate as usize) / 2;
        }
    }
    progress(&samples, info);
    Ok(true)
}

fn parse_wav_bytes(bytes: &[u8]) -> Result<(WavFormat, &[u8], Vec<String>), String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".to_string());
    }

    let mut warnings = Vec::new();
    let declared_len = read_u32_le(&bytes[4..8]) as usize + 8;
    if declared_len != bytes.len() {
        warnings.push(format!(
            "RIFF declared length {declared_len} byte(s), actual file length {} byte(s)",
            bytes.len()
        ));
    }

    let mut format = None;
    let mut data = None;
    let mut offset = 12;
    while offset + 8 <= bytes.len() {
        let chunk_id = &bytes[offset..offset + 4];
        let chunk_size = read_u32_le(&bytes[offset + 4..offset + 8]) as usize;
        let data_start = offset + 8;
        let Some(mut data_end) = data_start.checked_add(chunk_size) else {
            return Err("wav chunk size overflows file offset".to_string());
        };
        if data_end > bytes.len() {
            if chunk_id == b"data" {
                warnings.push(format!(
                    "data chunk declares {chunk_size} byte(s) but only {} byte(s) remain",
                    bytes.len().saturating_sub(data_start)
                ));
                data_end = bytes.len();
            } else {
                warnings.push(format!(
                    "chunk {} declares {chunk_size} byte(s) past end of file; remaining chunks ignored",
                    chunk_name(chunk_id)
                ));
                break;
            }
        }
        match chunk_id {
            b"fmt " => {
                if chunk_size < 16 {
                    return Err("wav fmt chunk is too small".to_string());
                }
                format = Some(parse_wav_format(&bytes[data_start..data_end])?);
            }
            b"data" => {
                data = Some(&bytes[data_start..data_end]);
            }
            _ => {}
        }
        offset = data_end + (chunk_size % 2);
    }

    let format = format.ok_or_else(|| "wav file is missing fmt chunk".to_string())?;
    let data = data.ok_or_else(|| "wav file is missing data chunk".to_string())?;
    if format.channels == 0 || format.block_align == 0 {
        return Err("wav format has invalid channel layout".to_string());
    }
    let bytes_per_sample = (format.bits_per_sample as usize).div_ceil(8);
    if bytes_per_sample == 0
        || format.channels as usize * bytes_per_sample > format.block_align as usize
    {
        return Err("wav format uses an invalid block alignment".to_string());
    }
    Ok((format, data, warnings))
}

fn parse_wav_format(bytes: &[u8]) -> Result<WavFormat, String> {
    let format_code = read_u16_le(&bytes[0..2]);
    let channels = read_u16_le(&bytes[2..4]);
    let sample_rate = read_u32_le(&bytes[4..8]);
    let block_align = read_u16_le(&bytes[12..14]);
    let bits_per_sample = read_u16_le(&bytes[14..16]);
    let codec = match format_code {
        1 => WavCodec::Pcm,
        3 => WavCodec::IeeeFloat,
        0xFFFE => {
            if bytes.len() < 40 {
                return Err("WAVE_FORMAT_EXTENSIBLE fmt chunk is too small".to_string());
            }
            let guid = &bytes[24..40];
            if guid == PCM_SUBFORMAT_GUID {
                WavCodec::Pcm
            } else if guid == IEEE_FLOAT_SUBFORMAT_GUID {
                WavCodec::IeeeFloat
            } else {
                return Err(format!(
                    "unsupported WAVE_FORMAT_EXTENSIBLE subformat {}",
                    format_guid(guid)
                ));
            }
        }
        other => {
            return Err(format!(
                "unsupported wav format {other}; expected PCM, IEEE float, or WAVE_FORMAT_EXTENSIBLE PCM/float"
            ));
        }
    };

    Ok(WavFormat {
        codec,
        channels,
        sample_rate,
        block_align,
        bits_per_sample,
    })
}

fn decode_interleaved_samples(data: &[u8], format: WavFormat) -> Result<Vec<f32>, String> {
    let frame_stride = format.block_align as usize;
    let channel_count = format.channels as usize;
    let bytes_per_sample = (format.bits_per_sample as usize).div_ceil(8);
    if bytes_per_sample == 0 || channel_count * bytes_per_sample > frame_stride {
        return Err("wav format uses an invalid block alignment".to_string());
    }

    let mut samples = Vec::with_capacity(data.len() / frame_stride * channel_count);
    for frame in data.chunks_exact(frame_stride) {
        for channel in 0..channel_count {
            let sample_offset = channel * bytes_per_sample;
            let raw = &frame[sample_offset..sample_offset + bytes_per_sample];
            samples.push(decode_sample(raw, format.codec, format.bits_per_sample)?);
        }
    }
    Ok(samples)
}

fn decode_sample(bytes: &[u8], codec: WavCodec, bits_per_sample: u16) -> Result<f32, String> {
    match (codec, bits_per_sample) {
        (WavCodec::Pcm, 8) => Ok((bytes[0] as f32 - 128.0) / 128.0),
        (WavCodec::Pcm, 16) => Ok((read_i16_le(bytes) as f32 / 32_768.0).clamp(-1.0, 1.0)),
        (WavCodec::Pcm, 24) => Ok((read_i24_le(bytes) as f32 / 8_388_608.0).clamp(-1.0, 1.0)),
        (WavCodec::Pcm, 32) => Ok((read_i32_le(bytes) as f32 / 2_147_483_648.0).clamp(-1.0, 1.0)),
        (WavCodec::IeeeFloat, 32) => {
            Ok(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]).clamp(-1.0, 1.0))
        }
        (WavCodec::IeeeFloat, 64) => Ok(f64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])
        .clamp(-1.0, 1.0) as f32),
        _ => Err(format!(
            "unsupported wav sample format: codec={codec:?}, bits_per_sample={bits_per_sample}"
        )),
    }
}

fn decoded_mono_samples(decoded: &DecodedWav) -> Vec<f32> {
    let channels = decoded.channels as usize;
    decoded
        .samples
        .chunks_exact(channels)
        .map(|frame| (frame.iter().copied().sum::<f32>() / channels as f32).clamp(-1.0, 1.0))
        .collect()
}

fn register_stereo_pyramids(
    path: &Path,
    sample_rate: u32,
    frames: usize,
    mix_peaks: Vec<WaveformMipLevel>,
    ch0_peaks: Vec<WaveformMipLevel>,
    ch1_peaks: Vec<WaveformMipLevel>,
) {
    let duration_seconds = frames as f64 / sample_rate.max(1) as f64;
    let key = path.display().to_string();
    let ch0_key = channel_key(&key, 0);
    let ch1_key = channel_key(&key, 1);
    let mixed = Arc::new(SampleBuffer {
        id: path.file_name().and_then(|name| name.to_str()).unwrap_or("sample").to_string(),
        path: path.to_path_buf(),
        sample_rate,
        channels: 2,
        frames,
        duration_seconds,
        peaks: mix_peaks,
    });
    let ch0 = Arc::new(SampleBuffer {
        id: ch0_key.clone(),
        path: PathBuf::from(&ch0_key),
        sample_rate,
        channels: 1,
        frames,
        duration_seconds,
        peaks: ch0_peaks,
    });
    let ch1 = Arc::new(SampleBuffer {
        id: ch1_key.clone(),
        path: PathBuf::from(&ch1_key),
        sample_rate,
        channels: 1,
        frames,
        duration_seconds,
        peaks: ch1_peaks,
    });
    let registry = SAMPLE_REGISTRY.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    if let Ok(mut registry) = registry.lock() {
        registry.insert(key, mixed);
        registry.insert(ch0_key, ch0);
        registry.insert(ch1_key, ch1);
    }
}

/// Single-pass stereo min/max scan over `stereo[frame_lo * 2 .. frame_hi * 2]`
/// producing finest-level buckets for `(mixed, ch0, ch1)` with zero temporary
/// mono allocations. `frame_lo` must be aligned to `max(mix_spb, ch_spb)`.
fn scan_stereo_buckets(
    stereo: &[f32],
    frame_lo: usize,
    frame_hi: usize,
    mix_spb: usize,
    ch_spb: usize,
) -> (Vec<MinMaxPair>, Vec<MinMaxPair>, Vec<MinMaxPair>) {
    let total = stereo.len() / 2;
    let lo = frame_lo.min(total);
    let hi = frame_hi.min(total);
    if hi <= lo {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let span = hi - lo;
    let mix_spb = mix_spb.max(1);
    let ch_spb = ch_spb.max(1);
    let mut mix_out = Vec::with_capacity(span.div_ceil(mix_spb));
    let mut ch0_out = Vec::with_capacity(span.div_ceil(ch_spb));
    let mut ch1_out = Vec::with_capacity(span.div_ceil(ch_spb));
    let slice = &stereo[lo * 2..hi * 2];

    if mix_spb == ch_spb {
        for chunk in slice.chunks(mix_spb * 2) {
            let (mut mmin, mut mmax) = (f32::INFINITY, f32::NEG_INFINITY);
            let (mut lmin, mut lmax) = (f32::INFINITY, f32::NEG_INFINITY);
            let (mut rmin, mut rmax) = (f32::INFINITY, f32::NEG_INFINITY);
            for pair in chunk.chunks_exact(2) {
                let l = pair[0];
                let r = pair[1];
                let m = (0.5 * (l + r)).clamp(-1.0, 1.0);
                mmin = mmin.min(m);
                mmax = mmax.max(m);
                lmin = lmin.min(l);
                lmax = lmax.max(l);
                rmin = rmin.min(r);
                rmax = rmax.max(r);
            }
            mix_out.push(MinMaxPair { min: mmin, max: mmax });
            ch0_out.push(MinMaxPair { min: lmin, max: lmax });
            ch1_out.push(MinMaxPair { min: rmin, max: rmax });
        }
        return (mix_out, ch0_out, ch1_out);
    }

    let step = mix_spb.min(ch_spb);
    let mut mix_acc = MinMaxPair { min: f32::INFINITY, max: f32::NEG_INFINITY };
    let mut ch0_acc = MinMaxPair { min: f32::INFINITY, max: f32::NEG_INFINITY };
    let mut ch1_acc = MinMaxPair { min: f32::INFINITY, max: f32::NEG_INFINITY };
    let mut mix_count = 0usize;
    let mut ch_count = 0usize;

    for chunk in slice.chunks(step * 2) {
        let frames_in_chunk = chunk.len() / 2;
        let (mut mmin, mut mmax) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut lmin, mut lmax) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut rmin, mut rmax) = (f32::INFINITY, f32::NEG_INFINITY);
        for pair in chunk.chunks_exact(2) {
            let l = pair[0];
            let r = pair[1];
            let m = (0.5 * (l + r)).clamp(-1.0, 1.0);
            mmin = mmin.min(m);
            mmax = mmax.max(m);
            lmin = lmin.min(l);
            lmax = lmax.max(l);
            rmin = rmin.min(r);
            rmax = rmax.max(r);
        }
        mix_acc.min = mix_acc.min.min(mmin);
        mix_acc.max = mix_acc.max.max(mmax);
        mix_count += frames_in_chunk;
        if mix_count >= mix_spb {
            mix_out.push(mix_acc);
            mix_acc = MinMaxPair { min: f32::INFINITY, max: f32::NEG_INFINITY };
            mix_count = 0;
        }
        ch0_acc.min = ch0_acc.min.min(lmin);
        ch0_acc.max = ch0_acc.max.max(lmax);
        ch1_acc.min = ch1_acc.min.min(rmin);
        ch1_acc.max = ch1_acc.max.max(rmax);
        ch_count += frames_in_chunk;
        if ch_count >= ch_spb {
            ch0_out.push(ch0_acc);
            ch1_out.push(ch1_acc);
            ch0_acc = MinMaxPair { min: f32::INFINITY, max: f32::NEG_INFINITY };
            ch1_acc = MinMaxPair { min: f32::INFINITY, max: f32::NEG_INFINITY };
            ch_count = 0;
        }
    }
    if mix_count > 0 {
        mix_out.push(mix_acc);
    }
    if ch_count > 0 {
        ch0_out.push(ch0_acc);
        ch1_out.push(ch1_acc);
    }
    (mix_out, ch0_out, ch1_out)
}

/// Build all coarser mip levels bottom-up from the finest level `base`,
/// reducing each level from `prev.chunks(2)` instead of rescanning raw audio.
fn build_pyramid_from_base(
    base: Vec<MinMaxPair>,
    first: usize,
    total_frames: usize,
) -> Vec<WaveformMipLevel> {
    let first = first.max(1);
    let max_bucket = 65536usize.min(total_frames.max(1));
    if first > max_bucket {
        return Vec::new();
    }
    let mut levels = Vec::with_capacity(17);
    levels.push(WaveformMipLevel {
        samples_per_bucket: first,
        buckets: base,
    });
    let mut samples_per_bucket = first.saturating_mul(2);
    while samples_per_bucket != 0 && samples_per_bucket <= max_bucket {
        let prev = &levels[levels.len() - 1].buckets;
        let mut buckets = Vec::with_capacity(prev.len().div_ceil(2));
        for pair in prev.chunks(2) {
            if pair.len() == 2 {
                buckets.push(MinMaxPair {
                    min: pair[0].min.min(pair[1].min),
                    max: pair[0].max.max(pair[1].max),
                });
            } else {
                buckets.push(pair[0]);
            }
        }
        levels.push(WaveformMipLevel {
            samples_per_bucket,
            buckets,
        });
        samples_per_bucket = samples_per_bucket.saturating_mul(2);
    }
    levels
}

/// Overwrite `levels[0].buckets[base_lo .. base_lo + patch.len()]` and
/// propagate only the affected bucket range up every coarser mip level.
fn patch_pyramid_range(
    levels: &mut [WaveformMipLevel],
    base_lo: usize,
    patch: &[MinMaxPair],
) {
    if levels.is_empty() || patch.is_empty() {
        return;
    }
    let base_len = levels[0].buckets.len();
    let end = (base_lo + patch.len()).min(base_len);
    if end <= base_lo {
        return;
    }
    levels[0].buckets[base_lo..end].copy_from_slice(&patch[..end - base_lo]);
    let mut lo = base_lo;
    let mut hi = end;
    for lvl in 1..levels.len() {
        let (prev_slice, cur_slice) = levels.split_at_mut(lvl);
        let prev = &prev_slice[lvl - 1].buckets;
        let cur = &mut cur_slice[0].buckets;
        let p_lo = lo / 2;
        let p_hi = hi.div_ceil(2).min(cur.len());
        for p in p_lo..p_hi {
            let c0 = prev[p * 2];
            cur[p] = if p * 2 + 1 < prev.len() {
                let c1 = prev[p * 2 + 1];
                MinMaxPair {
                    min: c0.min.min(c1.min),
                    max: c0.max.max(c1.max),
                }
            } else {
                c0
            };
        }
        lo = p_lo;
        hi = p_hi;
    }
}

fn build_peak_pyramid(samples: &[f32]) -> Vec<WaveformMipLevel> {
    build_peak_pyramid_from(samples, 1)
}

/// [`build_peak_pyramid`] whose finest level holds `first` frames per
/// bucket (a power of two).
fn build_peak_pyramid_from(samples: &[f32], first: usize) -> Vec<WaveformMipLevel> {
    let spb = first.max(1);
    let max_bucket = 65536usize.min(samples.len().max(1));
    if spb > max_bucket {
        return Vec::new();
    }
    let mut base = Vec::with_capacity(samples.len().div_ceil(spb));
    for chunk in samples.chunks(spb) {
        let mut min = f32::INFINITY;
        let mut max = f32::NEG_INFINITY;
        for &sample in chunk {
            min = min.min(sample);
            max = max.max(sample);
        }
        base.push(MinMaxPair { min, max });
    }
    build_pyramid_from_base(base, spb, samples.len())
}

/// Whether a peak buffer of `kept_buckets` buckets, built for the level of
/// `samples_per_bucket` of the sample registered as `key`, is out of date: a
/// sample re-registered under its key with more audio (a take's waveform
/// while it records) has outgrown it. `drawn_buckets` is the level's length
/// the primitive being drawn was built against (0: unknown); it is only a
/// hint, since the primitive may be the one that is behind, so the registry
/// decides, and is only asked when the two disagree.
pub fn waveform_buffer_is_stale(key: &str, samples_per_bucket: u32, kept_buckets: u32, drawn_buckets: u32) -> bool {
    drawn_buckets != 0
        && kept_buckets != drawn_buckets
        && get_registered_sample(key)
            .and_then(|sample| {
                sample
                    .levels()
                    .iter()
                    .find(|level| level.samples_per_bucket as u32 == samples_per_bucket)
                    .map(|level| level.buckets.len() as u32)
            })
            .is_some_and(|registered| registered != kept_buckets)
}

pub fn get_registered_sample(key: &str) -> Option<Arc<SampleBuffer>> {
    let registry = SAMPLE_REGISTRY.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    registry.lock().ok()?.get(key).cloned()
}

pub fn register_sample(sample: SampleBuffer) -> Arc<SampleBuffer> {
    sample.register()
}

pub fn unregister_sample(key: &str) {
    if let Some(registry) = SAMPLE_REGISTRY.get() {
        if let Ok(mut registry) = registry.lock() {
            registry.remove(key);
        }
    }
}

fn read_u16_le(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}

fn read_u32_le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn read_i16_le(bytes: &[u8]) -> i16 {
    i16::from_le_bytes([bytes[0], bytes[1]])
}

fn read_i24_le(bytes: &[u8]) -> i32 {
    let extended = if bytes[2] & 0x80 != 0 { 0xFF } else { 0x00 };
    i32::from_le_bytes([bytes[0], bytes[1], bytes[2], extended])
}

fn read_i32_le(bytes: &[u8]) -> i32 {
    i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

const PCM_SUBFORMAT_GUID: &[u8] = &[
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];
const IEEE_FLOAT_SUBFORMAT_GUID: &[u8] = &[
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
];

fn chunk_name(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| {
            if byte.is_ascii_graphic() || *byte == b' ' {
                *byte as char
            } else {
                '.'
            }
        })
        .collect()
}

fn format_guid(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join("")
}

fn map_value(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_string(), Rc::new(RefCell::new(value))))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn append_chunk(bytes: &mut Vec<u8>, id: [u8; 4], data: &[u8]) {
        bytes.extend_from_slice(&id);
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(data);
        if data.len() % 2 == 1 {
            bytes.push(0);
        }
    }

    fn wav_with_chunks(chunks: Vec<([u8; 4], Vec<u8>)>, riff_size: Option<u32>) -> Vec<u8> {
        let riff_payload_len = chunks
            .iter()
            .map(|(_, data)| 8 + data.len() + (data.len() % 2))
            .sum::<usize>()
            + 4;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&riff_size.unwrap_or(riff_payload_len as u32).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        for (id, data) in chunks {
            append_chunk(&mut bytes, id, &data);
        }
        bytes
    }

    fn pcm_fmt(format_code: u16, channels: u16, sample_rate: u32, bits_per_sample: u16) -> Vec<u8> {
        let block_align = channels * bits_per_sample.div_ceil(8);
        let byte_rate = sample_rate * block_align as u32;
        let mut fmt = Vec::new();
        fmt.extend_from_slice(&format_code.to_le_bytes());
        fmt.extend_from_slice(&channels.to_le_bytes());
        fmt.extend_from_slice(&sample_rate.to_le_bytes());
        fmt.extend_from_slice(&byte_rate.to_le_bytes());
        fmt.extend_from_slice(&block_align.to_le_bytes());
        fmt.extend_from_slice(&bits_per_sample.to_le_bytes());
        fmt
    }

    fn extensible_fmt(
        channels: u16,
        sample_rate: u32,
        bits_per_sample: u16,
        guid: &[u8],
    ) -> Vec<u8> {
        let mut fmt = pcm_fmt(0xFFFE, channels, sample_rate, bits_per_sample);
        fmt.extend_from_slice(&22_u16.to_le_bytes());
        fmt.extend_from_slice(&bits_per_sample.to_le_bytes());
        fmt.extend_from_slice(&0_u32.to_le_bytes());
        fmt.extend_from_slice(guid);
        fmt
    }

    fn pcm16_wav(samples: &[i16]) -> Vec<u8> {
        let mut data = Vec::new();
        for sample in samples {
            data.extend_from_slice(&sample.to_le_bytes());
        }
        wav_with_chunks(
            vec![
                (b"fmt ".to_owned(), pcm_fmt(1, 1, 44_100, 16)),
                (*b"data", data),
            ],
            None,
        )
    }

    #[test]
    fn pcm16_wav_loads_basic_metadata_and_peaks() {
        let samples = [0_i16, i16::MAX / 2, -i16::MAX / 2, i16::MAX / 4];
        let bytes = pcm16_wav(&samples);

        let path = std::env::temp_dir().join(format!(
            "eseqlisp-waveform-test-{}.wav",
            std::process::id()
        ));
        fs::write(&path, &bytes).expect("write wav");
        let sample = SampleBuffer::load_wav(&path).expect("load wav");
        assert_eq!(sample.sample_rate, 44_100);
        assert_eq!(sample.channels, 1);
        assert_eq!(sample.frames, 4);
        assert!(sample.peaks.len() >= 2);
        assert_eq!(sample.peaks[0].samples_per_bucket, 1);
        assert!(
            sample.peaks[0]
                .buckets
                .iter()
                .any(|bucket| bucket.max > 0.4)
        );
        assert!(
            sample.peaks[0]
                .buckets
                .iter()
                .any(|bucket| bucket.min < -0.4)
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn decode_pcm16_wav_returns_interleaved_samples() {
        let decoded = decode_wav_bytes(&pcm16_wav(&[0, i16::MAX, i16::MIN])).expect("decode wav");
        assert_eq!(decoded.sample_rate, 44_100);
        assert_eq!(decoded.channels, 1);
        assert_eq!(decoded.frames, 3);
        assert_eq!(decoded.samples[0], 0.0);
        assert!(decoded.samples[1] > 0.99);
        assert_eq!(decoded.samples[2], -1.0);
    }

    #[test]
    fn decode_extensible_pcm24_wav() {
        let data = vec![0x00, 0x00, 0x00, 0xff, 0xff, 0x7f, 0x00, 0x00, 0x80];
        let wav = wav_with_chunks(
            vec![
                (*b"fmt ", extensible_fmt(1, 48_000, 24, PCM_SUBFORMAT_GUID)),
                (*b"data", data),
            ],
            None,
        );
        let decoded = decode_wav_bytes(&wav).expect("decode extensible pcm24");
        assert_eq!(decoded.sample_rate, 48_000);
        assert_eq!(decoded.frames, 3);
        assert_eq!(decoded.samples[0], 0.0);
        assert!(decoded.samples[1] > 0.99);
        assert_eq!(decoded.samples[2], -1.0);
    }

    #[test]
    fn decode_extensible_float32_wav() {
        let mut data = Vec::new();
        for sample in [0.0_f32, 0.5, -2.0] {
            data.extend_from_slice(&sample.to_le_bytes());
        }
        let wav = wav_with_chunks(
            vec![
                (
                    *b"fmt ",
                    extensible_fmt(1, 96_000, 32, IEEE_FLOAT_SUBFORMAT_GUID),
                ),
                (*b"data", data),
            ],
            None,
        );
        let decoded = decode_wav_bytes(&wav).expect("decode extensible float32");
        assert_eq!(decoded.sample_rate, 96_000);
        assert_eq!(decoded.samples, vec![0.0, 0.5, -1.0]);
    }

    #[test]
    fn unknown_chunks_and_odd_padding_are_skipped() {
        let wav = wav_with_chunks(
            vec![
                (*b"JUNK", vec![1, 2, 3]),
                (*b"fmt ", pcm_fmt(1, 1, 44_100, 16)),
                (*b"LIST", vec![4, 5, 6, 7, 8]),
                (*b"data", vec![0, 0, 0, 64]),
                (*b"bext", vec![9, 10, 11]),
            ],
            None,
        );
        let decoded = decode_wav_bytes(&wav).expect("decode with metadata chunks");
        assert_eq!(decoded.frames, 2);
        assert_eq!(decoded.samples[0], 0.0);
        assert!(decoded.samples[1] > 0.49);
    }

    #[test]
    fn riff_size_mismatch_is_a_warning_not_a_hard_error() {
        let wav = wav_with_chunks(
            vec![
                (*b"fmt ", pcm_fmt(1, 1, 44_100, 16)),
                (*b"data", vec![0, 0]),
            ],
            Some(12),
        );
        let decoded = decode_wav_bytes(&wav).expect("decode size mismatch");
        assert_eq!(decoded.frames, 1);
        assert!(
            decoded
                .warnings
                .iter()
                .any(|warning| warning.contains("RIFF declared length"))
        );
    }

    #[test]
    fn trailing_incomplete_data_frame_is_ignored_with_warning() {
        let wav = wav_with_chunks(
            vec![
                (*b"fmt ", pcm_fmt(1, 1, 44_100, 16)),
                (*b"data", vec![0, 0, 0]),
            ],
            None,
        );
        let decoded = decode_wav_bytes(&wav).expect("decode trailing byte");
        assert_eq!(decoded.frames, 1);
        assert!(
            decoded
                .warnings
                .iter()
                .any(|warning| warning.contains("trailing byte"))
        );
    }

    #[test]
    fn unsupported_compressed_format_returns_clear_error() {
        let wav = wav_with_chunks(
            vec![
                (*b"fmt ", pcm_fmt(2, 1, 44_100, 16)),
                (*b"data", vec![0, 0]),
            ],
            None,
        );
        let error = decode_wav_bytes(&wav).expect_err("compressed wav should fail");
        assert!(error.contains("unsupported wav format 2"));
    }

    #[test]
    fn registered_sample_can_be_looked_up_by_key() {
        let sample = SampleBuffer {
            id: "sample.wav".to_string(),
            path: PathBuf::from("/tmp/sample.wav"),
            sample_rate: 48_000,
            channels: 1,
            frames: 48_000,
            duration_seconds: 1.0,
            peaks: build_peak_pyramid(&vec![0.0; 1024]),
        };
        let registered = register_sample(sample);
        let fetched = get_registered_sample(&registered.cache_key()).expect("registered sample");
        assert_eq!(fetched.sample_rate, 48_000);
        assert_eq!(fetched.frames, 48_000);
    }

    #[test]
    fn best_peak_level_targets_subpixel_buckets_across_zooms() {
        let sample = SampleBuffer {
            id: "mip-test.wav".to_string(),
            path: PathBuf::from("/tmp/mip-test.wav"),
            sample_rate: 44_100,
            channels: 1,
            frames: 262_144,
            duration_seconds: 262_144.0 / 44_100.0,
            peaks: build_peak_pyramid(&vec![0.0; 262_144]),
        };
        // 262_144 frames across 1024 physical pixels -> 256 frames/px -> <= 128 spb.
        let level = sample.best_peak_level(262_144.0, 1024.0).expect("level");
        assert_eq!(level.samples_per_bucket, 128);
        // Zoomed in: 512 frames across 1024 physical pixels -> finest level (1 spb).
        let fine = sample.best_peak_level(512.0, 1024.0).expect("fine level");
        assert_eq!(fine.samples_per_bucket, 1);
        // Very zoomed out: 262_144 frames across 16 pixels -> 16384 frames/px -> 8192 spb.
        let coarse = sample.best_peak_level(262_144.0, 16.0).expect("coarse level");
        assert_eq!(coarse.samples_per_bucket, 8192);
    }

    fn assert_pyramids_equal(a: &[WaveformMipLevel], b: &[WaveformMipLevel], label: &str) {
        assert_eq!(a.len(), b.len(), "{label}: level count mismatch");
        for (lvl_idx, (la, lb)) in a.iter().zip(b.iter()).enumerate() {
            assert_eq!(
                la.samples_per_bucket, lb.samples_per_bucket,
                "{label}: level {lvl_idx} spb mismatch"
            );
            assert_eq!(
                la.buckets.len(),
                lb.buckets.len(),
                "{label}: level {lvl_idx} bucket count mismatch"
            );
            for (bi, (ba, bb)) in la.buckets.iter().zip(lb.buckets.iter()).enumerate() {
                assert_eq!(
                    (ba.min.to_bits(), ba.max.to_bits()),
                    (bb.min.to_bits(), bb.max.to_bits()),
                    "{label}: level {lvl_idx} bucket {bi} mismatch: {ba:?} vs {bb:?}"
                );
            }
        }
    }

    #[test]
    fn register_stereo_coarse_matches_separate_registration_bit_for_bit() {
        let frames = 13_579usize; // intentionally non-power-of-two
        let mut stereo = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 * 0.013;
            stereo.push((t.sin() * 0.85).clamp(-1.0, 1.0));
            stereo.push(((t * 1.7 + 0.4).cos() * 0.65).clamp(-1.0, 1.0));
        }

        for &(mix_spb, ch_spb) in &[(128, 128), (128, 16), (16, 64), (1, 8)] {
            let k_ref = format!("test-stereo-ref-{mix_spb}-{ch_spb}");
            let k_fast = format!("test-stereo-fast-{mix_spb}-{ch_spb}");
            SampleBuffer::register_coarse(Path::new(&k_ref), 48_000, 2, &stereo, mix_spb);
            SampleBuffer::register_channels_from(Path::new(&k_ref), 48_000, 2, &stereo, ch_spb);
            SampleBuffer::register_stereo_coarse(Path::new(&k_fast), 48_000, &stereo, mix_spb, ch_spb);

            let ref_m = get_registered_sample(&k_ref).unwrap();
            let fast_m = get_registered_sample(&k_fast).unwrap();
            assert_pyramids_equal(&ref_m.peaks, &fast_m.peaks, &format!("mix {mix_spb}/{ch_spb}"));

            let ref_c = get_registered_channels(&k_ref).unwrap();
            let fast_c = get_registered_channels(&k_fast).unwrap();
            assert_pyramids_equal(&ref_c[0].peaks, &fast_c[0].peaks, &format!("ch0 {mix_spb}/{ch_spb}"));
            assert_pyramids_equal(&ref_c[1].peaks, &fast_c[1].peaks, &format!("ch1 {mix_spb}/{ch_spb}"));

            SampleBuffer::unregister(&k_ref);
            SampleBuffer::unregister(&k_fast);
        }
    }

    #[test]
    fn patch_stereo_coarse_matches_full_rebuild_bit_for_bit() {
        let frames = 20_113usize;
        let mut stereo = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let t = i as f32 * 0.009;
            stereo.push(t.sin() * 0.5);
            stereo.push((t * 0.7).cos() * 0.4);
        }

        for &(mix_spb, ch_spb) in &[(128, 128), (128, 32), (32, 128)] {
            let prev = format!("test-patch-prev-{mix_spb}-{ch_spb}");
            let patched = format!("test-patch-out-{mix_spb}-{ch_spb}");
            let expected = format!("test-patch-exp-{mix_spb}-{ch_spb}");
            SampleBuffer::register_stereo_coarse(Path::new(&prev), 48_000, &stereo, mix_spb, ch_spb);

            let mut edited = stereo.clone();
            let dirty_lo = 3_117usize;
            let dirty_hi = 6_903usize;
            for f in dirty_lo..dirty_hi {
                edited[f * 2] = 0.92 * ((f as f32 * 0.05).sin());
                edited[f * 2 + 1] = -0.88 * ((f as f32 * 0.03).cos());
            }

            assert!(SampleBuffer::patch_stereo_coarse(
                &prev,
                &patched,
                48_000,
                &edited,
                mix_spb,
                ch_spb,
                dirty_lo,
                dirty_hi,
            ));
            SampleBuffer::register_stereo_coarse(Path::new(&expected), 48_000, &edited, mix_spb, ch_spb);

            let p_m = get_registered_sample(&patched).unwrap();
            let e_m = get_registered_sample(&expected).unwrap();
            assert_pyramids_equal(&p_m.peaks, &e_m.peaks, &format!("patch mix {mix_spb}/{ch_spb}"));

            let p_c = get_registered_channels(&patched).unwrap();
            let e_c = get_registered_channels(&expected).unwrap();
            assert_pyramids_equal(&p_c[0].peaks, &e_c[0].peaks, &format!("patch ch0 {mix_spb}/{ch_spb}"));
            assert_pyramids_equal(&p_c[1].peaks, &e_c[1].peaks, &format!("patch ch1 {mix_spb}/{ch_spb}"));

            SampleBuffer::unregister(&prev);
            SampleBuffer::unregister(&patched);
            SampleBuffer::unregister(&expected);
        }
    }
}
