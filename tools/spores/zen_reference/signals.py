"""Deterministic test signals and reference configurations for the Spore
Halftime parity checks (shared by make_reference.py and compare.py)."""
import os
import wave

import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.normpath(os.path.join(HERE, "..", "..", ".."))
VCSL = os.path.join(REPO, "content", "packages", "universalsequences.factory-samples", "samples", "vcsl")

SECONDS = 8.0  # four bars at 120 BPM

# Control settings, in the curve-mapped channel values of
# zen-halftime-extract.md §2 (gd tops out at 0.7).
CONFIGS = {
    "off": dict(ht=0, gd=0, rv=0, rvw=0, fl=0),
    "halftime": dict(ht=1, gd=0, rv=0, rvw=0, fl=0),
    "halftime-half": dict(ht=0.5, gd=0, rv=0, rvw=0, fl=0),
    "granular": dict(ht=0, gd=0.7, rv=0, rvw=0, fl=0),
    "reverse-flanger": dict(ht=0, gd=0, rv=1, rvw=1, fl=1),
}


def read_wav(path):
    with wave.open(path) as w:
        n, ch, width, sr = w.getnframes(), w.getnchannels(), w.getsampwidth(), w.getframerate()
        raw = w.readframes(n)
    if width == 2:
        x = np.frombuffer(raw, "<i2").astype(np.float32) / 32768.0
    elif width == 3:
        b = np.frombuffer(raw, np.uint8).reshape(-1, 3)
        v = (b[:, 0].astype(np.int32) | (b[:, 1].astype(np.int32) << 8) | (b[:, 2].astype(np.int32) << 16))
        v = np.where(v >= 1 << 23, v - (1 << 24), v)
        x = v.astype(np.float32) / float(1 << 23)
    elif width == 4:
        x = np.frombuffer(raw, "<i4").astype(np.float32) / float(1 << 31)
    else:
        raise ValueError(f"{path}: {width}-byte samples")
    x = x.reshape(-1, ch)
    if ch == 1:
        x = np.repeat(x, 2, axis=1)
    return x[:, :2], sr


def write_wav(path, x, sr):
    y = np.clip(np.asarray(x, np.float32), -1, 1)
    with wave.open(path, "wb") as w:
        w.setnchannels(2)
        w.setsampwidth(2)
        w.setframerate(sr)
        w.writeframes((y * 32767).astype("<i2").tobytes())


def _resample(x, src, dst):
    if src == dst:
        return x
    n = int(round(len(x) * dst / src))
    t = np.arange(n) * src / dst
    return np.stack([np.interp(t, np.arange(len(x)), x[:, c]) for c in range(2)], 1).astype(np.float32)


def impulses(sr, bpm=120.0, seconds=SECONDS):
    """A click on every 8th note, alternating hard left / right / centre."""
    n = int(seconds * sr)
    x = np.zeros((n, 2), np.float32)
    step = 60.0 / bpm / 2 * sr
    for k, pos in enumerate(np.arange(0, n, step)):
        i = int(round(pos))
        if i < n:
            x[i] = [(0.8, 0.0), (0.0, 0.8), (0.6, 0.6)][k % 3]
    return x


def noise_bursts(sr, bpm=120.0, seconds=SECONDS, seed=7):
    """60 ms decaying stereo noise bursts on beats, louder on the downbeat."""
    rng = np.random.default_rng(seed)
    n = int(seconds * sr)
    x = np.zeros((n, 2), np.float32)
    burst = int(0.06 * sr)
    env = np.exp(-np.arange(burst) / (0.015 * sr)).astype(np.float32)
    for k, pos in enumerate(np.arange(0, n, 60.0 / bpm * sr)):
        i = int(round(pos))
        m = min(burst, n - i)
        g = 0.7 if k % 4 == 0 else 0.35
        x[i:i + m] = rng.uniform(-g, g, (m, 2)).astype(np.float32) * env[:m, None]
    return x


def drum_loop(sr, bpm=120.0, seconds=SECONDS):
    """Kick/snare/hat 16th-note loop built from the VCSL factory samples."""
    kick, ks = read_wav(os.path.join(VCSL, "BDrumNew_hit_v7_rr1_Sum.wav"))
    snare, ss = read_wav(os.path.join(VCSL, "Snare2_HitSN_v7_rr1_Mid.wav"))
    hat, hs = read_wav(os.path.join(VCSL, "HiHat_HitC_v4_rr1_Mid.wav"))
    kick, snare, hat = _resample(kick, ks, sr), _resample(snare, ss, sr), _resample(hat, hs, sr)
    pattern = {  # 16 steps per bar
        "k": [0, 6, 8, 11],
        "s": [4, 12],
        "h": list(range(0, 16, 2)) + [15],
    }
    n = int(seconds * sr)
    x = np.zeros((n, 2), np.float32)
    step = 60.0 / bpm / 4 * sr
    for s in range(int(n / step) + 1):
        i = int(round(s * step))
        for key, smp, g in (("k", kick, 0.8), ("s", snare, 0.7), ("h", hat, 0.35)):
            if s % 16 in pattern[key] and i < n:
                m = min(len(smp), n - i)
                x[i:i + m] += g * smp[:m]
    return np.clip(x, -1, 1)


SIGNALS = {"impulses": impulses, "noise": noise_bursts, "drums": drum_loop}
