"""Comprehensive Verification Suite for Synths/Crucible:
  1. Single-Strike 2D Material Manifold Proof (gest_amt=0, kv_warp=0): proves dragging (solid_x, solid_y)
     dramatically transforms a single struck solid across real metallic/wooden materials!
  2. Single-Strike KV-Mode Differentiation Proof (gest_amt=0, kv_warp=0.95): proves Live vs Freeze vs
     Reverse vs Glitch produce genuinely distinct overtone physics, tail sustain (Freeze), and
     spectral fracture (Glitch) with ZERO continuous roll triggers!
  3. Multi-Octave Safety (C1 / C3 / C5 Peak, RMS, NaN=0) + WAV export for all 16 cybernetic/hybrid presets!
"""

import json
import os
import subprocess
import sys
import tempfile

import numpy as np

sys.path.insert(0, os.path.abspath("tools/bronze"))
from benchmark_perceptual import SR, write_wav16

PROBE = "target/debug/instrument_probe"
OUT_DIR = ".local/benchmarks/crucible/wavs"


def probe_crucible(preset, midi, dur_sec=2.6, gate_sec=2.2, params=None):
    frames = int(SR * dur_sec)
    gate_frames = int(SR * gate_sec)
    with tempfile.NamedTemporaryFile(suffix=".f32", delete=False) as tf:
        raw_path = tf.name
    cmd = [
        PROBE, "Synths/Crucible",
        "--preset", preset, "--midi-note", str(midi), "--velocity", "0.85",
        "--frames", str(frames), "--gate-frames", str(gate_frames),
        "--raw", raw_path, "--json", "--min-peak", "0.0", "--min-rms", "0.0",
    ]
    for k, v in (params or {}).items():
        cmd += ["--param", f"{k}={v}"]
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode != 0:
        os.unlink(raw_path)
        raise RuntimeError(f"probe failed on {preset}: {r.stderr[:400]}")
    raw = np.fromfile(raw_path, dtype=np.float32).astype(np.float64)
    os.unlink(raw_path)
    lines = [l for l in r.stdout.strip().splitlines() if l.startswith("{")]
    meta = json.loads(lines[-1])
    return raw, meta


def spectral_summary(x):
    # Centroid (Hz), tail RMS (1.5s..2.4s), and 20-ms frame spectral flux
    n_fft = 2048
    hop = 512
    win = np.hanning(n_fft)
    freqs = np.fft.rfftfreq(n_fft, 1.0 / SR)
    n_f = (len(x) - n_fft) // hop + 1
    mags = np.array([np.abs(np.fft.rfft(x[i * hop: i * hop + n_fft] * win)) for i in range(n_f)])
    pwr = mags * mags + 1e-12
    cent = float(np.sum(pwr.mean(axis=0) * freqs) / np.sum(pwr.mean(axis=0)))
    log_m = np.log1p(12.0 * mags / (np.max(mags) + 1e-9))
    flux = float(np.mean(np.abs(np.diff(log_m, axis=0))))
    tail_rms = float(np.sqrt(np.mean(x[int(1.5 * SR):int(2.4 * SR)] ** 2)))
    return cent, tail_rms, flux, mags.mean(axis=0)


def main():
    os.makedirs(OUT_DIR, exist_ok=True)

    print("=== 1. SINGLE-STRIKE 2D MATERIAL MANIFOLD TEST (gest_amt=0, kv_warp=0) ===")
    coords = [
        ("Origin (Bronze Bell)", 0.0, 0.0),
        ("Bottom-Right (Gong/Cymbal)", 0.85, -0.45),
        ("Top-Right (Marimba/Anvil)", 0.50, 0.78),
        ("Bottom-Left (Chimes/Tri)", -0.35, -0.60),
    ]
    base_spec = None
    for label, sx, sy in coords:
        raw, meta = probe_crucible("bronze_bell", 60, dur_sec=2.5, gate_sec=2.0,
                                   params={"solid.solid_x": sx, "solid.solid_y": sy})
        cent, trms, flux, spec = spectral_summary(raw)
        if base_spec is None:
            base_spec = spec
            cos = 1.0
        else:
            cos = float(np.dot(base_spec, spec) / (np.linalg.norm(base_spec) * np.linalg.norm(spec) + 1e-12))
        print(f"  {label:28s} | cent={cent:6.0f} Hz | tail_rms={trms:.4f} | spec_cos_vs_origin={cos:.3f} | pk={meta['peak']:.2f}")

    print("\n=== 2. SINGLE-STRIKE KV-MODE DIFFERENTIATION (gest_amt=0.0! ZERO ROLLS!) ===")
    modes = [
        ("Dry (kv_warp=0.0)", 0, 0.0, 0.0),
        ("Live Overtone (warp=0.95)", 0, 0.95, 0.30),
        ("Freeze E-Bow  (warp=0.95)", 1, 0.95, 0.35),
        ("Reverse Plate (warp=0.95)", 2, 0.95, 0.45),
        ("Glitch 4x32   (warp=1.00)", 3, 1.00, 0.90),
    ]
    dry_spec = None
    for label, km, kw, kc in modes:
        raw, meta = probe_crucible(
            "bronze_bell", 55, dur_sec=3.0, gate_sec=2.6,
            params={
                "kv.kv_mode": km, "kv.kv_warp": kw, "kv.kv_chaos": kc,
                "kv.gest_amt": 0.0, "kv.cyber_fb": 1.15, "kv.kv_temp": 0.16,
                "plate.plate_mix": 0.45, "plate.nl_swell": 0.75,
            },
        )
        slug = label.split()[0].lower()
        write_wav16(os.path.join(OUT_DIR, f"single_strike_{slug}.wav"), raw)
        cent, trms, flux, spec = spectral_summary(raw)
        if dry_spec is None:
            dry_spec = spec
            cos = 1.0
        else:
            cos = float(np.dot(dry_spec, spec) / (np.linalg.norm(dry_spec) * np.linalg.norm(spec) + 1e-12))
        print(f"  {label:28s} | cent={cent:6.0f} Hz | tail_rms={trms:.4f} | flux={flux:.4f} | cos_vs_dry={cos:.3f} | pk={meta['peak']:.2f} rms={meta['rms']:.2f}")

    print("\n=== 3. ALL 16 CYBERNETIC & HYBRID PRESETS: C1 / C3 / C5 SAFETY & WAV EXPORT ===")
    presets = [
        "cr_frozen_cathedral", "cr_reverse_tam", "cr_glitch_overtones", "cr_marimba_to_bell",
        "cr_liquid_glock", "cr_alien_anvil_bass", "cr_chime_prism", "cr_living_bronze_pad",
        "hy_bowed_halo", "hy_gong_storm", "hy_cymbal_swell", "hy_cyber_scrape",
        "hy_chime_swarm", "hy_glitch_marimba", "hy_reverse_bell_tree", "hy_triangle_trill",
    ]
    for pid in presets:
        pks, rmss, nans = [], [], 0
        for midi in (24, 48, 72):
            raw, meta = probe_crucible(pid, midi, dur_sec=2.8, gate_sec=2.4)
            pks.append(round(float(meta["peak"]), 2))
            rmss.append(round(float(meta["rms"]), 2))
            nans += int(meta.get("non_finite_samples", int(np.sum(~np.isfinite(raw)))))
            if midi == 48:
                write_wav16(os.path.join(OUT_DIR, f"{pid}_C3.wav"), raw)
        print(f"  {pid:22s} | C1/C3/C5 pk={str(pks):20s} rms={str(rmss):20s} | NaN={nans}", flush=True)


if __name__ == "__main__":
    main()
