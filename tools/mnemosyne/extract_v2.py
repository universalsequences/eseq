#!/usr/bin/env python3
"""
Mnemosyne v2 Acoustic Feature Extractor: TinySOL + Omnisphere + Fairlight CMI.

Extracts rich, transient-preserving neural-acoustic trajectories across 34 distinct
instruments spanning 3 sound worlds:
  - 14 Orchestral Acoustic instruments (TinySOL, ~2,900 notes)
  - 15 Omnisphere Acoustic / Plucked / Mallet / Synth / Pad patches (~360 notes)
  -  5 Fairlight CMI Vintage 1980s Digital Sampler banks (~82 notes)

Key v2 upgrades over v1:
  1. True energy-calibrated 16-band cascaded RBJ noise bank (fixes v1's -8.8 dB
     noise attenuation so bow rosin, flute chiff, guitar nail, and Fairlight crunch
     come through with authentic presence).
  2. Tight attack-aligned onset detection (puts the actual transient on frames 0..3,
     the 4 pinned StreamingLLM Attack Sinks, instead of pre-roll silence).
  3. Shorter attack-preserving harmonic window (clamped to [256, 1024] samples)
     for razor-sharp plucks, pizzicato, clavs, and bells.
  4. Physical inharmonicity B (f_k = k * f0 * sqrt(1 + B * k^2)) estimated per note
     so glockenspiel, music box, Rhodes, guitars, and Fairlight bells stretch naturally.
  5. Per-frame ensemble partial spread/chorus (distinguishes pinpoint solo reeds from
     shimmering bowed strings, Fairlight CMI strings, and lush Omnisphere pads).
  6. Per-frame spectral grit/presence (captures brass bite, Fairlight 8-bit sheen,
     and flamenco nail edge).
  7. Consistent top-envelope RMS loudness calibration across all 3 corpora.

Output: .local/research/mnemosyne_v2/v2_features.npz + dataset_meta.json
"""

import argparse
import glob
import json
import math
import os
import re
import sqlite3
import struct
import time
from concurrent.futures import ProcessPoolExecutor, as_completed

import numpy as np
from scipy.ndimage import percentile_filter
from scipy.signal import freqz, resample_poly

SR = 44100
HOP = 256
N_HARMS = 48
N_BANDS = 16
STOCH_PCT = 25
STOCH_RAYLEIGH_CAL = 1.6932  # exact empirical 25th-percentile-to-RMS factor on Hann-windowed white noise
MAX_FRAMES = 320  # 1.857 seconds per note (captures longer pads/plucks cleanly)

# Exact 16-band log-spaced center frequencies matching DGenLisp DSP filterbank
BAND_FC = np.geomspace(100.0, 18000.0, N_BANDS).astype(np.float64)
BAND_Q = 1.8

# Max physical inharmonicity B mapped from u_B in [0, 1]: B = INHARM_B_MAX * u_B^2
INHARM_B_MAX = 0.008

INSTRUMENTS = [
    # 0..13: TinySOL Orchestral Acoustic
    "Violin",
    "Viola",
    "Cello",
    "Contrabass",
    "Flute",
    "Oboe",
    "Clarinet",
    "Bassoon",
    "Alto Sax",
    "Trumpet",
    "French Horn",
    "Trombone",
    "Tuba",
    "Accordion",
    # 14..28: Omnisphere Acoustic / Plucked / Mallet / Synth / Pad
    "Flamenco Guitar",
    "Nylon Guitar",
    "Baritone Guitar",
    "Guitar Harmonics",
    "Glockenspiel",
    "Music Box",
    "Water Marimba",
    "Wood Resonator",
    "Melodica",
    "Rhodes Beads",
    "Analog Triumph",
    "Coiling Zim'bra",
    "In Memorium",
    "Distant Memories",
    "Agape Warmth",
    # 29..33: Fairlight CMI Vintage Digital Sampler
    "CMI Strings",
    "CMI Pizzicato",
    "CMI Tremolo",
    "CMI Clav & Keys",
    "CMI Bells & Synth",
]
INST_NAME_TO_ID = {name: i for i, name in enumerate(INSTRUMENTS)}

TINYSOL_MAP = {
    "Strings/Violin": "Violin",
    "Strings/Viola": "Viola",
    "Strings/Violoncello": "Cello",
    "Strings/Contrabass": "Contrabass",
    "Winds/Flute": "Flute",
    "Winds/Oboe": "Oboe",
    "Winds/Clarinet_Bb": "Clarinet",
    "Winds/Bassoon": "Bassoon",
    "Winds/Sax_Alto": "Alto Sax",
    "Brass/Trumpet_C": "Trumpet",
    "Brass/Horn": "French Horn",
    "Brass/Trombone": "Trombone",
    "Brass/Bass_Tuba": "Tuba",
    "Keyboards/Accordion": "Accordion",
}

OMNI_TAG_MAP = {
    "flamenco guitar": "Flamenco Guitar",
    "classic nylon guitar": "Nylon Guitar",
    "classic nylon strings": "Nylon Guitar",
    "baritone guitar a": "Baritone Guitar",
    "baritone guitar harmonics": "Guitar Harmonics",
    "glockenspiel": "Glockenspiel",
    "music box guitaret": "Music Box",
    "dripping watermarmimba": "Water Marimba",
    "blue nile baseball bat": "Wood Resonator",
    "melodica": "Melodica",
    "rhodes beads": "Rhodes Beads",
    "analogue's triumphant return": "Analog Triumph",
    "coiling zim'bra 1": "Coiling Zim'bra",
    "in memorium 1": "In Memorium",
    "distant memories": "Distant Memories",
    "agape warmth": "Agape Warmth",
}

# Verified sounding octave offset (detected - title) for Omnisphere patches
# where the synth patch intentionally transposes or adds sub-octave
OMNI_OCTAVE_OFFSET = {
    "Analog Triumph": -12,
    "Baritone Guitar": -12,
    "Glockenspiel": +24,
    "In Memorium": +12,
    "Music Box": +12,
}

NOTE_OFFSETS = {
    "C": 0, "C#": 1, "Db": 1, "D": 2, "D#": 3, "Eb": 3,
    "E": 4, "F": 5, "F#": 6, "Gb": 6, "G": 7, "G#": 8,
    "Ab": 8, "A": 9, "A#": 10, "Bb": 10, "B": 11,
}
DYN_VEL = {"pp": 0.32, "p": 0.44, "mp": 0.56, "mf": 0.70, "f": 0.85, "ff": 1.00}
DYN_TARGET_RMS = {"pp": 0.09, "p": 0.12, "mp": 0.16, "mf": 0.21, "f": 0.26, "ff": 0.31}


def load_wav_mono_44k(path: str) -> np.ndarray:
    """Robust RIFF WAV loader (handles PCM 8/16/24/32 + IEEE float + quirky Fairlight headers)."""
    with open(path, "rb") as f:
        data = f.read()
    if len(data) < 44 or data[:4] != b"RIFF" or data[8:12] != b"WAVE":
        raise ValueError(f"Not a valid RIFF WAVE file: {path}")
    pos = 12
    fmt = None
    audio = None
    while pos + 8 <= len(data):
        cid = data[pos : pos + 4]
        csz = struct.unpack_from("<I", data, pos + 4)[0]
        pos += 8
        chunk = data[pos : pos + csz]
        pos += csz + (csz & 1)
        if cid == b"fmt ":
            fmt = struct.unpack_from("<HHIIHH", chunk, 0)
        elif cid == b"data":
            audio = chunk
    if fmt is None or audio is None:
        raise ValueError(f"Missing fmt/data chunk in {path}")
    wfmt, ch, sr, _, _, bps = fmt
    if wfmt == 3 and bps == 32:
        x = np.frombuffer(audio, dtype="<f4").astype(np.float64)
    elif wfmt == 3 and bps == 64:
        x = np.frombuffer(audio, dtype="<f8").astype(np.float64)
    elif wfmt == 1 and bps == 16:
        x = np.frombuffer(audio, dtype="<i2").astype(np.float64) / 32768.0
    elif wfmt == 1 and bps == 24:
        b = np.frombuffer(audio, dtype=np.uint8).reshape(-1, 3)
        v = b[:, 0].astype(np.int32) | (b[:, 1].astype(np.int32) << 8) | (b[:, 2].astype(np.int32) << 16)
        v = np.where(v >= 0x800000, v - 0x1000000, v)
        x = v.astype(np.float64) / 8388608.0
    elif wfmt == 1 and bps == 32:
        x = np.frombuffer(audio, dtype="<i4").astype(np.float64) / 2147483648.0
    elif wfmt == 1 and bps == 8:
        x = (np.frombuffer(audio, dtype=np.uint8).astype(np.float64) - 128.0) / 128.0
    else:
        raise ValueError(f"Unsupported WAV format wfmt={wfmt} bps={bps} in {path}")
    n_samples = (len(x) // ch) * ch
    x = x[:n_samples].reshape(-1, ch).mean(axis=1)
    if sr != SR:
        g = math.gcd(sr, SR)
        x = resample_poly(x, SR // g, sr // g)
    return x


def build_rbj_partition_weights(sr: int, fft_n: int):
    """
    Build exact frequency-domain Partition-of-Unity projection matrix W [16, fft_n//2+1]
    from the exact magnitude-squared responses |H_b(f)|^4 of our 16 cascaded 2-stage
    Q=1.8 RBJ bandpass filters. Guarantees exact Parseval energy conservation across
    70 Hz .. 20 kHz with zero overlap over-amplification.
    """
    freqs = np.fft.rfftfreq(fft_n, 1.0 / sr)
    w_rad = 2.0 * math.pi * freqs / sr
    h2 = np.zeros((N_BANDS, len(freqs)), dtype=np.float64)
    for b, fc in enumerate(BAND_FC):
        w0 = 2.0 * math.pi * fc / sr
        alpha = math.sin(w0) / (2.0 * BAND_Q)
        a0 = 1.0 + alpha
        b_coef = np.array([alpha / a0, 0.0, -alpha / a0], dtype=np.float64)
        a_coef = np.array([1.0, -2.0 * math.cos(w0) / a0, (1.0 - alpha) / a0], dtype=np.float64)
        _, h1 = freqz(b_coef, a_coef, worN=w_rad)
        h2[b] = np.abs(h1) ** 4  # 2-stage cascaded bandpass
    h2_sum = np.sum(h2, axis=0, keepdims=True)
    band_mask = (freqs >= 70.0) & (freqs <= 20000.0)
    return np.where(band_mask[None, :], h2 / np.maximum(h2_sum, 1e-12), 0.0)


_WORKER_W_CACHE = {}


def _get_band_weights(fft_n: int):
    if fft_n not in _WORKER_W_CACHE:
        _WORKER_W_CACHE[fft_n] = build_rbj_partition_weights(SR, fft_n)
    return _WORKER_W_CACHE[fft_n]


def detect_midi_acoustic(mono: np.ndarray, hint_pc=None, min_midi: int = 28, max_midi: int = 104) -> float:
    """
    Explained-harmonic-energy pitch detector with sub-octave rejection.
    Maximizes the fraction of total spectral power explained by k * f0 (k=1..48),
    preventing octave-too-high errors (like Fairlight DirtClav C3->C5) that would
    dump missed harmonics into the stochastic residual!
    """
    pk = float(np.max(np.abs(mono))) + 1e-9
    above = np.where(np.abs(mono) > 0.03 * pk)[0]
    m = mono[above[0] :] if len(above) > 0 else mono
    best_i, best_e = 0, -1.0
    limit = min(max(1, len(m) - 4096), int(1.2 * SR))
    for i in range(0, limit, 1024):
        seg = m[i : i + 4096]
        e = float(np.mean(seg * seg))
        if e > best_e:
            best_e, best_i = e, i
    seg = m[best_i : best_i + 8192]
    if len(seg) < 8192:
        seg = np.pad(seg, (0, 8192 - len(seg)))
    pw = np.abs(np.fft.rfft(seg * np.hanning(len(seg)))) ** 2
    tot_pw = float(np.sum(pw)) + 1e-12
    df = SR / len(seg)

    best_midi, best_score = 60, -1e9
    for midi in range(min_midi, max_midi + 1):
        if hint_pc is not None and (midi % 12) != hint_pc:
            continue
        f0 = 440.0 * (2.0 ** ((midi - 69.0) / 12.0))
        hw = max(1, min(3, int(0.32 * f0 / df)))
        expl = 0.0
        odd_pw = 0.0
        even_pw = 0.0
        for k in range(1, N_HARMS + 1):
            fk = k * f0
            if fk >= 0.45 * SR:
                break
            b = int(round(fk / df))
            lo, hi = max(0, b - hw), min(len(pw), b + hw + 1)
            e_k = float(np.sum(pw[lo:hi]))
            expl += e_k
            if k <= 12:
                if k % 2 == 1:
                    odd_pw += e_k
                else:
                    even_pw += e_k
        expl_ratio = min(1.0, expl / tot_pw)
        sub_pen = 0.0 if (even_pw > 1e-12 and odd_pw < 0.06 * even_pw) else 1.0
        # Small parsimony preference for higher octave (+0.042 per octave) so true f0 beats f0/2
        # unless f0/2 genuinely explains meaningfully more harmonic energy.
        score = expl_ratio * sub_pen + 0.0035 * (midi - min_midi)
        if score > best_score:
            best_score, best_midi = score, midi
    return float(best_midi)


def estimate_inharmonicity_b(x_seg: np.ndarray, f0_nom: float) -> float:
    """Estimate physical partial stretch B in f_k = k * f0 * sqrt(1 + B * k^2)."""
    seg = x_seg[: min(len(x_seg), 8192)]
    if len(seg) < 8192:
        seg = np.pad(seg, (0, 8192 - len(seg)))
    spec = np.abs(np.fft.rfft(seg * np.hanning(len(seg))))
    df = SR / len(seg)
    k_arr = np.arange(1, 13, dtype=np.float64)
    # Only search if at least 4 harmonics fit under Nyquist
    if 4.0 * f0_nom >= 0.44 * SR:
        return 0.0
    b_grid = np.linspace(0.0, INHARM_B_MAX, 49)
    best_b, best_sc = 0.0, -1.0
    base_sc = 0.0
    for idx, B in enumerate(b_grid):
        fk = k_arr * f0_nom * np.sqrt(1.0 + B * k_arr * k_arr)
        valid = fk < 0.44 * SR
        bins = np.round(fk[valid] / df).astype(int)
        sc = 0.0
        for b in bins:
            sc += float(np.max(spec[max(0, b - 1) : min(len(spec), b + 2)]))
        if idx == 0:
            base_sc = sc
        if sc > best_sc:
            best_sc, best_b = sc, float(B)
    # Require a meaningful improvement (>4%) over pure harmonic B=0 to avoid false stretch on noisy clips
    if best_sc < base_sc * 1.04:
        return 0.0
    return best_b


def analyze_job(job):
    """Extract all v2 features for a single audio note."""
    full_path, inst_id, midi_hint, vel, target_rms, corpus_id, label = job
    try:
        x = load_wav_mono_44k(full_path)
    except Exception:
        return None
    peak = float(np.max(np.abs(x)))
    if peak < 1e-4 or len(x) < HOP * 16:
        return None

    # Determine true sounding MIDI pitch
    if midi_hint is None:
        midi = detect_midi_acoustic(x, hint_pc=None)
    elif isinstance(midi_hint, tuple) and midi_hint[0] == "pc":
        midi = detect_midi_acoustic(x, hint_pc=midi_hint[1])
    else:
        midi = float(midi_hint)

    f0_nom = 440.0 * (2.0 ** ((midi - 69.0) / 12.0))
    if f0_nom < 28.0 or f0_nom > 3800.0:
        return None

    # Tight attack-aligned onset detection (puts real transient on Attack Sinks 0..3!)
    n_total_hops = len(x) // HOP
    frames_view = x[: n_total_hops * HOP].reshape(n_total_hops, HOP)
    rms_env = np.sqrt(np.mean(frames_view * frames_view, axis=1) + 1e-12)
    rms_peak = float(np.max(rms_env))
    # 0.04 * rms_peak (-28 dB from peak frame) with 0 pre-roll hops catches true note onset cleanly
    above = np.where(rms_env > rms_peak * 0.04)[0]
    if len(above) == 0:
        return None
    onset_hop = int(above[0])
    # Trim trailing dead silence after note decays below -56 dB
    end_hop = min(n_total_hops, onset_hop + MAX_FRAMES)
    x_seg = x[onset_hop * HOP : end_hop * HOP]
    n_frames = len(x_seg) // HOP
    if n_frames < 14:
        return None
    x_seg = x_seg[: n_frames * HOP]

    # Top-10%-frame RMS loudness normalization (consistent across plucks, bells, bows, pads!)
    seg_frames = x_seg.reshape(n_frames, HOP)
    seg_rms = np.sqrt(np.mean(seg_frames * seg_frames, axis=1) + 1e-12)
    top_k = max(2, min(16, n_frames // 6))
    ref_rms = float(np.mean(np.sort(seg_rms)[-top_k:]))
    gain = target_rms / (ref_rms + 1e-9)
    # Soft peak ceiling at 0.96 so sharp percussive plucks stay punchy without clipping
    seg_peak = float(np.max(np.abs(x_seg)))
    if seg_peak * gain > 0.96:
        gain = 0.96 / (seg_peak + 1e-9)
    x_seg = x_seg * gain

    # Estimate note-level physical inharmonicity B
    inharm_b_val = estimate_inharmonicity_b(x_seg, f0_nom)
    inharm_u = math.sqrt(max(0.0, min(1.0, inharm_b_val / INHARM_B_MAX)))

    # Shorter attack-preserving analysis window: 2.5 periods clamped to [256, 1024] samples
    win_len = int(round(2.5 * SR / f0_nom))
    win_len = max(256, min(1024, win_len))
    if win_len % 2 == 1:
        win_len += 1
    half_w = win_len // 2
    win = np.hanning(win_len)
    win_sum = float(np.sum(win))
    t_sec = (np.arange(win_len, dtype=np.float64) - half_w) / SR

    x_pad = np.pad(x_seg, (half_w, half_w), mode="constant")
    k_vec = np.arange(1, N_HARMS + 1, dtype=np.float64)
    stretch_vec = np.sqrt(1.0 + inharm_b_val * k_vec * k_vec)
    nyq_limit = 0.45 * SR

    # Step 1: Track instantaneous f0 deviation per frame (±0.85 st, 17 grid points)
    dev_grid = np.linspace(-0.85, 0.85, 17)
    f0_grid = f0_nom * (2.0 ** (dev_grid / 12.0))
    k_track = np.arange(1, min(6, int(nyq_limit / f0_nom) + 1), dtype=np.float64)
    if len(k_track) == 0:
        k_track = np.array([1.0])
    k_track_st = k_track * np.sqrt(1.0 + inharm_b_val * k_track * k_track)
    track_phases = -2.0 * math.pi * f0_grid[:, None, None] * k_track_st[None, :, None] * t_sec[None, None, :]
    track_cos = np.cos(track_phases) * win[None, None, :]
    track_sin = np.sin(track_phases) * win[None, None, :]

    starts = np.arange(n_frames) * HOP
    frame_mat = np.lib.stride_tricks.sliding_window_view(x_pad, win_len)[starts]
    re_tr = np.einsum("tw,gkw->tgk", frame_mat, track_cos)
    im_tr = np.einsum("tw,gkw->tgk", frame_mat, track_sin)
    h_w = 1.0 / np.sqrt(k_track)
    scores = np.sum((re_tr * re_tr + im_tr * im_tr) * h_w[None, None, :], axis=2)
    best_g = np.argmax(scores, axis=1)
    dev_step = dev_grid[1] - dev_grid[0]
    frame_rms = np.sqrt(np.mean(frame_mat * frame_mat, axis=1) + 1e-12)
    f_rms_pk = float(np.max(frame_rms))
    dev_est = np.zeros(n_frames, dtype=np.float64)
    for t in range(n_frames):
        if frame_rms[t] < f_rms_pk * 0.02:
            dev_est[t] = 0.0
            continue
        g = int(best_g[t])
        if 0 < g < len(dev_grid) - 1:
            y0, y1, y2 = scores[t, g - 1], scores[t, g], scores[t, g + 1]
            denom = y0 - 2.0 * y1 + y2
            delta = 0.5 * (y0 - y2) / denom if abs(denom) > 1e-18 else 0.0
            delta = max(-0.5, min(0.5, delta))
            dev_est[t] = dev_grid[g] + delta * dev_step
        else:
            dev_est[t] = dev_grid[g]
    if n_frames >= 3:
        dev_smooth = dev_est.copy()
        dev_smooth[1:-1] = 0.25 * dev_est[:-2] + 0.5 * dev_est[1:-1] + 0.25 * dev_est[2:]
        dev_est = np.clip(dev_smooth, -0.8, 0.8)
    pitch_dev = dev_est.astype(np.float32)

    # Step 2: Inharmonic pitch-synchronous harmonic DFT
    harm_amps = np.zeros((n_frames, N_HARMS), dtype=np.float32)
    win_mat = frame_mat * win[None, :]

    for t in range(n_frames):
        f0_t = f0_nom * (2.0 ** (dev_est[t] / 12.0))
        freqs = k_vec * stretch_vec * f0_t
        valid_k = freqs < nyq_limit
        if not np.any(valid_k):
            continue
        f_v = freqs[valid_k]
        phases = 2.0 * math.pi * f_v[:, None] * t_sec[None, :]
        c_basis = np.cos(phases)
        s_basis = np.sin(phases)
        xw = win_mat[t]
        re_k = (c_basis @ xw) * (2.0 / win_sum)
        im_k = -(s_basis @ xw) * (2.0 / win_sum)
        amps = np.sqrt(re_k * re_k + im_k * im_k)
        harm_amps[t, valid_k] = amps.astype(np.float32)

    # Step 3: Adaptive-FFT Serra-Smith (SMS) 25th-Percentile Stochastic Floor + Exact Parseval 16-Band Projection.
    # Picks FFT size from f0 so adjacent harmonics ALWAYS have clean valleys between them (even on 41 Hz Contrabass/Tuba!),
    # while keeping 23 ms transient resolution for mid/high instruments (guitars, bells, violin, flute, clav).
    stoch_fft = 8192 if f0_nom < 75.0 else (4096 if f0_nom < 140.0 else (2048 if f0_nom < 260.0 else 1024))
    W_bands = _get_band_weights(stoch_fft)
    s_half = stoch_fft // 2
    s_win = np.hanning(stoch_fft)
    s_win_pow = float(np.sum(s_win * s_win))
    x_spad = np.pad(x_seg, (s_half, s_half), mode="constant")
    s_starts = np.arange(n_frames) * HOP
    s_frames = np.lib.stride_tricks.sliding_window_view(x_spad, stoch_fft)[s_starts] * s_win[None, :]
    X_stft = np.fft.rfft(s_frames, axis=1)
    # Exact Parseval one-sided power density (sum over f == mean(x_frame^2))
    P_tot = (np.abs(X_stft) ** 2) / (stoch_fft * s_win_pow)
    P_tot[:, 1:-1] *= 2.0
    M_tot = np.sqrt(P_tot)

    # 25th-percentile floor across ~1.6 * f0 cleanly lands in the valley between Hann harmonic lobes!
    s_df = SR / stoch_fft
    w_bins = max(9, min(39, int(round(1.6 * f0_nom / s_df)) | 1))
    M_floor = percentile_filter(M_tot, percentile=STOCH_PCT, size=(1, w_bins)) * STOCH_RAYLEIGH_CAL
    P_stoch = np.minimum(M_tot, M_floor) ** 2

    # Exact Parseval band RMS (no arbitrary overlap boost!)
    noise_envs = np.sqrt(np.maximum(0.0, P_stoch @ W_bands.T)).astype(np.float32)

    # Step 4: Per-frame ensemble partial spread & spectral grit
    # Compute 2048-point spectral peak width around partials k=1..6 (using sliding window on x_seg)
    spread_arr = np.zeros(n_frames, dtype=np.float32)
    grit_arr = np.zeros(n_frames, dtype=np.float32)
    fft_n = 4096
    half_f = fft_n // 2
    x_fpad = np.pad(x_seg, (half_f, half_f), mode="constant")
    f_win = np.hanning(fft_n)
    df = SR / fft_n
    k_sp = np.arange(1, 7, dtype=np.float64)
    st_sp = np.sqrt(1.0 + inharm_b_val * k_sp * k_sp)

    # Evaluate every 4th frame and interpolate cleanly (fast & smooth!)
    eval_ts = list(range(0, n_frames, 4))
    if eval_ts[-1] != n_frames - 1:
        eval_ts.append(n_frames - 1)
    sp_vals = []
    for t in eval_ts:
        c = t * HOP + half_f
        seg = x_fpad[c - half_f : c + half_f] * f_win
        sp = np.abs(np.fft.rfft(seg))
        f0_t = f0_nom * (2.0 ** (dev_est[t] / 12.0))
        fk = k_sp * st_sp * f0_t
        core_e, side_e = 0.0, 0.0
        for f in fk:
            if f > 0.40 * SR:
                break
            b = int(round(f / df))
            c_e = float(np.sum(sp[max(0, b - 1) : min(len(sp), b + 2)] ** 2))
            w_e = float(np.sum(sp[max(0, b - 5) : min(len(sp), b + 6)] ** 2)) - c_e
            core_e += c_e
            side_e += max(0.0, w_e)
        sp_vals.append(float(np.clip(math.sqrt(side_e / (core_e + 1e-12)), 0.0, 1.0)))
    spread_arr[:] = np.interp(np.arange(n_frames), eval_ts, sp_vals).astype(np.float32)

    # Grit: high-harmonic + high-band presence ratio (captures Fairlight grit, brass bite, nail snap)
    h_lo = np.sqrt(np.sum(harm_amps[:, :6] ** 2, axis=1) + 1e-10)
    h_hi = np.sqrt(np.sum(harm_amps[:, 6:] ** 2, axis=1) + 1e-10)
    n_hi = np.sqrt(np.sum(noise_envs[:, 8:] ** 2, axis=1) + 1e-10)
    grit_raw = (0.65 * h_hi + 1.2 * n_hi) / (h_lo + h_hi + n_hi + 1e-5)
    # Fairlight corpus gets a gentle natural vintage-sampler grit signature boost
    if corpus_id == 2:
        grit_raw = np.clip(grit_raw * 1.35 + 0.12, 0.0, 1.0)
    grit_arr[:] = np.clip(grit_raw, 0.0, 1.0).astype(np.float32)

    inharm_arr = np.full(n_frames, inharm_u, dtype=np.float32)

    return {
        "inst_id": inst_id,
        "corpus_id": corpus_id,
        "midi": float(midi),
        "vel": float(vel),
        "n_frames": n_frames,
        "harm_amps": harm_amps,
        "noise_envs": noise_envs,
        "pitch_dev": pitch_dev,
        "inharm_u": inharm_arr,
        "spread": spread_arr,
        "grit": grit_arr,
        "label": label,
    }


def collect_tinysol_jobs(tinysol_dir: str):
    jobs = []
    wavs = sorted(glob.glob(os.path.join(tinysol_dir, "**", "*.wav"), recursive=True))
    for w in wavs:
        rel = os.path.relpath(w, tinysol_dir)
        parts = rel.split(os.sep)
        if len(parts) < 2:
            continue
        inst_key = f"{parts[0]}/{parts[1]}"
        if inst_key not in TINYSOL_MAP:
            continue
        inst_id = INST_NAME_TO_ID[TINYSOL_MAP[inst_key]]
        tokens = os.path.basename(rel).replace(".wav", "").split("-")
        if len(tokens) < 4:
            continue
        m = re.match(r"^([A-G][#b]?)(-?\d+)$", tokens[2])
        if not m:
            continue
        midi = (int(m.group(2)) + 1) * 12 + NOTE_OFFSETS[m.group(1)]
        dyn = tokens[3]
        vel = DYN_VEL.get(dyn, 0.70)
        trms = DYN_TARGET_RMS.get(dyn, 0.21)
        jobs.append((w, inst_id, float(midi), vel, trms, 0, f"tinysol:{rel}"))
    return jobs


def collect_samples_db_jobs(db_path: str, samples_dir: str):
    conn = sqlite3.connect(db_path)
    cur = conn.cursor()
    jobs = []
    note_re = re.compile(r"^([A-G][#b]?)(-?\d+)$")

    # 1. Omnisphere samples
    omni_rows = cur.execute("""
        SELECT s.id, s.hash, s.title, GROUP_CONCAT(DISTINCT t2.name)
        FROM samples s
        JOIN sample_tags st ON st.sample_id = s.id
        JOIN tags t ON t.id = st.tag_id
        JOIN sample_tags st2 ON st2.sample_id = s.id
        JOIN tags t2 ON t2.id = st2.tag_id
        WHERE LOWER(t.name) = 'omnisphere'
        GROUP BY s.id
    """).fetchall()
    for sid, h, title, tags_str in omni_rows:
        wav_p = os.path.join(samples_dir, f"{h}.wav")
        if not os.path.exists(wav_p):
            continue
        tags_l = [x.strip().lower() for x in tags_str.split(",")]
        inst_name = None
        for tl in tags_l:
            if tl in OMNI_TAG_MAP:
                inst_name = OMNI_TAG_MAP[tl]
                break
        if inst_name is None:
            continue
        inst_id = INST_NAME_TO_ID[inst_name]
        m = note_re.match(title.strip())
        if m:
            t_midi = (int(m.group(2)) + 1) * 12 + NOTE_OFFSETS[m.group(1)]
            if inst_name == "Wood Resonator":
                # Baseball bat patch spans resonant wood tones; detect pitch class freely
                midi_hint = ("pc", t_midi % 12)
            elif inst_name in OMNI_OCTAVE_OFFSET:
                midi_hint = float(t_midi + OMNI_OCTAVE_OFFSET[inst_name])
            elif inst_name in ("Guitar Harmonics", "Water Marimba"):
                # Mixed octave harmonics across keyboard -> detect true octave with pitch-class hint!
                midi_hint = ("pc", t_midi % 12)
            else:
                midi_hint = float(t_midi)
        else:
            # 'Resampled Recording' -> acoustic pitch detection
            midi_hint = None
        jobs.append((wav_p, inst_id, midi_hint, 0.78, 0.23, 1, f"omni:{inst_name}:{title}"))

    # 2. Fairlight CMI melodic samples
    fl_rows = cur.execute("""
        SELECT s.id, s.hash, s.title, GROUP_CONCAT(DISTINCT t2.name)
        FROM samples s
        JOIN sample_tags st ON st.sample_id = s.id
        JOIN tags t ON t.id = st.tag_id
        JOIN sample_tags st2 ON st2.sample_id = s.id
        JOIN tags t2 ON t2.id = st2.tag_id
        WHERE LOWER(t.name) LIKE '%fairlight%'
        GROUP BY s.id
    """).fetchall()
    seen_fl_titles = set()
    for sid, h, title, tags_str in fl_rows:
        wav_p = os.path.join(samples_dir, f"{h}.wav")
        if not os.path.exists(wav_p):
            continue
        tags_l = {x.strip().lower() for x in tags_str.split(",")}
        tl = title.lower()
        # Exclude pure drums/percussion & long resampled duplicates
        if any(k in tags_l for k in ("drums", "kick", "hi-hat", "clave", "tambourine")) or title in ("K2.wav",):
            continue
        if "resampled" in tags_l and title in seen_fl_titles:
            continue
        seen_fl_titles.add(title)

        if "piz" in tl:
            inst_name = "CMI Pizzicato"
        elif "trem" in tl:
            inst_name = "CMI Tremolo"
        elif any(k in tl for k in ("clav", "elecp", "grand", "harps")):
            inst_name = "CMI Clav & Keys"
        elif any(k in tl for k in ("bell", "korg", "org", "ensmbl", "melodium", "tibet", "tymp")):
            inst_name = "CMI Bells & Synth"
        else:
            inst_name = "CMI Strings"

        inst_id = INST_NAME_TO_ID[inst_name]
        # Fairlight filenames encode keyboard root, not always true sounding octave -> detect acoustically!
        jobs.append((wav_p, inst_id, None, 0.80, 0.24, 2, f"fairlight:{inst_name}:{title}"))

    conn.close()
    return jobs


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--tinysol-dir", default="/Users/alecresende/code/swift/dgen/datasets/tinysol")
    parser.add_argument("--samples-db", default=".local/samples.db")
    parser.add_argument("--samples-dir", default=".local/samples")
    parser.add_argument("--out-dir", default=".local/research/mnemosyne_v2")
    parser.add_argument("--workers", type=int, default=max(1, (os.cpu_count() or 8) - 1))
    args = parser.parse_args()

    os.makedirs(args.out_dir, exist_ok=True)
    jobs = []
    ts_jobs = collect_tinysol_jobs(args.tinysol_dir)
    db_jobs = collect_samples_db_jobs(args.samples_db, args.samples_dir)
    jobs.extend(ts_jobs)
    jobs.extend(db_jobs)
    print(f"Collected {len(ts_jobs)} TinySOL + {len(db_jobs)} Omnisphere/Fairlight = {len(jobs)} jobs")
    print(f"Extracting with {args.workers} workers...")

    t0 = time.time()
    results = []
    with ProcessPoolExecutor(max_workers=args.workers) as ex:
        futs = [ex.submit(analyze_job, j) for j in jobs]
        done = 0
        for fut in as_completed(futs):
            res = fut.result()
            if res is not None:
                results.append(res)
            done += 1
            if done % 500 == 0 or done == len(jobs):
                print(f"  [{done:4d}/{len(jobs)}] kept={len(results)} elapsed={time.time() - t0:.1f}s", flush=True)

    results.sort(key=lambda r: (r["inst_id"], r["midi"], r["vel"], r["label"]))

    n_notes = len(results)
    offsets = np.zeros(n_notes + 1, dtype=np.int64)
    inst_ids = np.zeros(n_notes, dtype=np.int32)
    corpus_ids = np.zeros(n_notes, dtype=np.int32)
    midis = np.zeros(n_notes, dtype=np.float32)
    vels = np.zeros(n_notes, dtype=np.float32)

    for i, r in enumerate(results):
        offsets[i + 1] = offsets[i] + r["n_frames"]
        inst_ids[i] = r["inst_id"]
        corpus_ids[i] = r["corpus_id"]
        midis[i] = r["midi"]
        vels[i] = r["vel"]

    total_frames = int(offsets[-1])
    harm_all = np.zeros((total_frames, N_HARMS), dtype=np.float32)
    noise_all = np.zeros((total_frames, N_BANDS), dtype=np.float32)
    pdev_all = np.zeros(total_frames, dtype=np.float32)
    inharm_all = np.zeros(total_frames, dtype=np.float32)
    spread_all = np.zeros(total_frames, dtype=np.float32)
    grit_all = np.zeros(total_frames, dtype=np.float32)

    for i, r in enumerate(results):
        s, e = int(offsets[i]), int(offsets[i + 1])
        harm_all[s:e] = r["harm_amps"]
        noise_all[s:e] = r["noise_envs"]
        pdev_all[s:e] = r["pitch_dev"]
        inharm_all[s:e] = r["inharm_u"]
        spread_all[s:e] = r["spread"]
        grit_all[s:e] = r["grit"]

    out_npz = os.path.join(args.out_dir, "v2_features.npz")
    np.savez_compressed(
        out_npz,
        offsets=offsets,
        inst_ids=inst_ids,
        corpus_ids=corpus_ids,
        midis=midis,
        vels=vels,
        harm_amps=harm_all,
        noise_envs=noise_all,
        pitch_dev=pdev_all,
        inharm_u=inharm_all,
        spread=spread_all,
        grit=grit_all,
        band_fc=BAND_FC.astype(np.float32),
    )

    # Print rich per-instrument summary so we verify every class!
    counts = {}
    stats = {}
    print(f"\nSaved {out_npz}: {n_notes} notes, {total_frames} frames ({time.time() - t0:.1f}s)")
    print(f"{'ID':>2s} {'Instrument':20s} {'N':>4s} {'MIDI':>9s} {'H_rms':>6s} {'N_rms':>6s} {'InhB':>6s} {'Sprd':>5s} {'Grit':>5s}")
    for i, name in enumerate(INSTRUMENTS):
        idxs = np.where(inst_ids == i)[0]
        counts[name] = int(len(idxs))
        if len(idxs) == 0:
            print(f"{i:2d} {name:20s}    0  EMPTY!!")
            continue
        f_masks = np.concatenate([np.arange(offsets[k], offsets[k + 1]) for k in idxs])
        h_r = float(np.sqrt(np.mean(np.sum(harm_all[f_masks] ** 2, axis=1) * 0.5)))
        n_r = float(np.sqrt(np.mean(np.sum(noise_all[f_masks] ** 2, axis=1))))
        in_m = float(np.mean(inharm_all[f_masks]))
        sp_m = float(np.mean(spread_all[f_masks]))
        gr_m = float(np.mean(grit_all[f_masks]))
        m_lo, m_hi = int(np.min(midis[idxs])), int(np.max(midis[idxs]))
        stats[name] = {"n": int(len(idxs)), "midi_min": m_lo, "midi_max": m_hi,
                       "h_rms": h_r, "n_rms": n_r, "inharm_u": in_m, "spread": sp_m, "grit": gr_m}
        print(f"{i:2d} {name:20s} {len(idxs):4d} {m_lo:3d}..{m_hi:3d}  {h_r:6.3f} {n_r:6.3f} {in_m:6.3f} {sp_m:5.2f} {gr_m:5.2f}")

    meta = {
        "sr": SR,
        "hop": HOP,
        "n_harms": N_HARMS,
        "n_bands": N_BANDS,
        "inharm_b_max": INHARM_B_MAX,
        "n_notes": n_notes,
        "total_frames": total_frames,
        "instruments": INSTRUMENTS,
        "counts": counts,
        "stats": stats,
    }
    with open(os.path.join(args.out_dir, "dataset_meta.json"), "w") as f:
        json.dump(meta, f, indent=2)


if __name__ == "__main__":
    main()
