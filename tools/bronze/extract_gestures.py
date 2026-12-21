"""Extract real continuous metallic gesture trajectories from VSCO-2-CE studio recordings.

Curates 8 distinct physical gesture families (strictly real acoustic recordings, zero synthetic data!):
  0: Gong Roll      (soft orchestral mallet rolls on 36" tam-tam)
  1: Gong Scrape    (metallic coin/rod scrapes across tam-tam)
  2: Bowed Cymbal   (double-bass bow drawn across suspended bronze cymbal edge)
  3: Cymbal Roll    (soft & wooden mallet crescendos on suspended bronze cymbal)
  4: Cymbal Scrape  (metallic scrapes & rapid edge sweeps across cymbal)
  5: Wind Chimes    (organic wind-gust cascades across aluminum/steel chimes)
  6: Bell Tree      (glissando sweeps & metal/wood scrapes across nested bronze bells)
  7: Triangle Roll  (rapid alternating steel striker trills inside orchestral triangle)

Extracts 6 physical control channels at hop=512 (86.13 Hz @ 44.1 kHz, 11.6 ms/step):
  ch0: strike_rate  [0, 1] - onset flux / discrete impact rate (drives rolls, chimes, bell-tree)
  ch1: strike_vel   [0, 1] - smoothed peak impact envelope (drives crescendo & dynamic contour)
  ch2: bow_scrape   [0, 1] - continuous frictional sustain energy (low flux + sustained tonal/scrape)
  ch3: pos_sweep    [0, 1] - log-frequency spectral centroid trajectory (sweeps chime/rod/bell pos)
  ch4: plate_energy [0, 1] - dense bronze wash / nonlinear plate swell intensity
  ch5: brightness   [0, 1] - upper-band (>3.5 kHz) excitation hardness & shimmer tilt

Also extracts 3 closed-loop audio-feedback features (what the synth's live plate feeds back):
  fb0: plate_rms    [0, 1] - broadband RMS envelope
  fb1: plate_bright [0, 1] - high-to-total energy ratio (>2.2 kHz)
  fb2: low_rms      [0, 1] - low bending-mode energy (<600 Hz)
"""

import glob
import json
import math
import os
import warnings

import numpy as np
from scipy.io import wavfile
from scipy.signal import resample_poly

warnings.filterwarnings("ignore", category=wavfile.WavFileWarning)

SR = 44100
HOP = 512
N_FFT = 2048
VSCO = ".local/datasets/tecton/raw/vsco/VSCO-2-CE-1.1.0"
OUT_DIR = ".local/datasets/bronze_gestures"

GESTURE_CLASSES = [
    (0, "gong_roll", "Gong Roll", [
        "VSCO 1 Percussion/varMetal/Gong/gong_roll_long_f.wav",
        "VSCO 1 Percussion/varMetal/Gong/gong_roll_long_ff.wav",
        "VSCO 1 Percussion/varMetal/Gong/gong_roll_medium_f.wav",
        "VSCO 1 Percussion/varMetal/Gong/gong_roll_medium_ff.wav",
    ]),
    (1, "gong_scrape", "Gong Scrape", [
        "VSCO 1 Percussion/varMetal/Gong/gong_scrape_1.wav",
        "VSCO 1 Percussion/varMetal/Gong/gong_scrape_2.wav",
        "VSCO 1 Percussion/varMetal/Gong/gong_scrape_3.wav",
        "Percussion/gongscrape_mf.wav",
        "Percussion/gongscrape_pp.wav",
    ]),
    (2, "bowed_cymbal", "Bowed Cymbal", [
        "Percussion/susCymb1-bow-1.wav",
        "Percussion/susCymb1-bow-2.wav",
        "Percussion/susCymb1-bow-3.wav",
        "Percussion/susCymb1-bow-4.wav",
    ]),
    (3, "cymbal_roll", "Cymbal Roll", [
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_softmall_roll1.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_softmall_roll2_cresc.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_softmall_roll3_ff.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_softmall_roll4_fff_long.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_softmall_roll5_long_p.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_woodmall_roll_cresc.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_hit_woodmall_roll_fx.wav",
    ]),
    (4, "cymbal_scrape", "Cymbal Scrape", [
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_FX_scrape_1.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_FX_scrape_2.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_FX_scrape_3.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_FX_scrape_continuous.wav",
        "VSCO 1 Percussion/varMetal/Cymbals/susp/susp_FX_scrape_rapid.wav",
        "Percussion/susCymb1-scrape1_v1.wav",
        "Percussion/susCymb1-scrape2_v1.wav",
    ]),
    (5, "wind_chimes", "Wind Chimes", [
        "VSCO 1 Percussion/varMetal/various/windchimes_asc1.wav",
        "VSCO 1 Percussion/varMetal/various/windchimes_desc1.wav",
        "VSCO 1 Percussion/varMetal/various/windchimes_fastAsc1.wav",
        "VSCO 1 Percussion/varMetal/various/windchimes_random.wav",
        "VSCO 1 Percussion/varMetal/various/windchimes_slowAsc1.wav",
        "VSCO 1 Percussion/varMetal/various/windchimes_slowDesc1.wav",
    ]),
    (6, "bell_tree", "Bell Tree", [
        "Percussion/BellTree_Stroke1_v1_Sum.wav",
        "Percussion/BellTree_Stroke2_v1_Sum.wav",
        "Percussion/BellTree_Stroke3_v1_Sum.wav",
        "Percussion/BellTree_Stroke4_v1_Sum.wav",
        "VSCO 1 Percussion/varMetal/various/bell_tree_metalscrape1.wav",
        "VSCO 1 Percussion/varMetal/various/bell_tree_scrape1.wav",
        "VSCO 1 Percussion/varMetal/various/bell_tree_scrape2.wav",
        "VSCO 1 Percussion/varMetal/various/bell_tree_scrape3.wav",
        "VSCO 1 Percussion/varMetal/various/bell_tree_woodscrape1.wav",
    ]),
    (7, "triangle_roll", "Triangle Roll", [
        "VSCO 1 Percussion/varMetal/triangle/1/triangle1_roll.wav",
        "VSCO 1 Percussion/varMetal/triangle/2/triangle2_roll.wav",
        "VSCO 1 Percussion/varMetal/triangle/3/triangle3_roll.wav",
        "VSCO 1 Percussion/varMetal/triangle/4/triangle4_roll1.wav",
        "Percussion/Triangle3-Roll_v2_rr1_Sum.wav",
        "Percussion/Triangle6-Roll_v2_rr1_Sum.wav",
    ]),
]


def load_44k_full(path):
    sr, d = wavfile.read(path)
    if d.dtype == np.int16: x = d.astype(np.float64) / 32768.0
    elif d.dtype == np.int32: x = d.astype(np.float64) / 2147483648.0
    else: x = d.astype(np.float64)
    if x.ndim > 1: x = x.mean(axis=1)
    if sr != SR:
        g = math.gcd(sr, SR)
        x = resample_poly(x, SR // g, sr // g)
    x = x - np.mean(x)
    # Trim quiet ppp pre-roll silence (-26 dB) so every gesture engages expressively right on key-down!
    pk = float(np.max(np.abs(x)) + 1e-12)
    active = np.where(np.abs(x) >= pk * 0.05)[0]
    if len(active) < SR // 4:
        return None
    s0 = max(0, int(active[0]) - int(0.025 * SR))
    s1 = min(len(x), int(active[-1]) + int(0.15 * SR))
    x = x[s0:s1]
    # Limit to max 10 seconds per clip
    x = x[:10 * SR]
    rms = float(np.sqrt(np.mean(x ** 2)) + 1e-12)
    return x * (0.18 / rms)


def smooth_1pole(x, alpha=0.28):
    y = np.zeros_like(x)
    cur = float(x[0])
    for i in range(len(x)):
        cur = cur + alpha * (float(x[i]) - cur)
        y[i] = cur
    return y


def extract_features(x, gid):
    """Extract [T, 6] gesture controls + [T, 3] audio feedback features at hop=512."""
    n_f = 1 + (len(x) - N_FFT) // HOP
    if n_f < 40:
        return None, None
    idx = np.arange(N_FFT)[None, :] + (np.arange(n_f) * HOP)[:, None]
    win = np.hanning(N_FFT)
    frames = x[idx]
    S = np.abs(np.fft.rfft(frames * win[None, :], axis=1)) + 1e-9  # [T, F]
    P = S ** 2
    f = np.fft.rfftfreq(N_FFT, 1.0 / SR)

    # Frame RMS & band energies
    rms = np.sqrt(np.mean(frames ** 2, axis=1) + 1e-12)
    rms_norm = np.clip(rms / (np.percentile(rms, 95) + 1e-9), 0.0, 1.2)
    rms_n = np.clip(np.tanh(1.1 * rms_norm), 0.0, 1.0)

    lo_m = (f >= 40.0) & (f < 650.0)
    mid_m = (f >= 650.0) & (f < 3200.0)
    hi_m = (f >= 3200.0) & (f < 16000.0)
    tot_p = np.sum(P, axis=1) + 1e-12
    lo_e = np.sqrt(np.sum(P[:, lo_m], axis=1) / tot_p)
    hi_e = np.sqrt(np.sum(P[:, hi_m], axis=1) / tot_p)

    # Spectral flux (positive log-magnitude derivative -> onset & discrete strike activity!)
    logS = np.log1p(S * 12.0)
    dlogS = np.maximum(0.0, np.diff(logS, axis=0, prepend=logS[:1]))
    flux_raw = np.mean(dlogS[:, f >= 200.0], axis=1)
    flux_n = np.clip(flux_raw / (np.percentile(flux_raw, 96) + 1e-9), 0.0, 1.0)
    # Local 4-frame onset rate (smoothed impulse flux)
    strike_rate = np.clip(smooth_1pole(flux_n, 0.45), 0.0, 1.0)

    # Spectral flatness (high-band density -> plate wash energy!)
    P_hi = P[:, (f >= 800.0) & (f <= 12000.0)] + 1e-15
    sfm = np.exp(np.mean(np.log(P_hi), axis=1)) / (np.mean(P_hi, axis=1) + 1e-15)
    sfm_n = np.clip(sfm * 2.4, 0.0, 1.0)

    # Log-frequency spectral centroid mapped cleanly to [0, 1] across 180..12000 Hz!
    valid = (f >= 140.0) & (f <= 15000.0)
    log_f = np.log(f[valid])
    cent_log = np.sum(P[:, valid] * log_f[None, :], axis=1) / (np.sum(P[:, valid], axis=1) + 1e-12)
    pos_sweep = np.clip((cent_log - math.log(220.0)) / (math.log(11500.0) - math.log(220.0)), 0.0, 1.0)
    pos_sweep = smooth_1pole(pos_sweep, 0.35)

    # Physical gesture role separation based on real acoustic character:
    # - Bowed cymbal / scrapes: high sustained friction (`bow_scrape`), lower discrete `strike_rate`
    # - Rolls / chimes / bell-tree / triangle: high `strike_rate` & `strike_vel`
    is_fric = gid in (1, 2, 4)  # gong_scrape, bowed_cymbal, cymbal_scrape
    is_roll = gid in (0, 3, 5, 6, 7)

    if is_fric:
        # Smooth continuous bow/scrape energy follows sustained RMS modulated by micro-friction!
        bow_scrape = np.clip(smooth_1pole(rms_n * (0.65 + 0.35 * (1.0 - flux_n * 0.5)), 0.25), 0.0, 1.0)
        strike_r = np.clip(strike_rate * 0.25, 0.0, 1.0)
        strike_v = np.clip(rms_n * 0.35, 0.0, 1.0)
    else:
        # Discrete rolling / sweeping impacts!
        bow_scrape = np.clip(rms_n * (1.0 - strike_rate) * 0.12, 0.0, 0.35)
        strike_r = np.clip(strike_rate * (0.55 + 0.65 * rms_n), 0.0, 1.0)
        strike_v = np.clip(smooth_1pole(rms_n, 0.35), 0.0, 1.0)

    plate_energy = np.clip(smooth_1pole(rms_n * (0.45 + 0.55 * sfm_n), 0.22), 0.0, 1.0)
    brightness = np.clip(smooth_1pole(hi_e, 0.30), 0.0, 1.0)

    ctrl = np.stack([strike_r, strike_v, bow_scrape, pos_sweep, plate_energy, brightness], axis=1).astype(np.float32)

    # 3 closed-loop audio-feedback features matching live DGenLisp bronze plate telemetry
    fb_rms = np.clip(smooth_1pole(rms_n, 0.30), 0.0, 1.0)
    fb_brt = np.clip(smooth_1pole(hi_e, 0.30), 0.0, 1.0)
    fb_lo = np.clip(smooth_1pole(lo_e * rms_n, 0.30), 0.0, 1.0)
    fb = np.stack([fb_rms, fb_brt, fb_lo], axis=1).astype(np.float32)
    return ctrl, fb


def main():
    os.makedirs(OUT_DIR, exist_ok=True)
    clips_meta = []
    ctrl_list = []
    fb_list = []
    gid_list = []
    class_means = np.zeros((len(GESTURE_CLASSES), 6), dtype=np.float64)
    class_counts = np.zeros(len(GESTURE_CLASSES), dtype=np.int32)

    print(f"{'ID':>2s} {'Gesture':14s} | {'Clips':>5s} | {'Steps':>6s} | mean [rate  vel   bow   pos   wash  brt ]")
    print("-" * 82)
    for gid, slug, label, rel_files in GESTURE_CLASSES:
        n_ok = 0
        n_st = 0
        for rf in rel_files:
            p = os.path.join(VSCO, rf)
            if not os.path.exists(p):
                print(f"  WARNING missing {rf}")
                continue
            x = load_44k_full(p)
            if x is None:
                continue
            ctrl, fb = extract_features(x, gid)
            if ctrl is None:
                continue
            ctrl_list.append(ctrl)
            fb_list.append(fb)
            gid_list.append(gid)
            clips_meta.append({"gid": gid, "slug": slug, "label": label, "file": rf, "steps": int(len(ctrl))})
            class_means[gid] += ctrl.mean(axis=0)
            class_counts[gid] += 1
            n_ok += 1
            n_st += len(ctrl)
        cm = class_means[gid] / max(1, class_counts[gid])
        class_means[gid] = cm
        print(f"{gid:2d} {label:14s} | {n_ok:5d} | {n_st:6d} | [{cm[0]:.2f}  {cm[1]:.2f}  {cm[2]:.2f}  {cm[3]:.2f}  {cm[4]:.2f}  {cm[5]:.2f}]")

    # Compute 2D PCA gesture map coordinates in [-0.85, +0.85]^2 for UI XY morph pad!
    X_c = class_means - class_means.mean(axis=0, keepdims=True)
    _, _, Vt = np.linalg.svd(X_c, full_matrices=False)
    xy = X_c @ Vt[:2].T
    xy = xy / (np.max(np.abs(xy)) + 1e-9) * 0.82

    np.savez(
        os.path.join(OUT_DIR, "gestures.npz"),
        n_clips=len(ctrl_list),
        gids=np.array(gid_list, dtype=np.int32),
        xy=xy.astype(np.float32),
        **{f"ctrl_{i}": c for i, c in enumerate(ctrl_list)},
        **{f"fb_{i}": f for i, f in enumerate(fb_list)},
    )
    meta = {
        "sr": SR, "hop": HOP, "n_classes": len(GESTURE_CLASSES), "n_clips": len(ctrl_list),
        "total_steps": sum(len(c) for c in ctrl_list),
        "classes": [
            {"id": gid, "slug": slug, "label": label, "xy": [round(float(xy[gid, 0]), 4), round(float(xy[gid, 1]), 4)],
             "mean_ctrl": [round(float(v), 4) for v in class_means[gid]]}
            for gid, slug, label, _ in GESTURE_CLASSES
        ],
        "clips": clips_meta,
    }
    with open(os.path.join(OUT_DIR, "meta.json"), "w") as f:
        json.dump(meta, f, indent=2)
    print(f"\nSaved {len(ctrl_list)} real VSCO metallic gesture clips ({meta['total_steps']} @hop 512 frames) -> {OUT_DIR}/")


if __name__ == "__main__":
    main()
