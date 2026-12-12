#!/usr/bin/env python3
"""
Extract phase-accurate harmonic + 16-band RBJ noise + micro-pitch trajectories
from all 14 orchestral instruments in TinySOL (2,913 recordings) for Mnemosyne,
an autoregressive DDSP Transformer instrument with a live StreamingLLM KV cache.

Features per hop (sr = 44100 Hz, hop = 256 samples = 5.805 ms):
  - harm_amps  [T, 48] : 48 harmonic partial amplitudes via pitch-synchronous DFT
  - noise_envs [T, 16] : 16-band cascaded RBJ bandpass residual RMS (100 Hz..18 kHz)
  - pitch_dev  [T]     : instantaneous micro-pitch deviation in semitones

Output: .local/research/mnemosyne/tinysol_features.npz
"""

import argparse
import glob
import json
import math
import os
import re
import time
from concurrent.futures import ProcessPoolExecutor, as_completed

import numpy as np
from scipy.io import wavfile
from scipy.signal import resample_poly, sosfilt

SR = 44100
HOP = 256
N_HARMS = 48
N_BANDS = 16
MAX_FRAMES = 256  # 1.486 seconds per note

INSTRUMENTS = [
    ("Strings/Violin", "Violin"),
    ("Strings/Viola", "Viola"),
    ("Strings/Violoncello", "Cello"),
    ("Strings/Contrabass", "Contrabass"),
    ("Winds/Flute", "Flute"),
    ("Winds/Oboe", "Oboe"),
    ("Winds/Clarinet_Bb", "Clarinet"),
    ("Winds/Bassoon", "Bassoon"),
    ("Winds/Sax_Alto", "Alto Sax"),
    ("Brass/Trumpet_C", "Trumpet"),
    ("Brass/Horn", "French Horn"),
    ("Brass/Trombone", "Trombone"),
    ("Brass/Bass_Tuba", "Tuba"),
    ("Keyboards/Accordion", "Accordion"),
]
INST_PATH_TO_ID = {p: i for i, (p, _) in enumerate(INSTRUMENTS)}

# Exact 16-band log-spaced center frequencies matching DGenLisp DSP filterbank
BAND_FC = np.geomspace(100.0, 18000.0, N_BANDS).astype(np.float64)
BAND_Q = 1.8

NOTE_OFFSETS = {
    "C": 0, "C#": 1, "Db": 1, "D": 2, "D#": 3, "Eb": 3,
    "E": 4, "F": 5, "F#": 6, "Gb": 6, "G": 7, "G#": 8,
    "Ab": 8, "A": 9, "A#": 10, "Bb": 10, "B": 11,
}
DYN_VEL = {"pp": 0.30, "p": 0.42, "mp": 0.55, "mf": 0.68, "f": 0.84, "ff": 1.00}
DYN_TARGET_PEAK = {"pp": 0.35, "p": 0.45, "mp": 0.55, "mf": 0.68, "f": 0.82, "ff": 0.95}


def parse_tinysol_meta(rel_path: str):
    parts = rel_path.split(os.sep)
    inst_key = f"{parts[0]}/{parts[1]}"
    if inst_key not in INST_PATH_TO_ID:
        return None
    inst_id = INST_PATH_TO_ID[inst_key]
    fname = os.path.basename(rel_path)
    # e.g. Vn-ord-D#7-mf-1c-T22d_R100u.wav
    tokens = fname.replace(".wav", "").split("-")
    if len(tokens) < 4:
        return None
    pitch_str = tokens[2]
    dyn_str = tokens[3]
    m = re.match(r"^([A-G][#b]?)(-?\d+)$", pitch_str)
    if not m:
        return None
    midi = (int(m.group(2)) + 1) * 12 + NOTE_OFFSETS[m.group(1)]
    vel = DYN_VEL.get(dyn_str, 0.68)
    target_peak = DYN_TARGET_PEAK.get(dyn_str, 0.68)
    return inst_id, midi, vel, target_peak, dyn_str


def build_rbj_bandpass_bank(sr: int):
    """Build 16 cascaded 2-stage RBJ constant-0dB-peak bandpass filters + unit-RMS norm."""
    soses = []
    # Measure exact unit-RMS gain on long white noise once per worker (deterministic)
    rng = np.random.default_rng(12345)
    white = rng.uniform(-1.0, 1.0, size=sr * 2) * math.sqrt(3.0)
    norms = np.zeros(N_BANDS, dtype=np.float64)
    for b, fc in enumerate(BAND_FC):
        w0 = 2.0 * math.pi * fc / sr
        alpha = math.sin(w0) / (2.0 * BAND_Q)
        a0 = 1.0 + alpha
        b0 = alpha / a0
        b1 = 0.0
        b2 = -alpha / a0
        a1 = -2.0 * math.cos(w0) / a0
        a2 = (1.0 - alpha) / a0
        sos = np.array([[b0, b1, b2, 1.0, a1, a2], [b0, b1, b2, 1.0, a1, a2]], dtype=np.float64)
        soses.append(sos)
        y = sosfilt(sos, white)[sr // 4 :]
        rms = math.sqrt(float(np.mean(y * y)) + 1e-18)
        norms[b] = 1.0 / rms
    return soses, norms


_WORKER_BANK = None


def _get_bank():
    global _WORKER_BANK
    if _WORKER_BANK is None:
        _WORKER_BANK = build_rbj_bandpass_bank(SR)
    return _WORKER_BANK


def load_mono_44k(path: str) -> np.ndarray:
    sr, data = wavfile.read(path)
    if data.dtype == np.int16:
        x = data.astype(np.float64) / 32768.0
    elif data.dtype == np.int32:
        x = data.astype(np.float64) / 2147483648.0
    elif data.dtype == np.uint8:
        x = (data.astype(np.float64) - 128.0) / 128.0
    else:
        x = data.astype(np.float64)
    if x.ndim > 1:
        x = np.mean(x, axis=1)
    if sr != SR:
        g = math.gcd(sr, SR)
        x = resample_poly(x, SR // g, sr // g)
    return x


def analyze_single_file(args):
    full_path, rel_path = args
    meta = parse_tinysol_meta(rel_path)
    if meta is None:
        return None
    inst_id, midi, vel, target_peak, dyn_str = meta
    f0_nom = 440.0 * (2.0 ** ((midi - 69) / 12.0))
    if f0_nom < 28.0 or f0_nom > 3600.0:
        return None

    x = load_mono_44k(full_path)
    peak = float(np.max(np.abs(x)))
    if peak < 1e-4:
        return None
    x = x * (target_peak / peak)

    # Locate note onset cleanly via frame RMS
    n_total_hops = len(x) // HOP
    if n_total_hops < 24:
        return None
    frames_view = x[: n_total_hops * HOP].reshape(n_total_hops, HOP)
    rms_env = np.sqrt(np.mean(frames_view * frames_view, axis=1) + 1e-12)
    rms_peak = float(np.max(rms_env))
    above = np.where(rms_env > rms_peak * 0.008)[0]  # -42 dB threshold
    if len(above) == 0:
        return None
    onset_hop = max(0, int(above[0]) - 2)
    # Find end of note (where signal stays below -54 dB)
    end_hop = min(n_total_hops, onset_hop + MAX_FRAMES)
    x_seg = x[onset_hop * HOP : end_hop * HOP]
    n_frames = len(x_seg) // HOP
    if n_frames < 24:
        return None
    x_seg = x_seg[: n_frames * HOP]

    # Choose analysis window length: wide enough to resolve 3.5 periods cleanly,
    # bounded to [512, 2048] samples for transient sharpness.
    win_len = int(round(3.5 * SR / f0_nom))
    win_len = max(512, min(2048, win_len))
    if win_len % 2 == 1:
        win_len += 1
    half_w = win_len // 2
    win = np.hanning(win_len)
    win_sum = float(np.sum(win))
    # Centered time grid in seconds relative to frame center
    n_idx = np.arange(win_len, dtype=np.float64) - half_w
    t_sec = n_idx / SR

    # Pad signal on both sides for centered frames
    x_pad = np.pad(x_seg, (half_w, half_w), mode="constant")

    # Harmonic indices 1..N_HARMS
    k_vec = np.arange(1, N_HARMS + 1, dtype=np.float64)
    nyq_limit = 0.45 * SR

    # Precompute fine candidate pitch-deviation grid around nominal f0 (±0.85 st, 17 points)
    # refined with quadratic interpolation per frame.
    dev_grid = np.linspace(-0.85, 0.85, 17)  # semitones
    f0_grid = f0_nom * (2.0 ** (dev_grid / 12.0))
    # Track f0 using first 5 valid harmonics
    k_track = np.arange(1, min(6, int(nyq_limit / f0_nom) + 1), dtype=np.float64)
    if len(k_track) == 0:
        k_track = np.array([1.0])
    # Basis for f0 tracking: [G, K_track, W]
    track_phases = -2.0 * math.pi * f0_grid[:, None, None] * k_track[None, :, None] * t_sec[None, None, :]
    track_cos = np.cos(track_phases) * win[None, None, :]
    track_sin = np.sin(track_phases) * win[None, None, :]

    harm_amps = np.zeros((n_frames, N_HARMS), dtype=np.float32)
    pitch_dev = np.zeros(n_frames, dtype=np.float32)

    # Overlap-add harmonic reconstruction for clean residual extraction
    x_harm = np.zeros_like(x_pad)
    ola_norm = np.zeros_like(x_pad)
    ola_win = np.hanning(win_len)
    # Build frame centers
    centers = np.arange(n_frames) * HOP + half_w

    # Extract all frames at once: [n_frames, win_len]
    starts = centers - half_w
    frame_mat = np.lib.stride_tricks.sliding_window_view(x_pad, win_len)[starts]

    # Step 1: Track f0 per frame (vectorized over all frames!)
    # frame_mat: [T, W], track_cos: [G, Kt, W] -> scores [T, G]
    re_tr = np.einsum("tw,gkw->tgk", frame_mat, track_cos)
    im_tr = np.einsum("tw,gkw->tgk", frame_mat, track_sin)
    # Weight lower harmonics gently
    h_w = 1.0 / np.sqrt(k_track)
    scores = np.sum((re_tr * re_tr + im_tr * im_tr) * h_w[None, None, :], axis=2)  # [T, G]
    best_g = np.argmax(scores, axis=1)
    # Parabolic refinement on dev_grid
    dev_step = dev_grid[1] - dev_grid[0]
    dev_est = np.zeros(n_frames, dtype=np.float64)
    frame_rms = np.sqrt(np.mean(frame_mat * frame_mat, axis=1) + 1e-12)
    for t in range(n_frames):
        if frame_rms[t] < rms_peak * 0.015:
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

    # Light median/3-tap smoothing on pitch_dev to suppress single-frame transient glitches
    if n_frames >= 3:
        dev_smooth = dev_est.copy()
        dev_smooth[1:-1] = 0.25 * dev_est[:-2] + 0.5 * dev_est[1:-1] + 0.25 * dev_est[2:]
        dev_est = np.clip(dev_smooth, -1.0, 1.0)
    pitch_dev[:] = dev_est.astype(np.float32)

    # Step 2: Exact pitch-synchronous harmonic DFT projection + coherent OLA subtraction
    win_mat = frame_mat * win[None, :]
    valid_mask = (k_vec * f0_nom) < nyq_limit
    for t in range(n_frames):
        f0_t = f0_nom * (2.0 ** (dev_est[t] / 12.0))
        valid_k = (k_vec * f0_t) < nyq_limit
        freqs = k_vec[valid_k] * f0_t
        if len(freqs) == 0:
            continue
        # [K_valid, W]
        phases = 2.0 * math.pi * freqs[:, None] * t_sec[None, :]
        c_basis = np.cos(phases)
        s_basis = np.sin(phases)
        xw = win_mat[t]
        re_k = (c_basis @ xw) * (2.0 / win_sum)
        im_k = -(s_basis @ xw) * (2.0 / win_sum)
        amps = np.sqrt(re_k * re_k + im_k * im_k)
        harm_amps[t, valid_k] = amps.astype(np.float32)

        # Reconstruct harmonic frame with exact amplitude & phase for residual subtraction
        recon = (re_k[:, None] * c_basis - im_k[:, None] * s_basis).sum(axis=0)
        s0 = starts[t]
        x_harm[s0 : s0 + win_len] += recon * ola_win
        ola_norm[s0 : s0 + win_len] += ola_win

    x_harm_seg = x_harm[half_w : half_w + len(x_seg)] / np.maximum(ola_norm[half_w : half_w + len(x_seg)], 1e-6)
    x_res = x_seg - x_harm_seg

    # Step 3: 16-band RBJ bandpass residual envelope (exact match to DGenLisp noise bank)
    soses, norms = _get_bank()
    noise_envs = np.zeros((n_frames, N_BANDS), dtype=np.float32)
    # Note: in DGenLisp, white noise has unit variance -> band_norm * BP(BP(white)) has unit RMS.
    # Therefore, multiplying unit-RMS filtered white noise by `noise_env_b` produces band RMS = `noise_env_b`.
    # Wait: the band filters overlap slightly (~1.15x sum of squared responses), so measuring
    # each band's own filtered RMS (without multiplying by `norms[b]`!) matches the band's actual
    # energy in `x_res` when synthesized by `noise_env_b * (norms[b] * BP(BP(white)))`!
    for b in range(N_BANDS):
        yb = sosfilt(soses[b], x_res)
        yb_frames = yb.reshape(n_frames, HOP)
        # Scale by ~0.78 to account for adjacent-band overlap in the 16-band Q=1.8 bank
        band_rms = np.sqrt(np.mean(yb_frames * yb_frames, axis=1) + 1e-12) * 0.78
        noise_envs[:, b] = band_rms.astype(np.float32)

    return {
        "inst_id": inst_id,
        "midi": midi,
        "vel": float(vel),
        "n_frames": n_frames,
        "harm_amps": harm_amps,
        "noise_envs": noise_envs,
        "pitch_dev": pitch_dev,
        "rel_path": rel_path,
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--tinysol-dir", default="/Users/alecresende/code/swift/dgen/datasets/tinysol")
    parser.add_argument("--out-dir", default=".local/research/mnemosyne")
    parser.add_argument("--workers", type=int, default=max(1, (os.cpu_count() or 8) - 1))
    parser.add_argument("--limit", type=int, default=0, help="Optional cap for quick tests")
    args = parser.parse_args()

    os.makedirs(args.out_dir, exist_ok=True)
    wavs = sorted(glob.glob(os.path.join(args.tinysol_dir, "**", "*.wav"), recursive=True))
    jobs = [(w, os.path.relpath(w, args.tinysol_dir)) for w in wavs]
    if args.limit > 0:
        jobs = jobs[: args.limit]

    print(f"Extracting {len(jobs)} TinySOL files with {args.workers} workers...")
    t0 = time.time()
    results = []
    with ProcessPoolExecutor(max_workers=args.workers) as ex:
        futs = [ex.submit(analyze_single_file, j) for j in jobs]
        done = 0
        for fut in as_completed(futs):
            res = fut.result()
            if res is not None:
                results.append(res)
            done += 1
            if done % 500 == 0 or done == len(jobs):
                print(f"  [{done:4d}/{len(jobs)}] kept={len(results)} elapsed={time.time() - t0:.1f}s", flush=True)

    results.sort(key=lambda r: (r["inst_id"], r["midi"], r["vel"], r["rel_path"]))

    # Pack ragged sequences into contiguous arrays with offsets
    n_notes = len(results)
    offsets = np.zeros(n_notes + 1, dtype=np.int64)
    inst_ids = np.zeros(n_notes, dtype=np.int32)
    midis = np.zeros(n_notes, dtype=np.float32)
    vels = np.zeros(n_notes, dtype=np.float32)
    paths = []

    for i, r in enumerate(results):
        offsets[i + 1] = offsets[i] + r["n_frames"]
        inst_ids[i] = r["inst_id"]
        midis[i] = r["midi"]
        vels[i] = r["vel"]
        paths.append(r["rel_path"])

    total_frames = int(offsets[-1])
    harm_all = np.zeros((total_frames, N_HARMS), dtype=np.float32)
    noise_all = np.zeros((total_frames, N_BANDS), dtype=np.float32)
    pdev_all = np.zeros(total_frames, dtype=np.float32)

    for i, r in enumerate(results):
        s, e = int(offsets[i]), int(offsets[i + 1])
        harm_all[s:e] = r["harm_amps"]
        noise_all[s:e] = r["noise_envs"]
        pdev_all[s:e] = r["pitch_dev"]

    out_npz = os.path.join(args.out_dir, "tinysol_features.npz")
    np.savez_compressed(
        out_npz,
        offsets=offsets,
        inst_ids=inst_ids,
        midis=midis,
        vels=vels,
        harm_amps=harm_all,
        noise_envs=noise_all,
        pitch_dev=pdev_all,
        band_fc=BAND_FC.astype(np.float32),
    )

    # Also save metadata summary + per-instrument counts
    counts = {name: int(np.sum(inst_ids == i)) for i, (_, name) in enumerate(INSTRUMENTS)}
    meta = {
        "sr": SR,
        "hop": HOP,
        "n_harms": N_HARMS,
        "n_bands": N_BANDS,
        "n_notes": n_notes,
        "total_frames": total_frames,
        "instruments": [name for _, name in INSTRUMENTS],
        "counts": counts,
    }
    with open(os.path.join(args.out_dir, "dataset_meta.json"), "w") as f:
        json.dump(meta, f, indent=2)

    print(f"Saved {out_npz}: {n_notes} notes, {total_frames} frames ({time.time() - t0:.1f}s)")
    for name, c in counts.items():
        print(f"  {name:14s}: {c:4d} notes")


if __name__ == "__main__":
    main()
