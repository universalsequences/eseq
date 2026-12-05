"""Audio I/O helpers. Arrays are float32, shape (frames, channels)."""

from __future__ import annotations

from pathlib import Path

import numpy as np

SAMPLE_RATE = 44100


def decode(path: Path, sample_rate: int = SAMPLE_RATE) -> np.ndarray:
    """Decode any format mlx-audio-io reads (wav/flac/mp3/m4a/aiff…) to stereo float32 at `sample_rate`."""
    import mlx_audio_io

    audio, _ = mlx_audio_io.load(str(path), sr=sample_rate, dtype="float32", layout="channels_last")
    x = np.array(audio, dtype=np.float32, copy=True)
    if x.ndim == 1:
        x = x[:, None]
    if x.shape[1] == 1:
        x = np.repeat(x, 2, axis=1)
    elif x.shape[1] > 2:
        x = x[:, :2]
    return x


def read(path: Path) -> tuple[np.ndarray, int]:
    import soundfile as sf

    x, sr = sf.read(str(path), dtype="float32", always_2d=True)
    return x, int(sr)


def write_float_wav(path: Path, x: np.ndarray, sample_rate: int = SAMPLE_RATE) -> None:
    import soundfile as sf

    sf.write(str(path), x, sample_rate, subtype="FLOAT")


def write_flac24(path: Path, x: np.ndarray, sample_rate: int = SAMPLE_RATE) -> int:
    """Write 24-bit FLAC, clipping to [-1, 1]. Returns the number of clipped samples."""
    import soundfile as sf

    clipped = int(np.count_nonzero(np.abs(x) > 1.0))
    tmp = path.with_name(path.name + ".partial")
    sf.write(str(tmp), np.clip(x, -1.0, 1.0), sample_rate, subtype="PCM_24", format="FLAC")
    tmp.replace(path)
    return clipped


def resample(x: np.ndarray, sr_in: int, sr_out: int) -> np.ndarray:
    if sr_in == sr_out:
        return x
    import soxr

    return soxr.resample(x, sr_in, sr_out).astype(np.float32)


def fit_length(x: np.ndarray, frames: int) -> np.ndarray:
    if len(x) >= frames:
        return x[:frames]
    pad = np.zeros((frames - len(x),) + x.shape[1:], dtype=x.dtype)
    return np.concatenate([x, pad], axis=0)
